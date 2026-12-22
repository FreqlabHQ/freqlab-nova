//! The single-producer single-consumer ring every queue in the crate is built on, and
//! [`SpscRing`], the shared-reference queue built on it.
//!
//! `head` and `tail` count values popped and pushed since the start. They only grow
//! (wrapping at `usize::MAX`), so `tail - head` is the number queued, and a slot's index
//! is the count masked to the power-of-two slot array. The capacity asked for is kept
//! exactly: the array may be larger, the count of queued values never is.
//!
//! The producer owns `tail`, the consumer owns `head`. Each publishes its counter with a
//! Release store after touching a slot and reads the other's with an Acquire load before
//! touching one, which hands every slot from one side to the other. The two counters live
//! on separate cache lines.
//!
//! Each side also keeps the other's counter as it last read it, on its own cache line.
//! The other side's counter only grows, so a stale copy only understates the room or the
//! values queued: the producer rereads `head` only when the ring looks full by its copy,
//! the consumer rereads `tail` only when it looks empty. Streaming then touches the other
//! side's cache line once per lap instead of once per value: about 4.4 ns per value
//! between two threads instead of 23 (`benches/ring.rs`).

use std::mem::MaybeUninit;

use crate::cache_padded::CachePadded;
use crate::primitives::{AtomicBool, AtomicUsize, UnsafeCell};
use std::sync::atomic::Ordering;

/// One side's counter and its copy of the other side's, on one cache line.
struct Side {
    /// Values pushed (producer) or popped (consumer); written by this side only.
    count: AtomicUsize,
    /// The other side's counter as this side last read it. Read and written by this side
    /// only (Relaxed: the push or pop contract orders this side's calls).
    peer: AtomicUsize,
}

impl Side {
    fn new() -> CachePadded<Self> {
        CachePadded::new(Self {
            count: AtomicUsize::new(0),
            peer: AtomicUsize::new(0),
        })
    }
}

/// The two counters of a ring and the arithmetic on them. The slots are kept by the
/// caller, so rings of always-initialised slots ([`crate::slot_ring()`]) share this too.
pub(crate) struct Indices {
    /// The consumer's side: `head`, values popped, and its copy of `tail`.
    head: CachePadded<Side>,
    /// The producer's side: `tail`, values pushed, and its copy of `head`.
    tail: CachePadded<Side>,
    capacity: usize,
    mask: usize,
}

impl Indices {
    /// Indices for at most `capacity` values (at least 1), and the slot count to allocate.
    #[expect(
        clippy::expect_used,
        reason = "a capacity past half the address space could not be allocated either"
    )]
    pub(crate) fn new(capacity: usize) -> (Self, usize) {
        let capacity = capacity.max(1);
        let slots = capacity
            .checked_next_power_of_two()
            .expect("ring capacity overflows usize");
        let indices = Self {
            head: Side::new(),
            tail: Side::new(),
            capacity,
            mask: slots - 1,
        };
        (indices, slots)
    }

    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    pub(crate) fn slot(&self, count: usize) -> usize {
        count & self.mask
    }

    /// Producer: the count of the next slot to write, if there is room.
    #[inline]
    pub(crate) fn writable(&self) -> Option<usize> {
        let tail = self.tail.count.load(Ordering::Relaxed);
        // The copy was read with Acquire, so every slot before it is the producer's.
        if tail.wrapping_sub(self.tail.peer.load(Ordering::Relaxed)) < self.capacity {
            return Some(tail);
        }
        let head = self.head.count.load(Ordering::Acquire);
        self.tail.peer.store(head, Ordering::Relaxed);
        (tail.wrapping_sub(head) < self.capacity).then_some(tail)
    }

    /// Producer: hands the slot written at `tail` to the consumer.
    #[inline]
    pub(crate) fn publish_write(&self, tail: usize) {
        self.tail
            .count
            .store(tail.wrapping_add(1), Ordering::Release);
    }

    /// Consumer: the count of the oldest queued slot, if any.
    #[inline]
    pub(crate) fn readable(&self) -> Option<usize> {
        let head = self.head.count.load(Ordering::Relaxed);
        // The copy was read with Acquire, so every slot before it is published.
        if head != self.head.peer.load(Ordering::Relaxed) {
            return Some(head);
        }
        let tail = self.tail.count.load(Ordering::Acquire);
        self.head.peer.store(tail, Ordering::Relaxed);
        (head != tail).then_some(head)
    }

    /// Consumer: gives the slot read at `head` back to the producer.
    #[inline]
    pub(crate) fn publish_read(&self, head: usize) {
        self.head
            .count
            .store(head.wrapping_add(1), Ordering::Release);
    }

    /// Values queued. Exact on the producer or consumer thread up to what the other side
    /// does at the same moment; from a third thread, a snapshot.
    pub(crate) fn len(&self) -> usize {
        // Head first: tail only grows and never passes head + capacity, so reading it
        // second can only overstate, which the min caps.
        let head = self.head.count.load(Ordering::Acquire);
        let tail = self.tail.count.load(Ordering::Acquire);
        tail.wrapping_sub(head).min(self.capacity)
    }

    /// Both counters, for `Drop` (which has `&mut` access, so no other thread).
    pub(crate) fn range(&self) -> (usize, usize) {
        (
            self.head.count.load(Ordering::Relaxed),
            self.tail.count.load(Ordering::Relaxed),
        )
    }
}

