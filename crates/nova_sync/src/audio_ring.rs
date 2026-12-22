//! A bounded single-producer single-consumer queue of audio frames, split into two owned
//! halves: a decoder thread feeding the audio thread, or the audio thread feeding a
//! writer thread.
//!
//! `pushed` and `popped` count frames since the start and only grow. The producer owns
//! `pushed` and the consumer owns `popped`; each publishes its count with a Release store
//! after touching samples and reads the other's with an Acquire load before touching any,
//! which hands every frame from one side to the other. Frame `n` lives at slot
//! `n % capacity`.
//!
//! The samples are atomics (their bits, as in [`SampleRing`](crate::SampleRing)), so the
//! module has no unsafe code: the counters decide which samples mean anything, and a
//! mistake in them could at worst read a stale sample.

use std::sync::atomic::Ordering;

use crate::cache_padded::CachePadded;
use crate::primitives::{Arc, AtomicU32, AtomicU64};

struct Shared {
    /// Interleaved sample bits.
    samples: Box<[AtomicU32]>,
    capacity: u64,
    channels: usize,
    pushed: CachePadded<AtomicU64>,
    popped: CachePadded<AtomicU64>,
}

impl Shared {
    fn sample(&self, frame: u64, channel: usize) -> &AtomicU32 {
        &self.samples[(frame % self.capacity) as usize * self.channels + channel]
    }
}

/// The writing half. `Send`, not `Clone`.
pub struct AudioProducer {
    shared: Arc<Shared>,
}

/// The reading half. `Send`, not `Clone`.
pub struct AudioConsumer {
    shared: Arc<Shared>,
}

/// A queue of at most `frames` frames (at least 1) of `channels` channels (at least 1).
/// Allocates once, here.
pub fn audio_ring(frames: usize, channels: usize) -> (AudioProducer, AudioConsumer) {
    let frames = frames.max(1);
    let channels = channels.max(1);
    let shared = Arc::new(Shared {
        samples: (0..frames * channels).map(|_| AtomicU32::new(0)).collect(),
        capacity: frames as u64,
        channels,
        pushed: CachePadded::new(AtomicU64::new(0)),
        popped: CachePadded::new(AtomicU64::new(0)),
    });
    (
        AudioProducer {
            shared: shared.clone(),
        },
        AudioConsumer { shared },
    )
}

impl AudioProducer {
    /// Room for this many more frames (the consumer can only make more meanwhile).
    pub fn writable(&self) -> usize {
        let shared = &*self.shared;
        let queued = shared.pushed.load(Ordering::Relaxed) - shared.popped.load(Ordering::Acquire);
        (shared.capacity - queued) as usize
    }

    /// Frames pushed since the start.
    pub fn pushed(&self) -> u64 {
        self.shared.pushed.load(Ordering::Relaxed)
    }

    /// Frames queued from frame `frame` on (counted as [`pushed`](Self::pushed) counts
    /// them): what the consumer still holds once it has [skipped](AudioConsumer::skip_to)
    /// there.
    pub fn queued_from(&self, frame: u64) -> usize {
        let shared = &*self.shared;
        let from = frame.max(shared.popped.load(Ordering::Acquire));
        shared.pushed.load(Ordering::Relaxed).saturating_sub(from) as usize
    }

    /// `[audio-thread]` safe. Queues up to `frames` frames (as many as fit) from `source`
    /// (one slice per channel, each at least `frames` long; missing channels are queued
    /// as silence) and returns how many.
    ///
    /// # Panics
    ///
    /// If a channel of `source` is shorter than the frames queued.
    pub fn push<C: AsRef<[f32]>>(&mut self, source: &[C], frames: usize) -> usize {
        let count = frames.min(self.writable());
        let shared = &*self.shared;
        let pushed = shared.pushed.load(Ordering::Relaxed);
        for channel in 0..shared.channels {
            let samples = source
                .get(channel)
                .map(|samples| &samples.as_ref()[..count]);
            for frame in 0..count {
                let value = samples.map_or(0.0, |samples| samples[frame]);
                shared
                    .sample(pushed + frame as u64, channel)
                    .store(value.to_bits(), Ordering::Relaxed);
            }
        }
        shared
            .pushed
            .store(pushed + count as u64, Ordering::Release);
        count
    }
}

impl AudioConsumer {
    /// Frames queued (the producer can only add more meanwhile).
    pub fn readable(&self) -> usize {
        let shared = &*self.shared;
        (shared.pushed.load(Ordering::Acquire) - shared.popped.load(Ordering::Relaxed)) as usize
    }

