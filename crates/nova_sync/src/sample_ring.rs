//! An overwriting ring of `f32` samples with one writer that never waits and readers that
//! detect when what they copied was overwritten.

use std::sync::atomic::Ordering;

use crate::primitives::{AtomicU32, AtomicU64, fence};

/// A single-writer, many-reader sample ring for audio taps (meters, scopes, spectrum
/// analysis). The writer (the audio thread) stores samples and publishes its position; it
/// never waits and never allocates. Readers copy a window and get told if any of it was
/// overwritten while they copied; when they fall behind they lose old samples, the writer
/// never slows down.
///
/// Samples are atomics, so readers racing the writer is defined behaviour; the position
/// says how much is valid. The writer publishes the position at least every `chunk`
/// samples, so its unpublished stores run at most one chunk ahead of the position a reader
/// sees. Readers keep that margin: a window can be at most `capacity - chunk` samples, and
/// a copy is valid if, after copying, the writer can't have reached its first sample's slot
/// again (`position + chunk - start <= capacity`).
///
/// That margin relies on the chunk's sample stores not becoming visible before the
/// previous chunk's position store; a release store alone doesn't stop later relaxed stores
/// from overtaking it (on ARM). So each chunk starts with a release fence, paired with an
/// acquire fence in the reader between its sample loads and its second position load. If
/// a reader saw any sample of a chunk, the fences make the position store before that
/// chunk visible to it. `tests/loom.rs` checks this argument.
pub struct SampleRing {
    position: AtomicU64,
    samples: Box<[AtomicU32]>,
    mask: usize,
    chunk: usize,
}

impl SampleRing {
    /// `capacity` samples (rounded up to a power of two, at least 2), publishing at least
    /// every `chunk` samples (at least 1, less than the capacity). Allocates once, here.
    ///
    /// # Panics
    ///
    /// When `capacity` rounded up to a power of two overflows `usize`.
    #[expect(
        clippy::expect_used,
        reason = "a capacity past half the address space could not be allocated either"
    )]
    pub fn new(capacity: usize, chunk: usize) -> Self {
        let capacity = capacity
            .max(2)
            .checked_next_power_of_two()
            .expect("ring capacity overflows usize");
        Self {
            position: AtomicU64::new(0),
            samples: (0..capacity).map(|_| AtomicU32::new(0)).collect(),
            mask: capacity - 1,
            chunk: chunk.clamp(1, capacity - 1),
        }
    }

    /// Samples the ring holds.
    pub fn capacity(&self) -> usize {
        self.samples.len()
    }

    /// The longest window a reader can copy.
    pub fn max_window(&self) -> usize {
        self.capacity() - self.chunk
    }

    /// Total samples written (published).
    pub fn position(&self) -> u64 {
        self.position.load(Ordering::Acquire)
    }

    /// `[audio-thread]` Appends samples. Never blocks, never allocates. One writer only: a
    /// second writer at the same time doesn't cause undefined behaviour but scrambles the
    /// data.
    pub fn write(&self, block: &[f32]) {
        // Only the writer stores the position, so a relaxed load reads its own value.
        let mut position = self.position.load(Ordering::Relaxed);
        for chunk in block.chunks(self.chunk) {
            // Keeps this chunk's sample stores after the previous chunk's position store;
            // see the type's docs.
            fence(Ordering::Release);
            for (offset, sample) in chunk.iter().enumerate() {
                let slot = (position as usize).wrapping_add(offset) & self.mask;
                self.samples[slot].store(sample.to_bits(), Ordering::Relaxed);
            }
            position += chunk.len() as u64;
            self.position.store(position, Ordering::Release);
        }
    }

    /// Copies the newest `out.len()` samples. Returns the position they end at, or `None`
    /// when there isn't enough data yet or the window was overwritten while copying.
    pub fn read_latest(&self, out: &mut [f32]) -> Option<u64> {
        let end = self.position();
        let start = end.checked_sub(out.len() as u64)?;
        self.copy_range(start, out).then_some(end)
    }

    /// Copies samples `[start, start + out.len())`. Returns false if any of them have
    /// already been overwritten or haven't been written yet.
    pub fn copy_range(&self, start: u64, out: &mut [f32]) -> bool {
        let len = out.len() as u64;
        if out.len() > self.max_window() || start.saturating_add(len) > self.position() {
            return false;
        }
        for (offset, sample) in out.iter_mut().enumerate() {
            let slot = (start as usize).wrapping_add(offset) & self.mask;
            *sample = f32::from_bits(self.samples[slot].load(Ordering::Relaxed));
        }
        // Keeps the relaxed sample loads above before the position load below; see the
        // type's docs.
        fence(Ordering::Acquire);
        let after = self.position.load(Ordering::Relaxed);
        after + self.chunk as u64 - start <= self.capacity() as u64
    }

    /// The oldest position a reader can still copy from.
    pub fn oldest_readable(&self) -> u64 {
        self.position().saturating_sub(self.max_window() as u64)
    }
}

