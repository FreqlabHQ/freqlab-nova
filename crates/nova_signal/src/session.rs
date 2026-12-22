//! Per-editor signal session: an analysis worker that keeps only the latest frame of each
//! signal, and a UI-tick batcher that sends whatever changed within a byte budget.
//!
//! Frame dropping is by construction: each signal has one slot. A new frame replaces an
//! unsent one (counted as `superseded`), so a throttled editor never builds a backlog.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;

use crate::analysis::{AnalyzerInput, make_analyzer};
use crate::frame::{BATCH_HEADER_BYTES, SignalFrame, encode_batch};
use crate::{SignalSource, SignalSources, SignalSpec};

/// The most bytes one UI tick sends an editor, unless the caller says otherwise.
pub const DEFAULT_BUDGET_BYTES: usize = 16 * 1024;
/// How often the worker analyses each running signal.
pub const DEFAULT_ANALYSIS_INTERVAL: Duration = Duration::from_millis(16);

struct Slot {
    frame: SignalFrame,
    // Sequence of the newest frame handed to the batcher.
    sent_sequence: u64,
}

#[derive(Default)]
struct Counters {
    produced: AtomicU64,
    superseded: AtomicU64,
    sent: AtomicU64,
    budget_deferred: AtomicU64,
    analysis_micros_total: AtomicU64,
}

/// Counters for tests and diagnostics.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionStats {
    /// Frames the worker produced.
    pub produced: u64,
    /// Frames replaced before they were sent: dropped stale frames.
    pub superseded: u64,
    /// Frames sent to the page.
    pub sent: u64,
    /// Times a changed frame waited a tick because the batch was over budget.
    pub budget_deferred: u64,
    /// Mean analysis time per produced frame, in microseconds.
    pub mean_analysis_micros: u64,
}

struct Shared {
    sources: Arc<SignalSources>,
    specs: Vec<SignalSpec>,
    slots: Vec<Mutex<Slot>>,
    subscribed: Vec<AtomicBool>,
    visible: AtomicBool,
    stop: AtomicBool,
    interval: Duration,
    counters: Counters,
}

impl Shared {
    fn is_running(&self, index: usize) -> bool {
        self.visible.load(Ordering::Acquire) && self.subscribed[index].load(Ordering::Acquire)
    }
}

/// One editor's signals: the analysis worker and the batcher its UI tick drives.
///
/// The session belongs to the editor's UI thread. Its own state is in cells, not locks,
/// so it isn't `Sync`: only the worker's slots are shared between threads.
pub struct SignalSession {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    /// Per tap: whether this session holds a subscriber count on it.
    held_taps: RefCell<Vec<bool>>,
    /// The signal the next batch starts from.
    next_start: Cell<usize>,
    /// The frames of the batch being built, kept for their buffers.
    batch_frames: RefCell<Vec<SignalFrame>>,
}

impl std::fmt::Debug for SignalSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignalSession")
            .field("running", &self.worker.is_some())
            .finish_non_exhaustive()
    }
}

impl SignalSession {
    /// Starts the worker. Nothing is analysed until signals are subscribed.
    ///
    /// # Errors
    ///
    /// The system's error when the worker thread can't be started.
    pub fn spawn(sources: Arc<SignalSources>, specs: Vec<SignalSpec>) -> std::io::Result<Self> {
        Self::spawn_with_interval(sources, specs, DEFAULT_ANALYSIS_INTERVAL)
    }

    /// [`spawn`](Self::spawn) with the worker analysing every `interval`.
    ///
    /// # Errors
    ///
    /// The system's error when the worker thread can't be started.
    pub fn spawn_with_interval(
        sources: Arc<SignalSources>,
        specs: Vec<SignalSpec>,
        interval: Duration,
    ) -> std::io::Result<Self> {
        let slots = specs
            .iter()
            .map(|spec| {
                Mutex::new(Slot {
                    frame: SignalFrame {
                        signal_id: spec.id,
                        kind: spec.kind,
                        sequence: 0,
                        sample_rate: 0.0,
                        sample_position: 0,
                        data: Vec::new(),
                    },
                    sent_sequence: 0,
                })
            })
            .collect();
        let subscribed = specs.iter().map(|_| AtomicBool::new(false)).collect();
        let tap_count = sources.taps.len();
        let shared = Arc::new(Shared {
            sources,
            specs,
            slots,
            subscribed,
            visible: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            interval,
            counters: Counters::default(),
        });
        let worker = std::thread::Builder::new()
            .name("nova-signals".into())
            .spawn({
                let shared = shared.clone();
                move || run_worker(&shared)
            })?;
        Ok(Self {
            shared,
            worker: Some(worker),
            held_taps: RefCell::new(vec![false; tap_count]),
            next_start: Cell::new(0),
            batch_frames: RefCell::new(Vec::new()),
        })
    }

