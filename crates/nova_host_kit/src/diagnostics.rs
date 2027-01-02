//! What a host knows about the plugin it runs, for a diagnostics panel: processing load,
//! latency, buses, faults and timings.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nova_graph::{Node, NodeLayout, ProcessContext};

use crate::slot::QuietMeter;
use serde::Serialize;

/// The sample rate assumed until the host activates at one.
pub(crate) const ASSUMED_SAMPLE_RATE: f64 = 48_000.0;

/// Processing time of a node, measured on the audio thread without allocating or
/// locking: total nanoseconds and the block time they were spent in.
#[derive(Debug, Default)]
pub struct LoadMeter {
    busy_ns: AtomicU64,
    audio_ns: AtomicU64,
    peak_permille: AtomicU32,
    blocks: AtomicU64,
}

/// Load since the last [`LoadMeter::take`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadReading {
    /// Time processing divided by the audio's duration (0.25: a quarter of real time).
    pub average: f64,
    /// The worst single block.
    pub peak: f64,
    /// Blocks processed.
    pub blocks: u64,
}

impl LoadMeter {
    fn record(&self, busy: Duration, audio: Duration) {
        let busy_ns = busy.as_nanos() as u64;
        let audio_ns = audio.as_nanos().max(1) as u64;
        self.busy_ns.fetch_add(busy_ns, Ordering::Relaxed);
        self.audio_ns.fetch_add(audio_ns, Ordering::Relaxed);
        self.blocks.fetch_add(1, Ordering::Relaxed);
        let permille = (busy_ns.saturating_mul(1000) / audio_ns).min(u64::from(u32::MAX)) as u32;
        self.peak_permille.fetch_max(permille, Ordering::Relaxed);
    }

    /// The load since the last call (main thread).
    pub fn take(&self) -> LoadReading {
        let busy = self.busy_ns.swap(0, Ordering::Relaxed);
        let audio = self.audio_ns.swap(0, Ordering::Relaxed);
        LoadReading {
            average: if audio == 0 {
                0.0
            } else {
                busy as f64 / audio as f64
            },
            peak: f64::from(self.peak_permille.swap(0, Ordering::Relaxed)) / 1000.0,
            blocks: self.blocks.swap(0, Ordering::Relaxed),
        }
    }
}

/// Wraps a node and measures it (the hosted plugin, out of process including the
/// round trip to its helper).
pub struct MeteredNode {
    inner: Box<dyn Node>,
    meter: Arc<LoadMeter>,
    sample_rate: f64,
    /// How long its output has been silent, when watched.
    quiet: Option<Arc<QuietMeter>>,
}

impl std::fmt::Debug for MeteredNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeteredNode")
            .field("inner", &self.inner.name())
            .field("sample_rate", &self.sample_rate)
            .finish_non_exhaustive()
    }
}

impl MeteredNode {
    /// Measures `inner` into `meter`; the meter may be shared with the thread that reads it.
    pub fn new(inner: Box<dyn Node>, meter: Arc<LoadMeter>) -> Self {
        Self {
            inner,
            meter,
            sample_rate: ASSUMED_SAMPLE_RATE,
            quiet: None,
        }
    }

    /// Also measures how long `inner`'s output has been silent into `quiet`.
    #[must_use]
    pub fn with_quiet(mut self, quiet: Arc<QuietMeter>) -> Self {
        self.quiet = Some(quiet);
        self
    }
}

impl Node for MeteredNode {
    fn layout(&self) -> NodeLayout {
        self.inner.layout()
    }

    fn latency(&self) -> u32 {
        self.inner.latency()
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn prepare(&mut self, sample_rate: f64, max_block: usize) {
        self.sample_rate = sample_rate;
        self.inner.prepare(sample_rate, max_block);
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        // `Instant::now` reads the monotonic clock without a system call on macOS
        // (mach_absolute_time) and Linux (vDSO).
        let start = Instant::now();
        self.inner.process(context);
        let audio = Duration::from_secs_f64(context.frames() as f64 / self.sample_rate.max(1.0));
        self.meter.record(start.elapsed(), audio);
        if let Some(quiet) = &self.quiet {
            let frames = context.frames();
            let silent = nova_plugin_host::is_silent(
                context
                    .outputs()
                    .iter()
                    .map(|channel| &channel[..frames.min(channel.len())]),
            );
            quiet.record(frames, silent);
        }
    }

    fn reset(&mut self) {
        self.inner.reset();
    }
}

/// How serious a logged event is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Routine: a load, a reload, a swap.
    Info,
    /// Something went wrong but the plugin plays on (a refused state, a failed build).
    Warning,
    /// The plugin stopped or couldn't load (also logged with `log::warn!`).
    Error,
}

/// One line of the diagnostics log.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    /// Milliseconds since the log started.
    pub at_ms: u64,
    /// How serious it is.
    pub level: Level,
    /// The event, for the user.
    pub message: String,
}