/// A ring of owned values. Its methods are `unsafe` because the caller must guarantee one
/// producer and one consumer at a time; [`SpscRing`] and [`crate::spsc`] do.
pub(crate) struct Ring<T> {
    indices: Indices,
    slots: Box<[UnsafeCell<MaybeUninit<T>>]>,
}

// SAFETY: a value moves from the producer's thread to the consumer's, so `T: Send` is
// needed and enough. Each slot is touched by one side at a time: the producer writes slots
// in [tail, head + capacity), the consumer reads slots in [head, tail), and the
// Release/Acquire pairs on the counters hand each slot over.
unsafe impl<T: Send> Send for Ring<T> {}
// SAFETY: as above; shared access is limited to one producer and one consumer by the
// contracts of `push` and `pop`.
unsafe impl<T: Send> Sync for Ring<T> {}

impl<T> Ring<T> {
    pub(crate) fn new(capacity: usize) -> Self {
        let (indices, slots) = Indices::new(capacity);
        Self {
            indices,
            slots: (0..slots)
                .map(|_| UnsafeCell::new(MaybeUninit::uninit()))
                .collect(),
        }
    }

    pub(crate) fn indices(&self) -> &Indices {
        &self.indices
    }

    /// Queues `value`, or hands it back when the ring is full.
    ///
    /// # Safety
    ///
    /// No other `push` may run at the same time, and the previous `push` must
    /// happen-before this one (same thread, or handed over with Release/Acquire).
    #[inline]
    pub(crate) unsafe fn push(&self, value: T) -> Result<(), T> {
        let Some(tail) = self.indices.writable() else {
            return Err(value);
        };
        // SAFETY: the slot is outside [head, tail), so the consumer isn't reading it, and
        // the caller guarantees no other producer.
        self.slots[self.indices.slot(tail)].with_mut(|slot| unsafe { (*slot).write(value) });
        self.indices.publish_write(tail);
        Ok(())
    }

    /// The oldest queued value.
    ///
    /// # Safety
    ///
    /// No other `pop` may run at the same time, and the previous `pop` must happen-before
    /// this one.
    #[inline]
    pub(crate) unsafe fn pop(&self) -> Option<T> {
        let head = self.indices.readable()?;
        // SAFETY: the slot is in [head, tail): initialised by the producer (the Acquire
        // load of tail in `readable` saw it published) and read by this consumer only,
        // which then gives the slot back without reading it again.
        let value =
            self.slots[self.indices.slot(head)].with(|slot| unsafe { (*slot).assume_init_read() });
        self.indices.publish_read(head);
        Some(value)
    }
}

impl<T> Drop for Ring<T> {
    fn drop(&mut self) {
        let (head, tail) = self.indices.range();
        let mut count = head;
        while count != tail {
            // SAFETY: slots in [head, tail) hold initialised values nobody else owns.
            self.slots[self.indices.slot(count)]
                .with_mut(|slot| unsafe { (*slot).assume_init_drop() });
            count = count.wrapping_add(1);
        }
    }
}

/// A bounded, lock-free, single-producer single-consumer FIFO used through a shared
/// reference.
///
/// Pushing and popping never allocate, lock or block; a full queue refuses the push. It is
/// meant for one producer thread and one consumer thread, but the API is safe from any
/// number: a push (or pop) that overlaps another push (or pop) fails instead of racing
/// on a slot ([`push_waiting`](Self::push_waiting) waits its turn instead).
///
/// That safety costs a flag swap per push and per pop that finds a value: about 30 ns per
/// value when streaming between two threads, against about 4 ns for [`crate::spsc::channel`],
/// whose owned halves need no flags. Use the channel where each side has one owner and
/// values stream; this queue suits a few values per block reached through shared state.
///
/// Values still queued are dropped with the queue. A refused [`push`](Self::push) drops
/// its value on the caller's thread; use [`try_push`](Self::try_push) to get it back
/// (for values whose drop frees memory, on the audio thread).
pub struct SpscRing<T> {
    ring: Ring<T>,
    /// Held for the length of a push (with the producer's counter) and of a pop.
    pushing: CachePadded<AtomicBool>,
    popping: CachePadded<AtomicBool>,
}