    /// The signals this session can send.
    pub fn specs(&self) -> &[SignalSpec] {
        &self.shared.specs
    }

    /// Replaces the subscription set. Unknown IDs are ignored; returns how many matched.
    pub fn set_subscriptions(&self, signal_ids: &[u32]) -> usize {
        let mut matched = 0;
        for (index, spec) in self.shared.specs.iter().enumerate() {
            let on = signal_ids.contains(&spec.id);
            matched += usize::from(on);
            let was_on = self.shared.subscribed[index].swap(on, Ordering::AcqRel);
            if on {
                let mut slot = self.shared.slots[index].lock();
                if was_on {
                    // A new subscriber (a reloaded page) gets the latest frame at once.
                    slot.sent_sequence = 0;
                } else {
                    // The frame held is from before the signal stopped: only frames
                    // analysed from now on go out.
                    slot.sent_sequence = slot.frame.sequence;
                }
            }
        }
        self.update_taps();
        matched
    }

    /// Pauses analysis while the editor is hidden, and resumes it when shown. Frames held
    /// from before a pause aren't sent after it: the next ones are analysed after it.
    pub fn set_visible(&self, visible: bool) {
        let was_visible = self.shared.visible.swap(visible, Ordering::AcqRel);
        if visible && !was_visible {
            for slot in &self.shared.slots {
                let mut slot = slot.lock();
                slot.sent_sequence = slot.frame.sequence;
            }
        }
        self.update_taps();
        if visible {
            self.unpark();
        }
    }

    fn unpark(&self) {
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
    }

    fn update_taps(&self) {
        for (tap_index, holding) in self.held_taps.borrow_mut().iter_mut().enumerate() {
            let needed = self.shared.specs.iter().enumerate().any(|(index, spec)| {
                spec.source == SignalSource::Tap(tap_index) && self.shared.is_running(index)
            });
            let tap = &self.shared.sources.taps[tap_index].1;
            match (*holding, needed) {
                (false, true) => tap.add_subscriber(),
                (true, false) => tap.remove_subscriber(),
                _ => {}
            }
            *holding = needed;
        }
        self.unpark();
    }

    /// `[ui-thread]` Collects changed frames into one encoded batch within `budget_bytes`.
    /// Returns `None` when nothing changed. Frames that don't fit wait for the next tick,
    /// starting from a rotating index so no signal starves.
    pub fn collect(&self, budget_bytes: usize, out: &mut Vec<u8>) -> Option<usize> {
        let count = self.shared.specs.len();
        if count == 0 || !self.shared.visible.load(Ordering::Acquire) {
            return None;
        }
        let mut frames = self.batch_frames.borrow_mut();
        let mut used = BATCH_HEADER_BYTES;
        let mut batched = 0;
        let start = self.next_start.get();
        self.next_start.set((start + 1) % count);
        for step in 0..count {
            let index = (start + step) % count;
            if !self.shared.subscribed[index].load(Ordering::Acquire) {
                continue;
            }
            let mut slot = self.shared.slots[index].lock();
            if slot.frame.sequence == 0 || slot.frame.sequence <= slot.sent_sequence {
                continue;
            }
            let len = slot.frame.encoded_len();
            if used + len > budget_bytes && batched > 0 {
                self.shared
                    .counters
                    .budget_deferred
                    .fetch_add(1, Ordering::Relaxed);
                continue;
            }
            used += len;
            slot.sent_sequence = slot.frame.sequence;
            if frames.len() == batched {
                frames.push(slot.frame.clone());
            } else {
                frames[batched].clone_from(&slot.frame);
            }
            batched += 1;
        }
        if batched == 0 {
            return None;
        }
        encode_batch(&frames[..batched], out);
        self.shared
            .counters
            .sent
            .fetch_add(batched as u64, Ordering::Relaxed);
        Some(batched)
    }

    /// The counters so far.
    pub fn stats(&self) -> SessionStats {
        let c = &self.shared.counters;
        let produced = c.produced.load(Ordering::Relaxed);
        SessionStats {
            produced,
            superseded: c.superseded.load(Ordering::Relaxed),
            sent: c.sent.load(Ordering::Relaxed),
            budget_deferred: c.budget_deferred.load(Ordering::Relaxed),
            mean_analysis_micros: c
                .analysis_micros_total
                .load(Ordering::Relaxed)
                .checked_div(produced)
                .unwrap_or(0),
        }
    }