/// The last events about the hosted plugin: loads, reloads, swaps, faults, crashes.
pub struct EventLog {
    start: Instant,
    entries: VecDeque<LogEntry>,
    capacity: usize,
}

impl std::fmt::Debug for EventLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventLog")
            .field("entries", &self.entries.len())
            .field("capacity", &self.capacity)
            .field("last", &self.entries.back())
            .finish_non_exhaustive()
    }
}

impl EventLog {
    /// An empty log keeping the newest `capacity` entries (at least one).
    pub fn new(capacity: usize) -> Self {
        Self {
            start: Instant::now(),
            entries: VecDeque::with_capacity(capacity),
            capacity: capacity.max(1),
        }
    }

    /// Adds an entry, dropping the oldest when full, and writes it to the `log` crate too.
    /// Allocates; call it off the audio thread.
    pub fn push(&mut self, level: Level, message: impl Into<String>) {
        let message = message.into();
        match level {
            Level::Error => log::warn!("{message}"),
            _ => log::debug!("{message}"),
        }
        if self.entries.len() == self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(LogEntry {
            at_ms: self.start.elapsed().as_millis() as u64,
            level,
            message,
        });
    }

    /// The entries kept, oldest first.
    pub fn entries(&self) -> impl Iterator<Item = &LogEntry> {
        self.entries.iter()
    }
}

/// How long the steps of the last load took.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Timings {
    /// Resolving and loading (or spawning) the plugin, in milliseconds.
    pub load_ms: f64,
    /// Restoring or carrying over its state, in milliseconds.
    pub state_ms: f64,
    /// Activating it and swapping it into the graph, in milliseconds.
    pub activate_ms: f64,
    /// From the request (a click, a new build) to audio running through the new plugin.
    pub total_ms: f64,
}

pub(crate) fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Everything the diagnostics panel shows.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostics {
    /// The hosted plugin's name; empty when nothing is hosted.
    pub name: String,
    /// Its format's name (`CLAP`, `VST3`, `AU`).
    pub format: String,
    /// Its version, as its source names it.
    pub version: String,
    /// `in-process` or `out-of-process`.
    pub isolation: String,
    /// The helper process's ID, out of process.
    pub process_id: Option<u32>,
    /// The plugin's own latency in samples (0 while inactive).
    pub latency: u32,
    /// What the host reports to its own host (with any padding).
    pub reported_latency: u32,
    /// The plugin's tail, as text (`Samples(4800)`, `Infinite`); `None` when it doesn't say.
    pub tail: Option<String>,
    /// Channels per audio input bus, main first.
    pub inputs: Vec<u32>,
    /// Channels per audio output bus, main first.
    pub outputs: Vec<u32>,
    /// The plugin takes notes.
    pub midi_input: bool,
    /// How many parameters it has.
    pub params: usize,
    /// Processing load since the last reading.
    pub load: LoadReading,
    /// Callbacks the plugin made from a thread its format doesn't allow (in-process CLAP,
    /// debug builds).
    pub thread_violations: u32,
    /// Out of process: blocks the helper answered late, and blocks skipped, in this
    /// activation.
    pub dropouts: (u32, u32),
    /// How long the last load's steps took.
    pub timings: Timings,
    /// The newest events, oldest first.
    pub log: Vec<LogEntry>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_graph::EventBuffer;
    use nova_graph::nodes::FnNode;

    #[test]
    fn the_meter_measures_without_allocating() {
        let meter = Arc::new(LoadMeter::default());
        let slow = FnNode::new(
            NodeLayout::audio(1, 1),
            |_context: &mut ProcessContext<'_>| {
                let until = Instant::now() + Duration::from_micros(500);
                while Instant::now() < until {}
            },
        );
        let mut node = MeteredNode::new(Box::new(slow), meter.clone());
        node.prepare(48_000.0, 480);
        let input = vec![vec![0.0; 480]];
        let mut output = vec![vec![0.0; 480]];
        let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
        for _ in 0..4 {
            let mut context =
                ProcessContext::new(480, &input, &mut output, &events_in, &mut events_out, None);
            nova_alloc_check::assert_no_alloc(|| node.process(&mut context));
        }
        let reading = meter.take();
        // 0.5 ms of work per 10 ms block: about 5% (a busy machine only adds).
        assert_eq!(reading.blocks, 4);
        assert!(
            reading.average >= 0.045 && reading.peak >= 0.045,
            "{reading:?}"
        );
        assert_eq!(meter.take().blocks, 0);
    }

    #[test]
    fn the_log_keeps_the_newest_entries() {
        let mut log = EventLog::new(2);
        log.push(Level::Info, "one");
        log.push(Level::Warning, "two");
        log.push(Level::Error, "three");
        let messages: Vec<&str> = log.entries().map(|e| e.message.as_str()).collect();
        assert_eq!(messages, ["two", "three"]);
    }
}
