//! The plug-in's state through chunks, and the host's values it must have taken first.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nova_plugin_api::State;
use nova_sync::SpscRing;

use super::{Change, Instance, RING_CAPACITY};

/// How long a state save waits for a running algorithm to take the values the host has
/// just set: more than the longest block lasts at the lowest sample rate.
const SETTLE_TIMEOUT: Duration = Duration::from_millis(200);

/// The host's values on their way to the plug-in, counted at both ends, so the main
/// thread knows how far the plug-in has taken them without watching the ring.
pub(crate) struct HostChanges {
    ring: SpscRing<Change>,
    /// Changes queued, by the main thread.
    sent: AtomicU64,
    /// Changes the plug-in has taken: published once the block or flush that handed
    /// them over has returned.
    taken: AtomicU64,
}

impl HostChanges {
    pub(super) fn new() -> Self {
        Self {
            ring: SpscRing::new(RING_CAPACITY),
            sent: AtomicU64::new(0),
            taken: AtomicU64::new(0),
        }
    }

    /// Queues a change; false when the ring is full. `[main-thread]`
    pub(super) fn push(&self, change: Change) -> bool {
        let pushed = self.ring.push(change);
        if pushed {
            self.sent.fetch_add(1, Ordering::AcqRel);
        }
        pushed
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }

    /// Hands every queued change to `take` and returns how many, for
    /// [`taken`](Self::taken) once the plug-in has them. `[realtime-safe]`
    pub(crate) fn drain(&self, mut take: impl FnMut(Change)) -> u64 {
        let mut count = 0;
        while let Some(change) = self.ring.pop() {
            take(change);
            count += 1;
        }
        count
    }

    /// The plug-in has taken `count` more changes. `[realtime-safe]`
    pub(crate) fn taken(&self, count: u64) {
        if count > 0 {
            self.taken.fetch_add(count, Ordering::AcqRel);
        }
    }

    fn sent(&self) -> u64 {
        self.sent.load(Ordering::Acquire)
    }

    /// Whether the plug-in has taken the first `sent` changes.
    fn has_taken(&self, sent: u64) -> bool {
        self.taken.load(Ordering::Acquire) >= sent
    }
}

impl Instance {
    /// Makes the plug-in take every value the host has set, before its state is read,
    /// and says whether it has. While blocks run, the next one takes them: flushing from
    /// here instead would hold the processing state and make that block silent. With
    /// `wait_for_blocks` (the host saving or loading a chunk), this waits for that block;
    /// without (the compare light, which hosts poll), it returns at once and a value still
    /// on its way is the next block's. Only a block that starts in the moment this finds
    /// nothing processing can still meet the flush and be silent.
    fn settle_params(&self, wait_for_blocks: bool) -> bool {
        let sent = self.to_audio.sent();
        // A processor that panicked takes nothing more, and nothing waits for it.
        let taken = || self.fault.is_tripped() || self.to_audio.has_taken(sent);
        let processing = self.is_processing();
        if processing && wait_for_blocks {
            let deadline = Instant::now() + SETTLE_TIMEOUT;
            while !taken() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        // Nothing processes, or it stopped while this waited.
        if !taken() && (wait_for_blocks || !processing) {
            self.flush_params();
        }
        taken()
    }

    /// Saves the plug-in's state, waiting for the values the host has set to reach the
    /// plug-in or not ([`settle_params`](Self::settle_params)). A state saved while one is
    /// still on its way is not kept as the current one. `[main-thread]`
    fn save_state(&self, wait_for_blocks: bool) -> Option<Arc<[u8]>> {
        let state = self.caps.state.as_ref()?;
        let settled = self.settle_params(wait_for_blocks);
        // Read first, so a change that lands during the save makes it stale.
        let revision = self.state_revision.load(Ordering::Acquire);
        match state.save_state() {
            Ok(prepared) => {
                let bytes: Arc<[u8]> = prepared.state.bytes.into();
                if settled {
                    *self.saved.lock() = Some((revision, bytes.clone()));
                }
                Some(bytes)
            }
            Err(error) => {
                log::warn!("aax: saving the state failed: {error}");
                None
            }
        }
    }

    /// Saves the state for a chunk and returns its size (`GetChunkSize`). The same bytes
    /// are what [`reported_chunk`](Self::reported_chunk) then hands out. `[main-thread]`
    pub(crate) fn prepare_chunk(&self) -> Option<usize> {
        let bytes = self.save_state(true);
        let size = bytes.as_ref().map(|bytes| bytes.len());
        *self.reported_chunk.lock() = bytes;
        size
    }

    /// The state whose size the host was last told (`GetChunk`): never a newer one,
    /// whose size the host's buffer wasn't made for.
    pub(crate) fn reported_chunk(&self) -> Option<Arc<[u8]>> {
        self.reported_chunk.lock().clone()
    }

    /// Whether the plug-in's state is `bytes` (`CompareActiveChunk`, which hosts poll).
    /// The state is saved again only when something has changed it since the last save;
    /// a plug-in reports changes the backend can't see with `HostState::mark_dirty`.
    /// `[main-thread]`
    pub(crate) fn state_equals(&self, bytes: &[u8]) -> bool {
        let revision = self.state_revision.load(Ordering::Acquire);
        let current = self
            .saved
            .lock()
            .as_ref()
            .filter(|(saved_at, _)| *saved_at == revision)
            .map(|(_, bytes)| bytes.clone());
        current
            .or_else(|| self.save_state(false))
            .is_some_and(|state| *state == *bytes)
    }

    /// Restores a chunk and tells the host the values it changed. `[main-thread]`
    pub(crate) fn restore_state(&self, bytes: &[u8]) -> bool {
        let Some(state) = &self.caps.state else {
            return false;
        };
        // A value the host set earlier and the plug-in has yet to take would otherwise
        // land on top of the restored state.
        self.settle_params(true);
        if let Err(error) = state.restore_state(State {
            bytes: bytes.to_vec(),
        }) {
            log::warn!("aax: restoring the state failed: {error}");
            return false;
        }
        self.state_revision.fetch_add(1, Ordering::AcqRel);
        for param in self.params.iter() {
            let Some(core_id) = param.core_id else {
                continue;
            };
            let Ok(value) = self.caps.params.get_value(core_id) else {
                continue;
            };
            let normalized = param.to_normalized(value);
            if param.normalized() != normalized {
                param.store(normalized);
                if let Some(automation) = &self.automation {
                    automation.post_current(&param.aax_id, normalized);
                }
            }
        }
        true
    }
}