impl<T: Send> SpscRing<T> {
    /// Holds up to `capacity` values (at least 1). Allocates once, here.
    ///
    /// # Panics
    ///
    /// When `capacity` rounded up to a power of two overflows `usize`.
    pub fn new(capacity: usize) -> Self {
        Self {
            ring: Ring::new(capacity),
            pushing: CachePadded::new(AtomicBool::new(false)),
            popping: CachePadded::new(AtomicBool::new(false)),
        }
    }

    /// The most values it holds at once.
    pub fn capacity(&self) -> usize {
        self.ring.indices().capacity()
    }

    /// Producer side. Returns false, dropping `value`, when the queue is full or another
    /// thread is pushing at the same moment.
    #[inline]
    pub fn push(&self, value: T) -> bool {
        self.try_push(value).is_ok()
    }

    /// Producer side. Hands `value` back when the queue is full or another thread is
    /// pushing at the same moment.
    ///
    /// # Errors
    ///
    /// `value` itself, when it wasn't queued: the caller keeps it, to retry or to drop
    /// on a thread where freeing it is allowed.
    #[inline]
    pub fn try_push(&self, value: T) -> Result<(), T> {
        // Acquire pairs with the Release below, so the previous pusher's slot write and
        // counter store happen-before this push (the contract of `Ring::push`).
        if self.pushing.swap(true, Ordering::Acquire) {
            return Err(value);
        }
        // SAFETY: holding `pushing` makes this the only producer.
        let result = unsafe { self.ring.push(value) };
        self.pushing.store(false, Ordering::Release);
        result
    }

    /// Producer side, for a queue several threads push to: waits out another thread's
    /// push instead of failing, so false (dropping `value`) means the queue is full. Not
    /// for the audio thread.
    pub fn push_waiting(&self, value: T) -> bool {
        let mut value = value;
        loop {
            match self.try_push(value) {
                Ok(()) => return true,
                Err(_) if self.free_slots() == 0 => return false,
                Err(back) => {
                    value = back;
                    std::thread::yield_now();
                }
            }
        }
    }

    /// Consumer side. `None` when the queue is empty or another thread is popping at the
    /// same moment.
    #[inline]
    pub fn pop(&self) -> Option<T> {
        // An empty queue (most audio-thread polls) answers from two loads, without the
        // flag's read-modify-write and release store. Touches no slot, so any thread may.
        if self.is_empty() {
            return None;
        }
        if self.popping.swap(true, Ordering::Acquire) {
            return None;
        }
        // SAFETY: holding `popping` makes this the only consumer.
        let value = unsafe { self.ring.pop() };
        self.popping.store(false, Ordering::Release);
        value
    }

    /// Consumer side. Drops every queued value, on this thread (so not on the audio thread
    /// when dropping frees memory). Values pushed meanwhile may stay.
    pub fn clear(&self) {
        while self.pop().is_some() {}
    }

    /// Room for this many more values. Exact on the producer's thread (the consumer can
    /// only make more room meanwhile).
    pub fn free_slots(&self) -> usize {
        self.capacity() - self.ring.indices().len()
    }

    /// Values queued (a snapshot when the other side is running).
    pub fn len(&self) -> usize {
        self.ring.indices().len()
    }

    /// Whether nothing is queued (a snapshot when the other side is running).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T> std::fmt::Debug for SpscRing<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpscRing")
            .field("capacity", &self.ring.indices().capacity())
            .field("len", &self.ring.indices().len())
            .finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use std::collections::{HashSet, VecDeque};
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn free_counts_the_room_left() {
        let ring = SpscRing::new(4);
        assert_eq!(ring.free_slots(), 4);
        for value in 0..3 {
            ring.push(value);
        }
        assert_eq!(ring.free_slots(), 1);
        ring.pop();
        assert_eq!(ring.free_slots(), 2);
        ring.push(9);
        ring.push(9);
        assert_eq!(ring.free_slots(), 0);
        assert!(!ring.push(9));
    }

    #[test]
    fn pushes_that_wait_from_several_threads_all_land_until_the_queue_is_full() {
        const EACH: usize = if cfg!(miri) { 20 } else { 5_000 };
        let ring = SpscRing::new(4 * EACH);
        std::thread::scope(|scope| {
            for thread in 0..4 {
                let ring = &ring;
                scope.spawn(move || {
                    for value in 0..EACH {
                        assert!(ring.push_waiting(thread * EACH + value), "never refused");
                    }
                });
            }
        });
        let mut values: Vec<usize> = std::iter::from_fn(|| ring.pop()).collect();
        values.sort_unstable();
        assert_eq!(values, (0..4 * EACH).collect::<Vec<_>>());
        let full = SpscRing::new(1);
        assert!(full.push_waiting(1));
        assert!(!full.push_waiting(2), "full: refused, not waited on");
    }

