//! [`FrameRing`]: a single-producer single-consumer queue of variable-length byte
//! messages, each with a small header, moved a whole message at a time.
//!
//! The bytes live in one ring and the headers (with each message's length) in another.
//! The producer copies a message's bytes in first and pushes its header second, so the
//! header's Release/Acquire hand-over (see `ring.rs`) also hands over the bytes: a
//! consumer that sees a header sees all of its bytes. The consumer gives the bytes' room
//! back by publishing its read position after copying them out.
//!
//! Both copies are slice copies (two at most, when a message wraps the end of the
//! storage), so a message costs about what a `memcpy` of its length does.

use crate::cache_padded::CachePadded;
use crate::primitives::{AtomicBool, AtomicU64, UnsafeCell};
use crate::ring::Ring;
use std::sync::atomic::Ordering;

struct Entry<H> {
    header: H,
    len: usize,
}

/// One message taken by [`FrameRing::pop_into`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame<H> {
    /// The header it was pushed with.
    pub header: H,
    /// Its length in bytes.
    pub len: usize,
    /// Whether its bytes were appended to the output. False when they didn't fit in the
    /// output's spare capacity: the message is then dropped.
    pub copied: bool,
}

/// A bounded, lock-free, single-producer single-consumer FIFO of byte messages with a
/// `Copy` header each, used through a shared reference.
///
/// A message is queued whole or not at all, and taken whole. Pushing and popping never
/// allocate, lock or block. Like [`SpscRing`](crate::SpscRing), it is meant for one
/// producer thread and one consumer thread but is safe from any number: a push (or pop)
/// that overlaps another push (or pop) fails as a whole instead of interleaving bytes.
pub struct FrameRing<H> {
    headers: Ring<Entry<H>>,
    /// Always initialised; the producer writes `[written, read + len)`, the consumer
    /// reads `[read, written)`, both positions counted in bytes since the start and
    /// reduced modulo the length for indexing. They are `u64` so that they never wrap: a
    /// count that wraps indexes correctly only when the length divides the counter's range.
    bytes: Box<[UnsafeCell<u8>]>,
    /// Bytes copied in so far. The producer's alone (Relaxed; `pushing` orders pushes).
    written: CachePadded<AtomicU64>,
    /// Bytes copied out so far. Stored by the consumer with Release after it has finished
    /// with them, loaded by the producer with Acquire before it reuses their room.
    read: CachePadded<AtomicU64>,
    /// Held for the length of a push and of a pop.
    pushing: CachePadded<AtomicBool>,
    popping: CachePadded<AtomicBool>,
}

// SAFETY: headers move between threads (`H: Send`); the byte storage is plain `u8`s that
// each side touches only in its own range, handed over by the header ring's and `read`'s
// Release/Acquire pairs, with one producer and one consumer enforced by the two flags.
unsafe impl<H: Send> Send for FrameRing<H> {}
// SAFETY: as above.
unsafe impl<H: Send> Sync for FrameRing<H> {}

impl<H: Copy + Send> FrameRing<H> {
    /// Holds up to `frames` messages totalling up to `bytes` bytes (at least 1 each).
    /// Allocates once, here.
    ///
    /// # Panics
    ///
    /// When `frames` rounded up to a power of two overflows `usize`.
    pub fn new(frames: usize, bytes: usize) -> Self {
        Self::starting_at(frames, bytes, 0)
    }

    /// [`FrameRing::new`] with `position` bytes already through it.
    fn starting_at(frames: usize, bytes: usize, position: u64) -> Self {
        Self {
            headers: Ring::new(frames),
            bytes: (0..bytes.max(1)).map(|_| UnsafeCell::new(0)).collect(),
            written: CachePadded::new(AtomicU64::new(position)),
            read: CachePadded::new(AtomicU64::new(position)),
            pushing: CachePadded::new(AtomicBool::new(false)),
            popping: CachePadded::new(AtomicBool::new(false)),
        }
    }

    /// The most bytes queued at once, and so the longest message it can take.
    pub fn byte_capacity(&self) -> usize {
        self.bytes.len()
    }

