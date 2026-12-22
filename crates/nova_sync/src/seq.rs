//! A sequence counter: the version number of a seqlock, for data that is already made of
//! atomics (a parameter store), so readers can tell whether a group of values was read
//! whole.

use std::sync::atomic::Ordering;

use crate::primitives::{AtomicU64, fence};

/// Lets a reader (the audio thread) take a consistent snapshot of several atomics that a
/// writer (the main thread) replaces together, without the reader ever waiting.
///
/// The writer wraps its stores in [`write`](Self::write): the counter is odd while it
/// runs and moves to the next even value when it's done. The reader wraps its loads in
/// [`read`](Self::read), which returns `None` if a write was running or happened while it
/// read; the reader keeps what it had and tries again later. The counter also tells the
/// reader that a write happened since it last looked ([`generation`](Self::generation)).
///
/// The protected data must be atomics (loads and stores of any ordering): readers race
/// with the writer by design, and only atomics make that race defined. Only one write may
/// run at a time; writers on different threads must be serialised by the caller.
///
/// The orderings follow Boehm, "Can seqlocks get along with programming language memory
/// models?" (MSPC 2012): the writer fences after making the counter odd, the reader fences
/// before reading it the second time.
#[derive(Debug, Default)]
pub struct SeqCounter {
    sequence: AtomicU64,
}

/// Makes the counter even again when a write ends, even if the write panicked, so readers
/// aren't locked out for good.
struct WriteEnd<'a>(&'a AtomicU64);

impl Drop for WriteEnd<'_> {
    fn drop(&mut self) {
        // Release: the protected stores happen-before a reader that sees the even value.
        self.0.fetch_add(1, Ordering::Release);
    }
}

impl SeqCounter {
    /// A counter at generation 0, no write running.
    pub fn new() -> Self {
        Self {
            sequence: AtomicU64::new(0),
        }
    }

    /// `[main-thread]` Runs `stores` as one write. Readers that overlap any part of it get
    /// `None`.
    pub fn write<R>(&self, stores: impl FnOnce() -> R) -> R {
        let previous = self.sequence.fetch_add(1, Ordering::Relaxed);
        debug_assert!(previous.is_multiple_of(2), "SeqCounter writes overlapped");
        // A reader whose loads see any of the stores below synchronises with this fence
        // (through its own acquire fence), so its second counter load sees the odd value.
        fence(Ordering::Release);
        let _end = WriteEnd(&self.sequence);
        stores()
    }

    /// `[audio-thread]` Runs `loads` and returns their result with the generation they
    /// belong to, or `None` if a write was running or ran meanwhile. Never waits.
    #[inline]
    pub fn read<R>(&self, loads: impl FnOnce() -> R) -> Option<(R, u64)> {
        let before = self.sequence.load(Ordering::Acquire);
        if before % 2 == 1 {
            return None;
        }
        let value = loads();
        // Keeps the loads above before the counter load below: an Acquire load alone
        // doesn't stop earlier loads from moving after it.
        fence(Ordering::Acquire);
        let after = self.sequence.load(Ordering::Relaxed);
        (after == before).then_some((value, before / 2))
    }

    /// The number of completed writes (one still running doesn't count). Compare with the
    /// generation [`read`](Self::read) returned to notice a write since then.
    pub fn generation(&self) -> u64 {
        self.sequence.load(Ordering::Acquire) / 2
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn reads_see_generations_and_a_running_write_blocks_reads() {
        let counter = SeqCounter::new();
        assert_eq!(counter.read(|| 7), Some((7, 0)));
        let inside = counter.write(|| counter.read(|| ()));
        assert_eq!(inside, None, "a read during the write fails");
        assert_eq!(counter.generation(), 1);
        assert_eq!(counter.read(|| 8), Some((8, 1)));
        assert_eq!(counter.read(|| counter.write(|| 9)), None);
        assert_eq!(counter.generation(), 2);
    }

    #[test]
    fn a_panicking_write_still_ends() {
        let counter = SeqCounter::new();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            counter.write(|| panic!("writer failed"))
        }));
        assert!(caught.is_err());
        assert_eq!(counter.read(|| ()), Some(((), 1)));
    }

    #[test]
    fn a_reader_never_sees_half_a_write() {
        let counter = Arc::new(SeqCounter::new());
        let pair = Arc::new([AtomicU32::new(0), AtomicU32::new(0)]);
        let rounds = if cfg!(miri) { 50 } else { 20_000 };
        let writer = {
            let (counter, pair) = (counter.clone(), pair.clone());
            std::thread::spawn(move || {
                for value in 1..=rounds {
                    counter.write(|| {
                        pair[0].store(value, Ordering::Relaxed);
                        pair[1].store(value, Ordering::Relaxed);
                    });
                }
            })
        };
        let mut whole = 0;
        while !writer.is_finished() || whole == 0 {
            if let Some(((a, b), _)) = counter.read(|| {
                (
                    pair[0].load(Ordering::Relaxed),
                    pair[1].load(Ordering::Relaxed),
                )
            }) {
                assert_eq!(a, b, "torn read");
                whole += 1;
            }
            std::thread::yield_now();
        }
        writer.join().unwrap();
    }
}