    #[test]
    fn a_capacity_that_is_not_a_power_of_two_is_kept_exactly() {
        let ring = SpscRing::new(3);
        assert_eq!(ring.capacity(), 3);
        assert!(ring.push(1) && ring.push(2) && ring.push(3));
        assert_eq!(ring.try_push(4), Err(4), "full at three");
        assert_eq!(ring.pop(), Some(1));
        assert!(ring.push(4));
        assert_eq!(
            [ring.pop(), ring.pop(), ring.pop(), ring.pop()],
            [Some(2), Some(3), Some(4), None]
        );
        assert!(ring.is_empty());
        assert_eq!(SpscRing::<u8>::new(0).capacity(), 1);
    }

    #[test]
    fn random_pushes_and_pops_match_a_vecdeque() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for capacity in [1, 2, 3, 5, 8, 13] {
            let ring = SpscRing::new(capacity);
            let mut model = VecDeque::new();
            for value in 0..if cfg!(miri) { 300 } else { 20_000 } {
                if next() % 3 == 0 {
                    assert_eq!(ring.pop(), model.pop_front());
                } else {
                    let accepted = ring.push(value);
                    assert_eq!(accepted, model.len() < capacity);
                    if accepted {
                        model.push_back(value);
                    }
                }
                assert_eq!(ring.len(), model.len());
            }
        }
    }

    #[test]
    fn values_still_queued_are_dropped_with_the_queue_and_refused_ones_come_back() {
        let marker = Arc::new(());
        let ring = SpscRing::new(2);
        assert!(ring.try_push(marker.clone()).is_ok());
        assert!(ring.try_push(marker.clone()).is_ok());
        let refused = ring.try_push(marker.clone()).expect_err("full");
        assert_eq!(Arc::strong_count(&marker), 4);
        drop(refused);
        ring.clear();
        assert!(ring.is_empty());
        assert_eq!(Arc::strong_count(&marker), 1);
        assert!(ring.try_push(marker.clone()).is_ok());
        drop(ring);
        assert_eq!(Arc::strong_count(&marker), 1);
    }

    #[test]
    fn counters_that_wrap_past_usize_max_keep_working() {
        let ring = SpscRing::new(3);
        let start = usize::MAX - 4;
        let indices = &ring.ring.indices;
        for side in [&indices.head, &indices.tail] {
            side.count.store(start, Ordering::Relaxed);
            side.peer.store(start, Ordering::Relaxed);
        }
        for value in 0..20 {
            assert!(ring.push(value));
            assert!(ring.push(value + 100));
            assert_eq!(ring.len(), 2);
            assert_eq!(ring.pop(), Some(value));
            assert_eq!(ring.pop(), Some(value + 100));
        }
    }

    #[test]
    fn concurrent_producers_never_duplicate_or_lose_values() {
        // Not the intended use (one producer), but it must stay sound: every value
        // popped was pushed exactly once, and every accepted push is popped.
        let ring = Arc::new(SpscRing::new(64));
        let accepted = Arc::new(AtomicUsize::new(0));
        let per_producer = if cfg!(miri) { 50 } else { 2_000 };
        let producers: Vec<_> = (0..4)
            .map(|producer| {
                let ring = ring.clone();
                let accepted = accepted.clone();
                std::thread::spawn(move || {
                    for value in 0..per_producer {
                        if ring.push(producer * 10_000 + value) {
                            accepted.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                })
            })
            .collect();
        let mut seen = HashSet::new();
        let mut done = false;
        while !done {
            done = producers.iter().all(|producer| producer.is_finished());
            while let Some(value) = ring.pop() {
                assert!(seen.insert(value), "{value} popped twice");
            }
            std::thread::yield_now();
        }
        for producer in producers {
            producer.join().unwrap();
        }
        while let Some(value) = ring.pop() {
            assert!(seen.insert(value), "{value} popped twice");
        }
        assert_eq!(seen.len(), accepted.load(Ordering::Relaxed));
    }

    #[test]
    fn producer_and_consumer_threads_see_every_value_in_order() {
        let ring = Arc::new(SpscRing::<Box<u32>>::new(16));
        let count = if cfg!(miri) { 200 } else { 100_000 };
        let producer = {
            let ring = ring.clone();
            std::thread::spawn(move || {
                let mut next = Box::new(0);
                while *next < count {
                    let value = *next;
                    match ring.try_push(next) {
                        Ok(()) => next = Box::new(value + 1),
                        Err(back) => {
                            next = back;
                            std::thread::yield_now();
                        }
                    }
                }
            })
        };
        let mut expected = 0;
        while expected < count {
            if let Some(value) = ring.pop() {
                assert_eq!(*value, expected);
                expected += 1;
            } else {
                std::thread::yield_now();
            }
        }
        producer.join().unwrap();
    }
}
