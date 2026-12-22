//! The processing load, measured only while something reads it.
//!
//! Timing every `process` call costs two clock reads, and most of the time nobody looks at
//! the result. So the audio thread measures only while a reader is active: every read
//! ([`ProcessLoad::load`], [`ProcessLoad::overruns`]) keeps measuring on for the next
//! [`WATCH_SECONDS`] of audio, and each activation measures its first seconds so a read
//! soon after it has something to show. A meter polled every half second (`useCpuLoad`) or
//! read in `MainThread::idle` stays live; an unwatched plugin reads no clock at all.

use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(not(target_family = "wasm"))]
use std::time::Instant;

/// How long one read keeps the audio thread measuring, in seconds of audio.
#[cfg(not(target_family = "wasm"))]
pub(crate) const WATCH_SECONDS: f64 = 2.0;

#[derive(Debug, Default)]
pub(crate) struct ProcessLoad {
    measurer: nova_dsp::LoadMeasurer,
    /// Bumped by every read; the audio thread starts a watch window when it changes.
    reads: AtomicU32,
}

impl ProcessLoad {
    /// The smoothed load, 0..=1 (the last measured value: 0 until something has read it
    /// during processing). Keeps the audio thread measuring.
    pub(crate) fn load(&self) -> f64 {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.measurer.load()
    }

    /// Blocks that took longer than the audio they produced while measured, since
    /// activation. Keeps the audio thread measuring.
    pub(crate) fn overruns(&self) -> u32 {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.measurer.overruns()
    }
}

/// The audio thread's side: decides per call whether to time it. One relaxed load per
/// call while nobody watches.
#[cfg(not(target_family = "wasm"))]
#[derive(Debug, Default)]
pub(crate) struct LoadWatch {
    seen: u32,
    samples_left: u64,
    window: u64,
}

#[cfg(not(target_family = "wasm"))]
impl LoadWatch {
    pub(crate) fn new(sample_rate: f64, load: &ProcessLoad) -> Self {
        Self {
            // Reads before activation start the first window too.
            seen: load.reads.load(Ordering::Relaxed).wrapping_sub(1),
            samples_left: 0,
            window: (WATCH_SECONDS * sample_rate.max(0.0)) as u64,
        }
    }

    /// `[audio-thread]` Called at the start of a `process` call of `frames` samples:
    /// the time to hand to [`ProcessLoad::finish`] when someone reads the load, else
    /// `None` (and no clock read).
    #[inline]
    pub(crate) fn start(&mut self, load: &ProcessLoad, frames: usize) -> Option<Instant> {
        let reads = load.reads.load(Ordering::Relaxed);
        if reads != self.seen {
            self.seen = reads;
            self.samples_left = self.window;
        }
        if self.samples_left == 0 {
            return None;
        }
        self.samples_left = self.samples_left.saturating_sub(frames as u64);
        Some(Instant::now())
    }
}

// The measuring side: a host's audio thread. The web build has no load meter.
#[cfg(not(target_family = "wasm"))]
impl ProcessLoad {
    /// `[main-thread]` Clears the load for a new activation.
    pub(crate) fn reset(&self, sample_rate: f64, max_block: usize) {
        self.measurer.reset(sample_rate, max_block);
    }

    /// `[audio-thread]` Registers a call [`LoadWatch::start`] timed: the whole call,
    /// framework included.
    #[inline]
    pub(crate) fn finish(&self, started: Option<Instant>, frames: usize) {
        if let Some(started) = started {
            self.measurer.register(started.elapsed(), frames);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_timed_only_while_the_load_is_read() {
        fn run(watch: &mut LoadWatch, load: &ProcessLoad, call: impl FnOnce()) {
            let started = watch.start(load, 480);
            call();
            load.finish(started, 480);
        }
        let load = ProcessLoad::default();
        load.reset(48_000.0, 480);
        let mut watch = LoadWatch::new(48_000.0, &load);
        let slow = || std::thread::sleep(std::time::Duration::from_millis(15));
        // Nobody has read it since activation began: the first window comes from the
        // activation itself, so a host that reads right after activating sees values.
        run(&mut watch, &load, slow);
        assert!(load.measurer.load() > 0.0, "measured in the first window");
        assert_eq!(load.overruns(), 1);

        // Unwatched after the window runs out: no clock read, nothing registered.
        let mut watch = LoadWatch {
            seen: load.reads.load(Ordering::Relaxed),
            samples_left: 0,
            window: 96_000,
        };
        run(&mut watch, &load, slow);
        assert_eq!(load.measurer.overruns(), 1, "not measured while unwatched");

        // A read starts a window of two seconds of audio.
        assert_eq!(load.overruns(), 1);
        run(&mut watch, &load, slow);
        assert_eq!(load.measurer.overruns(), 2);
        for _ in 0..199 {
            run(&mut watch, &load, || ());
        }
        run(&mut watch, &load, slow);
        assert_eq!(
            load.measurer.overruns(),
            2,
            "the window ended after 96,000 samples"
        );
    }
}