    /// Producer side. Queues `data` under `header`, whole. Returns false, queuing nothing,
    /// when the bytes or the header don't fit or another thread is pushing at the same
    /// moment. An empty message is fine.
    pub fn push(&self, header: H, data: &[u8]) -> bool {
        // Acquire pairs with the Release below: the previous pusher's writes
        // happen-before this push.
        if self.pushing.swap(true, Ordering::Acquire) {
            return false;
        }
        let written = self.written.load(Ordering::Relaxed);
        // Acquire: the consumer has finished with every byte before `read`.
        // At most the storage's length, so it fits a `usize`.
        let queued = (written - self.read.load(Ordering::Acquire)) as usize;
        let fits =
            data.len() <= self.bytes.len() - queued && self.headers.indices().writable().is_some();
        if fits {
            // SAFETY: `[written, written + len)` is outside `[read, written)`, the only
            // range the consumer reads, and holding `pushing` makes this the only producer.
            unsafe { self.copy_in(written, data) };
            self.written
                .store(written + data.len() as u64, Ordering::Relaxed);
            let entry = Entry {
                header,
                len: data.len(),
            };
            // SAFETY: holding `pushing` makes this the only producer. The header ring had
            // room a moment ago and only this thread fills it, so the push succeeds; its
            // Release store publishes the bytes copied above with it.
            let pushed = unsafe { self.headers.push(entry) };
            debug_assert!(pushed.is_ok());
        }
        self.pushing.store(false, Ordering::Release);
        fits
    }

    /// Consumer side. Takes the oldest message and appends its bytes to `out` without
    /// growing it: a message longer than `out`'s spare capacity is dropped, and its
    /// [`Frame::copied`] is false. `None` when nothing is queued or another thread is
    /// popping at the same moment.
    pub fn pop_into(&self, out: &mut Vec<u8>) -> Option<Frame<H>> {
        // An empty queue answers from two loads, without the flag's read-modify-write.
        if self.headers.indices().len() == 0 {
            return None;
        }
        if self.popping.swap(true, Ordering::Acquire) {
            return None;
        }
        // SAFETY: holding `popping` makes this the only consumer.
        let frame = unsafe { self.headers.pop() }.map(|Entry { header, len }| {
            let read = self.read.load(Ordering::Relaxed);
            let copied = out.capacity() - out.len() >= len;
            if copied {
                // SAFETY: the header was published after the producer copied
                // `[read, read + len)` in, and the producer won't write there again until
                // `read` moves past it below. Holding `popping`: the only consumer.
                unsafe { self.copy_out(read, len, out) };
            }
            self.read.store(read + len as u64, Ordering::Release);
            Frame {
                header,
                len,
                copied,
            }
        });
        self.popping.store(false, Ordering::Release);
        frame
    }

    /// Consumer side. Drops every queued message. Messages pushed meanwhile may stay.
    pub fn clear(&self) {
        // No spare capacity, so nothing is copied.
        let mut nowhere = Vec::new();
        while let Some(frame) = self.pop_into(&mut nowhere) {
            debug_assert!(!frame.copied || frame.len == 0);
        }
    }

    /// Messages queued (a snapshot when the other side is running).
    pub fn len(&self) -> usize {
        self.headers.indices().len()
    }

    /// Whether nothing is queued (a snapshot when the other side is running).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The storage as the one or two runs a message at `position` of `len` bytes covers:
    /// (start index, length) each.
    fn runs(&self, position: u64, len: usize) -> [(usize, usize); 2] {
        let start = (position % self.bytes.len() as u64) as usize;
        let first = len.min(self.bytes.len() - start);
        [(start, first), (0, len - first)]
    }

    /// # Safety
    ///
    /// The caller is the only producer and `[position, position + data.len())` is not
    /// readable by the consumer.
    unsafe fn copy_in(&self, position: u64, data: &[u8]) {
        let mut taken = 0;
        for (start, len) in self.runs(position, data.len()) {
            // SAFETY: the run is in bounds (`runs`) and this side's alone (the caller's
            // contract).
            unsafe { write_run(&self.bytes[start..start + len], &data[taken..taken + len]) };
            taken += len;
        }
    }

    /// # Safety
    ///
    /// The caller is the only consumer, `[position, position + len)` was published by the
    /// producer, and `out` has `len` bytes of spare capacity.
    unsafe fn copy_out(&self, position: u64, len: usize, out: &mut Vec<u8>) {
        for (start, len) in self.runs(position, len) {
            // SAFETY: the run is in bounds (`runs`), published and not being written (the
            // caller's contract).
            unsafe { read_run(&self.bytes[start..start + len], out) };
        }
    }
}