impl std::fmt::Debug for SampleRing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SampleRing")
            .field("capacity", &self.capacity())
            .field("chunk", &self.chunk)
            .field("position", &self.position())
            .finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn returns_the_newest_window_and_waits_for_enough_data() {
        let ring = SampleRing::new(4096, 1024);
        ring.write(&[1.0; 10]);
        assert_eq!(ring.read_latest(&mut [0.0; 64]), None);
        let samples: Vec<f32> = (10..3000).map(|i| i as f32).collect();
        ring.write(&samples);
        let mut out = [0.0; 4];
        assert_eq!(ring.read_latest(&mut out), Some(3000));
        assert_eq!(out, [2996.0, 2997.0, 2998.0, 2999.0]);
    }

    #[test]
    fn wraps_without_blocking_and_rejects_overwritten_ranges() {
        let ring = SampleRing::new(4096, 1024);
        let samples: Vec<f32> = (0..4096 * 3 + 17).map(|i| i as f32).collect();
        ring.write(&samples);
        let mut out = vec![0.0; 2048];
        assert_eq!(ring.read_latest(&mut out), Some(samples.len() as u64));
        assert_eq!(*out.last().unwrap(), (samples.len() - 1) as f32);
        assert!(!ring.copy_range(0, &mut out), "the start is long gone");
        assert!(ring.copy_range(ring.oldest_readable(), &mut out));
        assert!(!ring.copy_range(ring.oldest_readable() - 1, &mut out));
        assert!(!ring.copy_range(0, &mut vec![0.0; ring.max_window() + 1]));
    }

    #[test]
    fn sizes_are_rounded_to_something_usable() {
        let ring = SampleRing::new(3, 0);
        assert_eq!((ring.capacity(), ring.max_window()), (4, 3));
        let ring = SampleRing::new(0, 99);
        assert_eq!((ring.capacity(), ring.max_window()), (2, 1));
    }

    #[test]
    fn a_reader_thread_only_accepts_windows_that_match_what_was_written() {
        let ring = std::sync::Arc::new(SampleRing::new(64, 8));
        let total = if cfg!(miri) { 400 } else { 200_000 };
        let writer = {
            let ring = ring.clone();
            std::thread::spawn(move || {
                let mut next = 0_u32;
                while next < total {
                    let block: Vec<f32> = (next..next + 5).map(|i| i as f32).collect();
                    ring.write(&block);
                    next += 5;
                }
            })
        };
        let mut out = [0.0_f32; 16];
        while !writer.is_finished() {
            if let Some(end) = ring.read_latest(&mut out) {
                for (offset, &sample) in out.iter().enumerate() {
                    assert_eq!(sample, (end as usize - out.len() + offset) as f32);
                }
            }
        }
        writer.join().unwrap();
    }
}