    /// Stops analysis, releases tap subscriptions and joins the worker. Idempotent.
    pub fn shutdown(&mut self) {
        self.shared.visible.store(false, Ordering::Release);
        self.update_taps();
        self.shared.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            if worker.join().is_err() {
                log::error!("signal worker panicked");
            }
        }
    }
}

impl Drop for SignalSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_worker(shared: &Shared) {
    let mut analyzers: Vec<_> = shared
        .specs
        .iter()
        .map(|spec| make_analyzer(spec.kind, spec.size))
        .collect();
    let mut scratch = Vec::new();
    while !shared.stop.load(Ordering::Acquire) {
        let any_running = (0..shared.specs.len()).any(|index| shared.is_running(index));
        if !any_running {
            // Parked until a subscription or show unparks it; the timeout guards against a
            // missed unpark.
            std::thread::park_timeout(Duration::from_millis(250));
            continue;
        }
        std::thread::park_timeout(shared.interval);
        for (index, spec) in shared.specs.iter().enumerate() {
            if shared.stop.load(Ordering::Acquire) {
                return;
            }
            if !shared.is_running(index) {
                continue;
            }
            let started = std::time::Instant::now();
            let (input, sample_rate) = match spec.source {
                SignalSource::Tap(tap) => {
                    let tap = &shared.sources.taps[tap].1;
                    (AnalyzerInput::Tap(tap), tap.sample_rate())
                }
                SignalSource::Notes => (
                    AnalyzerInput::Notes(&shared.sources.notes),
                    shared
                        .sources
                        .taps
                        .first()
                        .map_or(0.0, |(_, tap)| tap.sample_rate()),
                ),
            };
            let Some(position) = analyzers[index].analyze(input, &mut scratch) else {
                continue;
            };
            let micros = started.elapsed().as_micros() as u64;
            let mut slot = shared.slots[index].lock();
            if slot.frame.sequence > slot.sent_sequence {
                shared.counters.superseded.fetch_add(1, Ordering::Relaxed);
            }
            slot.frame.sequence += 1;
            slot.frame.sample_rate = sample_rate;
            slot.frame.sample_position = position;
            slot.frame.data.clear();
            slot.frame.data.extend_from_slice(&scratch);
            drop(slot);
            shared.counters.produced.fetch_add(1, Ordering::Relaxed);
            shared
                .counters
                .analysis_micros_total
                .fetch_add(micros, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::decode_batch;
    use crate::{SignalKind, SignalTap};

    fn sources() -> Arc<SignalSources> {
        Arc::new(SignalSources::new(vec![(
            "output".into(),
            Arc::new(SignalTap::new()),
        )]))
    }

    fn specs(sources: &SignalSources) -> Vec<SignalSpec> {
        vec![
            SignalSpec::new("output.spectrum", SignalKind::Fft, "output", 512, sources).unwrap(),
            SignalSpec::new("output.peak", SignalKind::Peak, "output", 1, sources).unwrap(),
        ]
    }

    fn feed_until(tap: &SignalTap, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out");
            tap.write(&[0.25; 256]);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn analysis_runs_only_while_subscribed_and_visible() {
        let sources = sources();
        let tap = sources.taps[0].1.clone();
        let session = SignalSession::spawn(sources.clone(), specs(&sources)).unwrap();
        assert!(!tap.is_enabled());
        session.set_subscriptions(&[crate::frame::fnv1a_32("output.peak")]);
        assert!(tap.is_enabled());
        session.set_visible(false);
        assert!(!tap.is_enabled());
        session.set_visible(true);
        assert!(tap.is_enabled());
        session.set_subscriptions(&[]);
        assert!(!tap.is_enabled());
    }

    #[test]
    fn sends_only_latest_frames_and_counts_dropped_ones() {
        let sources = sources();
        let tap = sources.taps[0].1.clone();
        let session = SignalSession::spawn_with_interval(
            sources.clone(),
            specs(&sources),
            Duration::from_millis(1),
        )
        .unwrap();
        let ids: Vec<u32> = session.specs().iter().map(|s| s.id).collect();
        session.set_subscriptions(&ids);
        // Let the worker produce many frames without collecting: they must supersede.
        feed_until(&tap, || session.stats().superseded >= 10);

        let mut bytes = Vec::new();
        let sent = session.collect(DEFAULT_BUDGET_BYTES, &mut bytes).unwrap();
        assert_eq!(sent, 2, "one frame per signal, no backlog");
        let frames = decode_batch(&bytes).unwrap();
        assert_eq!(frames.len(), 2);
        assert!(frames.iter().all(|f| f.sequence > 1));
    }

    #[test]
    fn budget_defers_frames_without_starving_any_signal() {
        let sources = sources();
        let tap = sources.taps[0].1.clone();
        let session = SignalSession::spawn_with_interval(
            sources.clone(),
            specs(&sources),
            Duration::from_millis(1),
        )
        .unwrap();
        let ids: Vec<u32> = session.specs().iter().map(|s| s.id).collect();
        session.set_subscriptions(&ids);
        feed_until(&tap, || session.stats().produced >= 4);

        // A budget that fits only one frame at a time.
        let budget = BATCH_HEADER_BYTES + 32 + 512 * 4;
        let mut seen = std::collections::HashSet::new();
        let mut bytes = Vec::new();
        for _ in 0..20 {
            tap.write(&[0.25; 256]);
            std::thread::sleep(Duration::from_millis(3));
            if session.collect(budget, &mut bytes).is_some() {
                assert!(bytes.len() <= budget, "batch over budget");
                for frame in decode_batch(&bytes).unwrap() {
                    seen.insert(frame.signal_id);
                }
            }
        }
        assert_eq!(seen.len(), 2, "both signals were delivered");
        assert!(session.stats().budget_deferred > 0);
    }

    /// Feeds the tap until the session has frames to send, and returns them.
    fn next_frames(session: &SignalSession, tap: &SignalTap) -> Vec<SignalFrame> {
        let mut bytes = Vec::new();
        feed_until(tap, || {
            session.collect(DEFAULT_BUDGET_BYTES, &mut bytes).is_some()
        });
        decode_batch(&bytes).unwrap()
    }

    #[test]
    fn frames_from_before_a_pause_are_not_sent_after_it() {
        let sources = sources();
        let tap = sources.taps[0].1.clone();
        let session = SignalSession::spawn_with_interval(
            sources.clone(),
            specs(&sources),
            Duration::from_millis(1),
        )
        .unwrap();
        let peak = crate::frame::fnv1a_32("output.peak");
        let mut bytes = Vec::new();
        session.set_subscriptions(&[peak]);
        let first = next_frames(&session, &tap)[0].sequence;
        // Produced but not yet sent when the signal stops, with every sample written
        // analysed (the worker runs every millisecond).
        feed_until(&tap, || session.stats().produced > first);
        std::thread::sleep(Duration::from_millis(30));
        session.set_subscriptions(&[]);
        let held = session.shared.slots[1].lock().frame.sequence;
        assert!(held > first);

        session.set_subscriptions(&[peak]);
        assert!(session.collect(DEFAULT_BUDGET_BYTES, &mut bytes).is_none());
        assert!(next_frames(&session, &tap)[0].sequence > held);

        // A subscriber added while it streams gets the latest frame at once.
        session.set_subscriptions(&[peak]);
        assert!(session.collect(DEFAULT_BUDGET_BYTES, &mut bytes).is_some());

        // The same across a hide.
        feed_until(&tap, || {
            let slot = session.shared.slots[1].lock();
            slot.frame.sequence > slot.sent_sequence
        });
        std::thread::sleep(Duration::from_millis(30));
        session.set_visible(false);
        let held = session.shared.slots[1].lock().frame.sequence;
        session.set_visible(true);
        assert!(session.collect(DEFAULT_BUDGET_BYTES, &mut bytes).is_none());
        assert!(next_frames(&session, &tap)[0].sequence > held);
    }

    #[test]
    fn hidden_session_sends_nothing_and_shutdown_releases_taps() {
        let sources = sources();
        let tap = sources.taps[0].1.clone();
        let mut session = SignalSession::spawn(sources.clone(), specs(&sources)).unwrap();
        let ids: Vec<u32> = session.specs().iter().map(|s| s.id).collect();
        session.set_subscriptions(&ids);
        session.set_visible(false);
        let mut bytes = Vec::new();
        assert!(session.collect(DEFAULT_BUDGET_BYTES, &mut bytes).is_none());
        session.set_visible(true);
        assert!(tap.is_enabled());
        session.shutdown();
        assert!(!tap.is_enabled());
        session.shutdown();
    }
}