/// Copies `data` over `cells` (the same length).
///
/// # Safety
///
/// No other thread reads or writes `cells` meanwhile.
#[cfg(not(loom))]
#[inline]
unsafe fn write_run(cells: &[UnsafeCell<u8>], data: &[u8]) {
    debug_assert_eq!(cells.len(), data.len());
    // SAFETY: `UnsafeCell<u8>` is `repr(transparent)` over `u8`, so the cells are
    // `data.len()` contiguous bytes that may be written through a shared reference; the
    // caller guarantees nobody else touches them, and `data` is a separate allocation.
    unsafe {
        std::ptr::copy_nonoverlapping(data.as_ptr(), cells.as_ptr() as *mut u8, data.len());
    }
}

/// Appends `cells` to `out`, which has the spare capacity.
///
/// # Safety
///
/// No other thread writes `cells` meanwhile.
#[cfg(not(loom))]
#[inline]
unsafe fn read_run(cells: &[UnsafeCell<u8>], out: &mut Vec<u8>) {
    // SAFETY: as in `write_run`, the cells are contiguous initialised bytes, and the
    // caller guarantees nobody writes them while this slice lives.
    let bytes = unsafe { std::slice::from_raw_parts(cells.as_ptr() as *const u8, cells.len()) };
    out.extend_from_slice(bytes);
}

/// Loom's cells track each access, so under loom the runs are copied a cell at a time.
///
/// # Safety
///
/// As the other `write_run`.
#[cfg(loom)]
unsafe fn write_run(cells: &[UnsafeCell<u8>], data: &[u8]) {
    for (cell, &byte) in cells.iter().zip(data) {
        // SAFETY: the caller guarantees nobody else touches the cell.
        cell.with_mut(|slot| unsafe { *slot = byte });
    }
}

/// # Safety
///
/// As the other `read_run`.
#[cfg(loom)]
unsafe fn read_run(cells: &[UnsafeCell<u8>], out: &mut Vec<u8>) {
    for cell in cells {
        // SAFETY: the caller guarantees nobody writes the cell.
        out.push(cell.with(|slot| unsafe { *slot }));
    }
}

