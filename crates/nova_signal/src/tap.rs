//! Lock-free single-writer sample tap shared by the audio thread and analysis workers.
//!
//! The audio thread stores samples into a fixed ring of atomics and publishes its write
//! position. It never waits and never allocates. When readers fall behind, the oldest
//! samples are overwritten: a full buffer drops data instead of blocking.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use nova_sync::SampleRing;

/// Samples a tap keeps: enough for the largest FFT a signal can ask for (4096 bins use a
/// 16384-point FFT) plus a publish chunk of margin. A power of two.
pub const TAP_CAPACITY: usize = 32_768;
/// The writer publishes its position at least this often; readers keep one chunk of
/// margin (see [`SampleRing`]).
pub(crate) const PUBLISH_CHUNK: usize = 1024;

const _: () = assert!(TAP_CAPACITY.is_power_of_two());

/// A [`SampleRing`] of [`TAP_CAPACITY`] samples, plus whether anyone is listening and the
/// rate the samples were made at.
pub struct SignalTap {
    subscribers: AtomicU32,
    sample_rate_bits: AtomicU64,
    /// Allocated up front ([`SignalTap::new`]) or by the first subscriber
    /// ([`SignalTap::lazy`]).
    ring: std::sync::OnceLock<SampleRing>,
}

impl std::fmt::Debug for SignalTap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignalTap")
            .field("subscribers", &self.subscribers)
            .field("enabled", &self.is_enabled())
            .finish_non_exhaustive()
    }
}

impl Default for SignalTap {
    fn default() -> Self {
        Self::new()
    }
}

impl SignalTap {
    /// A tap with its ring allocated now.
    pub fn new() -> Self {
        let tap = Self::lazy();
        tap.allocate();
        tap
    }

    /// A tap whose ring (128 KiB) is allocated on the main thread when the first subscriber
    /// arrives. Until then writes are dropped and reads find nothing. For taps most
    /// instances never read, such as a plugin's input and output.
    pub fn lazy() -> Self {
        Self {
            subscribers: AtomicU32::new(0),
            sample_rate_bits: AtomicU64::new(48_000.0_f64.to_bits()),
            ring: std::sync::OnceLock::new(),
        }
    }

    fn allocate(&self) -> &SampleRing {
        self.ring
            .get_or_init(|| SampleRing::new(TAP_CAPACITY, PUBLISH_CHUNK))
    }

    /// `[audio-thread]` True while at least one visible editor subscribes to a signal
    /// fed by this tap. The processor skips the tap entirely otherwise.
    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.subscribers.load(Ordering::Relaxed) > 0
    }

    /// `[main-thread]` Called at activation so frames carry the rate they were made at.
    pub fn set_sample_rate(&self, sample_rate: f64) {
        self.sample_rate_bits
            .store(sample_rate.to_bits(), Ordering::Relaxed);
    }

    /// The rate the samples are made at (48 kHz until [`set_sample_rate`] says).
    ///
    /// [`set_sample_rate`]: Self::set_sample_rate
    pub fn sample_rate(&self) -> f64 {
        f64::from_bits(self.sample_rate_bits.load(Ordering::Relaxed))
    }

    pub(crate) fn add_subscriber(&self) {
        // Before the count: the audio thread writes once it sees a subscriber.
        self.allocate();
        self.subscribers.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn remove_subscriber(&self) {
        let _ = self
            .subscribers
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                Some(count.saturating_sub(1))
            });
    }

    /// Current write position (total samples written).
    pub fn position(&self) -> u64 {
        self.ring.get().map_or(0, SampleRing::position)
    }

    /// `[audio-thread]` Appends samples. Never blocks, never allocates.
    pub fn write(&self, block: &[f32]) {
        if let Some(ring) = self.ring.get() {
            ring.write(block);
        }
    }

    /// Copies the newest `out.len()` samples. Returns the position they end at, or `None`
    /// when there isn't enough data yet or the window was overwritten while copying.
    pub fn read_latest(&self, out: &mut [f32]) -> Option<u64> {
        self.ring.get()?.read_latest(out)
    }

    /// Copies samples `[start, start + out.len())`. Returns false if any of them have
    /// already been overwritten or haven't been written yet.
    pub fn copy_range(&self, start: u64, out: &mut [f32]) -> bool {
        self.ring
            .get()
            .is_some_and(|ring| ring.copy_range(start, out))
    }

    /// The oldest position a reader can still copy from safely.
    pub fn oldest_readable(&self) -> u64 {
        self.ring.get().map_or(0, SampleRing::oldest_readable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lazy_tap_allocates_for_its_first_subscriber() {
        let tap = SignalTap::lazy();
        tap.write(&[1.0; 2048]);
        assert_eq!(tap.position(), 0, "nowhere to write yet");
        assert_eq!(tap.read_latest(&mut [0.0; 4]), None);
        tap.add_subscriber();
        tap.write(&[1.0; 2048]);
        assert_eq!(tap.position(), 2048);
        assert_eq!(tap.read_latest(&mut [0.0; 4]), Some(2048));
    }

    #[test]
    fn returns_newest_window() {
        let tap = SignalTap::new();
        let samples: Vec<f32> = (0..3000).map(|i| i as f32).collect();
        tap.write(&samples);
        let mut out = vec![0.0; 4];
        assert_eq!(tap.read_latest(&mut out), Some(3000));
        assert_eq!(out, vec![2996.0, 2997.0, 2998.0, 2999.0]);
    }

    #[test]
    fn waits_for_enough_data() {
        let tap = SignalTap::new();
        tap.write(&[1.0; 10]);
        assert_eq!(tap.read_latest(&mut [0.0; 64]), None);
    }

    #[test]
    fn wraps_without_blocking_and_rejects_overwritten_ranges() {
        let tap = SignalTap::new();
        let samples: Vec<f32> = (0..TAP_CAPACITY * 3 + 17).map(|i| i as f32).collect();
        tap.write(&samples);
        let mut out = vec![0.0; 2048];
        assert_eq!(tap.read_latest(&mut out), Some(samples.len() as u64));
        assert_eq!(*out.last().unwrap(), (samples.len() - 1) as f32);
        // The start of the stream is long gone.
        assert!(!tap.copy_range(0, &mut out));
        assert!(tap.copy_range(tap.oldest_readable(), &mut out));
    }

    #[test]
    fn subscriber_count_saturates() {
        let tap = SignalTap::new();
        tap.remove_subscriber();
        assert!(!tap.is_enabled());
        tap.add_subscriber();
        assert!(tap.is_enabled());
        tap.remove_subscriber();
        tap.remove_subscriber();
        assert!(!tap.is_enabled());
    }

    #[test]
    fn write_does_not_allocate() {
        let tap = SignalTap::new();
        let block = vec![0.5_f32; 4096];
        nova_alloc_check::assert_no_alloc(|| {
            for _ in 0..8 {
                tap.write(&block);
            }
        });
    }
}
