//! The plug-in's state through chunks, and the host's values it must have taken first.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use nova_plugin_api::State;

use super::Instance;

/// How long a state save waits for a running algorithm to take the values the host has
/// just set: more than the longest block lasts at the lowest sample rate.
const SETTLE_TIMEOUT: Duration = Duration::from_millis(200);

impl Instance {
    /// Makes the plug-in take every value the host has set before its state is read, and
    /// returns whether it has. While blocks run, the next block takes them: a flush from
    /// here would hold the processing state and silence that block. With
    /// `wait_for_blocks` (the host saving or loading a chunk) this waits for that block;
    /// without it (the compare light, which hosts poll) it returns at once, and a value
    /// still on its way goes to the next block. Only a block that starts at the moment this
    /// finds nothing processing can still meet the flush and be silent.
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
        self.sync_values_from_plugin();
        true
    }

    /// Reads every parameter's value back from the plug-in and tells the host the ones
    /// that changed. `[main-thread]`
    pub(super) fn sync_values_from_plugin(&self) {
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
    }
}