impl<H> std::fmt::Debug for FrameRing<H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameRing")
            .field("frames", &self.headers.indices().len())
            .field("byte_capacity", &self.bytes.len())
            .finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Arc;

    #[test]
    fn messages_go_through_whole_in_order_with_their_headers() {
        let ring = FrameRing::<u8>::new(4, 8);
        assert!(ring.push(1, &[10, 11, 12]));
        assert!(ring.push(2, &[]));
        assert!(ring.push(3, &[20, 21, 22, 23, 24]));
        assert!(!ring.push(4, &[30]), "no bytes left: refused whole");
        let mut out = Vec::with_capacity(8);
        let frame = ring.pop_into(&mut out).unwrap();
        assert_eq!((frame.header, frame.len, frame.copied), (1, 3, true));
        assert_eq!(out, [10, 11, 12]);
        // Room again, and this message wraps the end of the storage.
        assert!(ring.push(4, &[30, 31, 32]));
        out.clear();
        assert_eq!(ring.pop_into(&mut out).unwrap().header, 2);
        assert!(out.is_empty());
        assert_eq!(ring.pop_into(&mut out).unwrap().header, 3);
        assert_eq!(ring.pop_into(&mut out).unwrap().header, 4);
        assert_eq!(out, [20, 21, 22, 23, 24, 30, 31, 32]);
        assert!(ring.pop_into(&mut out).is_none());
    }

    #[test]
    fn a_full_header_ring_refuses_the_message_and_keeps_its_bytes_free() {
        let ring = FrameRing::<()>::new(1, 4);
        assert!(ring.push((), &[1]));
        assert!(!ring.push((), &[2]));
        let mut out = Vec::with_capacity(4);
        ring.pop_into(&mut out);
        // The refused push left nothing behind: the whole storage is free again.
        assert!(ring.push((), &[3, 4, 5, 6]));
        out.clear();
        ring.pop_into(&mut out);
        assert_eq!(out, [3, 4, 5, 6]);
    }

    #[test]
    fn a_message_that_does_not_fit_the_output_is_dropped_and_the_next_is_whole() {
        let ring = FrameRing::<u8>::new(4, 16);
        ring.push(1, &[9; 6]);
        ring.push(2, &[7, 8]);
        let mut small = Vec::with_capacity(4);
        let frame = ring.pop_into(&mut small).unwrap();
        assert_eq!((frame.header, frame.len, frame.copied), (1, 6, false));
        assert!(small.is_empty());
        assert!(ring.pop_into(&mut small).unwrap().copied);
        assert_eq!(small, [7, 8]);
        ring.push(3, &[1]);
        ring.clear();
        assert!(ring.is_empty());
        assert!(ring.push(4, &[0; 16]), "clearing frees every byte");
    }

    #[test]
    fn messages_stay_whole_past_four_gibibytes_in_a_length_that_is_no_power_of_two() {
        // 2^32 is not a multiple of 12, so a position counted in 32 bits would jump to
        // another byte of the storage where it wraps (a `usize` on the web target).
        let ring = FrameRing::<u8>::starting_at(4, 12, u64::from(u32::MAX) - 5);
        let mut out = Vec::with_capacity(12);
        for round in 0..4_u8 {
            let message: Vec<u8> = (0..7).map(|byte| round * 16 + byte).collect();
            assert!(ring.push(round, &message));
            assert!(ring.push(round, &[round; 5]));
            assert!(!ring.push(round, &[0]), "all twelve bytes are queued");
            out.clear();
            assert_eq!(ring.pop_into(&mut out).unwrap().len, 7);
            assert_eq!(out, message);
            out.clear();
            assert_eq!(ring.pop_into(&mut out).unwrap().len, 5);
            assert_eq!(out, [round; 5]);
        }
    }

    #[test]
    fn random_pushes_and_pops_match_a_model() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let (frames, bytes) = (5, 23);
        let ring = FrameRing::<u32>::new(frames, bytes);
        let mut model: VecDeque<(u32, Vec<u8>)> = VecDeque::new();
        let mut out = Vec::with_capacity(bytes);
        for step in 0..if cfg!(miri) { 300 } else { 20_000 } {
            if next() % 3 == 0 {
                out.clear();
                let frame = ring.pop_into(&mut out);
                match model.pop_front() {
                    Some((header, data)) => {
                        let frame = frame.unwrap();
                        assert_eq!((frame.header, frame.len), (header, data.len()));
                        assert_eq!(out, data);
                    }
                    None => assert!(frame.is_none()),
                }
            } else {
                let data: Vec<u8> = (0..next() % 12).map(|_| next() as u8).collect();
                let queued: usize = model.iter().map(|(_, data)| data.len()).sum();
                let fits = model.len() < frames && queued + data.len() <= bytes;
                assert_eq!(ring.push(step, &data), fits);
                if fits {
                    model.push_back((step, data));
                }
            }
            assert_eq!(ring.len(), model.len());
        }
    }

    #[test]
    fn two_threads_stream_messages_intact() {
        let count = if cfg!(miri) { 200 } else { 50_000 };
        let ring = Arc::new(FrameRing::<u32>::new(8, 64));
        let producer = {
            let ring = ring.clone();
            std::thread::spawn(move || {
                for n in 0..count {
                    let data = [n as u8; 16];
                    while !ring.push(n, &data[..(n % 17) as usize]) {
                        std::thread::yield_now();
                    }
                }
            })
        };
        let mut out = Vec::with_capacity(64);
        let mut expected = 0;
        while expected < count {
            out.clear();
            let Some(frame) = ring.pop_into(&mut out) else {
                std::thread::yield_now();
                continue;
            };
            assert_eq!(frame.header, expected);
            assert_eq!(out.len(), (expected % 17) as usize);
            assert!(out.iter().all(|&byte| byte == expected as u8));
            expected += 1;
        }
        producer.join().unwrap();
    }

    #[test]
    fn a_second_producer_is_refused_whole_instead_of_interleaving() {
        let ring = Arc::new(FrameRing::<u8>::new(64, 4096));
        let threads: Vec<_> = (0..2u8)
            .map(|id| {
                let ring = ring.clone();
                std::thread::spawn(move || {
                    let data = [id; 32];
                    (0..if cfg!(miri) { 20 } else { 2_000 })
                        .filter(|_| ring.push(id, &data))
                        .count()
                })
            })
            .collect();
        let mut out = Vec::with_capacity(32);
        let mut taken = 0;
        let mut drain = |taken: &mut usize| {
            loop {
                out.clear();
                let Some(frame) = ring.pop_into(&mut out) else {
                    break;
                };
                assert_eq!(out, [frame.header; 32], "a message's bytes are its own");
                *taken += 1;
            }
        };
        while threads.iter().any(|thread| !thread.is_finished()) {
            drain(&mut taken);
        }
        let accepted: usize = threads.into_iter().map(|t| t.join().unwrap()).sum();
        drain(&mut taken);
        assert_eq!(taken, accepted);
    }
}
