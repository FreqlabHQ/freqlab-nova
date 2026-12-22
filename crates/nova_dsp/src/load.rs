//! Processing load and overruns.
//!
//! The audio thread times each block ([`LoadMeasurer::time_block`], or
//! [`register`](LoadMeasurer::register) with a duration it measured) and any other thread
//! reads the smoothed load and the overrun count through a shared reference (wrap it in
//! an `Arc`). Everything is atomics: no locks, no allocation, never blocks either side.
//! Load is the time spent rendering over the real time the block represents, smoothed
//! per block (each block moves it 20% of the way); an overrun ("xrun") is a block that
//! took longer than its own duration.
//! Expect one writer (the audio thread); several writers only race on the smoothing.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// How far each block moves the smoothed load toward its own.
const SMOOTHING: f64 = 0.2;

/// CPU load and overrun counter for an audio callback.
#[derive(Debug, Default)]
pub struct LoadMeasurer {
    /// Seconds of audio per sample (0 until a usable rate is set): f64 bits.
    seconds_per_sample: AtomicU64,
    /// Smoothed load as f64 bits.
    load: AtomicU64,
    overruns: AtomicU32,
    /// Block size [`time_block`](Self::time_block) assumes when given 0 frames.
    block_size: AtomicU32,
}

impl LoadMeasurer {
    /// A meter for blocks of `block_size` frames at `sample_rate` (see
    /// [`reset`](Self::reset)).
    pub fn new(sample_rate: f64, block_size: usize) -> Self {
        let measurer = Self::default();
        measurer.reset(sample_rate, block_size);
        measurer
    }

    /// Clears the load and overrun count for a new rate and block size (call on
    /// activation). An unusable sample rate turns measuring off until the next reset.
    pub fn reset(&self, sample_rate: f64, block_size: usize) {
        let per_sample = if crate::limits::is_usable_rate(sample_rate) {
            1.0 / sample_rate
        } else {
            0.0
        };
        self.seconds_per_sample
            .store(per_sample.to_bits(), Ordering::Relaxed);
        self.block_size.store(
            u32::try_from(block_size).unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
        self.load.store(0.0_f64.to_bits(), Ordering::Relaxed);
        self.overruns.store(0, Ordering::Relaxed);
    }

    /// Records that rendering `frames` samples took `elapsed`. Blocks of 0 frames and
    /// measurements before a usable [`reset`](Self::reset) are ignored.
    pub fn register(&self, elapsed: Duration, frames: usize) {
        let per_sample = f64::from_bits(self.seconds_per_sample.load(Ordering::Relaxed));
        let available = frames as f64 * per_sample;
        if available.is_nan() || available <= 0.0 {
            return;
        }
        let used = elapsed.as_secs_f64();
        let proportion = used / available;
        let previous = f64::from_bits(self.load.load(Ordering::Relaxed));
        let next = previous + SMOOTHING * (proportion - previous);
        self.load.store(next.to_bits(), Ordering::Relaxed);
        if used > available {
            self.overruns.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Times the scope until the returned guard drops, as a block of `frames` samples (0
    /// uses the block size given to [`reset`](Self::reset)). `Instant::now` reads the
    /// monotonic clock without locking or allocating.
    pub fn time_block(&self, frames: usize) -> BlockTimer<'_> {
        let frames = if frames == 0 {
            self.block_size.load(Ordering::Relaxed) as usize
        } else {
            frames
        };
        BlockTimer {
            owner: self,
            start: Instant::now(),
            frames,
        }
    }

    /// Smoothed load, 0..=1 (1 is a full core's worth of real time).
    pub fn load(&self) -> f64 {
        f64::from_bits(self.load.load(Ordering::Relaxed)).clamp(0.0, 1.0)
    }

    /// [`load`](Self::load) × 100.
    pub fn load_percent(&self) -> f64 {
        self.load() * 100.0
    }

    /// Blocks that took longer than they last, since the last reset.
    pub fn overruns(&self) -> u32 {
        self.overruns.load(Ordering::Relaxed)
    }
}

/// Registers the time since it was made when it drops.
#[derive(Debug)]
pub struct BlockTimer<'a> {
    owner: &'a LoadMeasurer,
    start: Instant,
    frames: usize,
}

impl Drop for BlockTimer<'_> {
    fn drop(&mut self) {
        self.owner.register(self.start.elapsed(), self.frames);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_is_smoothed_and_overruns_are_counted() {
        // 480 frames at 48 kHz last 10 ms.
        let meter = LoadMeasurer::new(48_000.0, 480);
        meter.register(Duration::from_millis(5), 480);
        // 0 + 0.2 × (0.5 − 0) = 0.1.
        assert!((meter.load() - 0.1).abs() < 1e-12);
        meter.register(Duration::from_millis(5), 480);
        assert!((meter.load() - 0.18).abs() < 1e-12);
        assert_eq!(meter.overruns(), 0);
        meter.register(Duration::from_millis(20), 480);
        assert_eq!(meter.overruns(), 1);
        assert!((meter.load() - (0.18 + 0.2 * (2.0 - 0.18))).abs() < 1e-12);
        for _ in 0..100 {
            meter.register(Duration::from_millis(30), 480);
        }
        assert_eq!(meter.load(), 1.0, "clamped to a proportion");
        assert_eq!(meter.load_percent(), 100.0);
        // A timed scope registers when it drops.
        meter.reset(48_000.0, 480);
        drop(meter.time_block(0));
        assert!(meter.load() < 0.1 && meter.overruns() == 0);
        // Degenerate rates and empty blocks are ignored.
        for rate in [0.0, f64::NAN, -1.0, f64::INFINITY] {
            meter.reset(rate, 480);
            meter.register(Duration::from_secs(1), 480);
            assert_eq!((meter.load(), meter.overruns()), (0.0, 0));
        }
        meter.reset(48_000.0, 480);
        meter.register(Duration::from_secs(1), 0);
        assert_eq!((meter.load(), meter.overruns()), (0.0, 0));
    }

    #[test]
    fn readers_on_other_threads_see_the_audio_threads_measurements() {
        let meter = std::sync::Arc::new(LoadMeasurer::new(48_000.0, 64));
        let audio = {
            let meter = meter.clone();
            std::thread::spawn(move || {
                for _ in 0..10 {
                    meter.register(Duration::from_millis(10), 48);
                }
            })
        };
        audio.join().unwrap();
        assert_eq!(meter.overruns(), 10);
        assert!(meter.load() > 0.8);
    }
}