    /// Frames queued from frame `frame` on (counted as [`AudioProducer::pushed`] counts
    /// them): what [`readable`](Self::readable) would say after
    /// [`skip_to`](Self::skip_to).
    pub fn readable_from(&self, frame: u64) -> usize {
        let shared = &*self.shared;
        let from = frame.max(shared.popped.load(Ordering::Relaxed));
        shared.pushed.load(Ordering::Acquire).saturating_sub(from) as usize
    }

    /// `[audio-thread]` safe. Takes up to `frames` frames into `out` (one buffer per
    /// channel, each at least `frames` long; buffers past the ring's channels are left
    /// alone) and returns how many.
    ///
    /// # Panics
    ///
    /// If a buffer of `out` is shorter than the frames taken.
    pub fn pop<C: AsMut<[f32]>>(&mut self, out: &mut [C], frames: usize) -> usize {
        let count = frames.min(self.readable());
        let shared = &*self.shared;
        let popped = shared.popped.load(Ordering::Relaxed);
        for (channel, samples) in out.iter_mut().enumerate().take(shared.channels) {
            for (frame, sample) in samples.as_mut()[..count].iter_mut().enumerate() {
                let bits = shared
                    .sample(popped + frame as u64, channel)
                    .load(Ordering::Relaxed);
                *sample = f32::from_bits(bits);
            }
        }
        shared
            .popped
            .store(popped + count as u64, Ordering::Release);
        count
    }

    /// `[audio-thread]` safe. Drops the queued frames before frame `frame` (counted as
    /// [`AudioProducer::pushed`] counts them); frames not yet pushed stay to come.
    pub fn skip_to(&mut self, frame: u64) {
        let shared = &*self.shared;
        let popped = shared.popped.load(Ordering::Relaxed);
        let target = frame.min(shared.pushed.load(Ordering::Acquire));
        if target > popped {
            shared.popped.store(target, Ordering::Release);
        }
    }
}

impl std::fmt::Debug for AudioProducer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioProducer")
            .field("writable", &self.writable())
            .finish()
    }
}

impl std::fmt::Debug for AudioConsumer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioConsumer")
            .field("readable", &self.readable())
            .finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn frames_come_out_in_order_across_the_wrap() {
        let (mut tx, mut rx) = audio_ring(4, 2);
        let mut next = 0.0_f32;
        let mut expected = 0.0_f32;
        for _ in 0..5 {
            let left: Vec<f32> = (0..3).map(|n| next + n as f32).collect();
            let right: Vec<f32> = left.iter().map(|sample| -sample).collect();
            assert_eq!(tx.push(&[&left, &right], 3), 3);
            next += 3.0;
            let mut out = [[0.0_f32; 3]; 2];
            assert_eq!(rx.pop(&mut out, 3), 3);
            for (left, right) in out[0].iter().zip(&out[1]) {
                assert_eq!(*left, expected);
                assert_eq!(*right, -expected);
                expected += 1.0;
            }
        }
    }

    #[test]
    fn a_full_ring_takes_what_fits_and_missing_channels_are_silent() {
        let (mut tx, mut rx) = audio_ring(4, 2);
        assert_eq!(tx.push(&[[1.0_f32; 6]], 6), 4);
        assert_eq!(tx.writable(), 0);
        assert_eq!(rx.readable(), 4);
        let mut out = [[9.0_f32; 4]; 3];
        assert_eq!(rx.pop(&mut out, 4), 4);
        assert_eq!(out, [[1.0; 4], [0.0; 4], [9.0; 4]]);
    }

    #[test]
    fn skipping_drops_only_frames_already_pushed() {
        let (mut tx, mut rx) = audio_ring(8, 1);
        tx.push(&[[1.0_f32, 2.0, 3.0]], 3);
        assert_eq!((rx.readable_from(2), tx.queued_from(2)), (1, 1));
        assert_eq!((rx.readable_from(9), tx.queued_from(9)), (0, 0));
        rx.skip_to(2);
        assert_eq!(rx.readable(), 1);
        assert_eq!((rx.readable_from(0), tx.queued_from(0)), (1, 1));
        // Behind the reader, and past what was pushed.
        rx.skip_to(1);
        assert_eq!(rx.readable(), 1);
        rx.skip_to(10);
        assert_eq!(rx.readable(), 0);
        assert_eq!(tx.pushed(), 3);
        tx.push(&[[4.0_f32]], 1);
        let mut out = [[0.0_f32; 1]];
        assert_eq!(rx.pop(&mut out, 1), 1);
        assert_eq!(out[0][0], 4.0);
    }
}
