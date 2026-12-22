//! A single-producer single-consumer queue of preallocated slots that are written and read
//! in place, for packets that don't fit a `Copy` value (an OSC message in a byte buffer).
//!
//! Every slot is initialised up front and stays initialised; the queue only hands slots
//! back and forth. The writer fills the next free slot through a closure and the slot is
//! published only if the closure succeeds, so a failed encode publishes nothing.

use crate::primitives::{Arc, UnsafeCell};
use crate::ring::Indices;

struct Slots<T> {
    indices: Indices,
    slots: Box<[UnsafeCell<T>]>,
}

// SAFETY: the writer touches only the slot at `tail` before publishing it, the reader only
// the slot at `head` after seeing it published (Release/Acquire on the counters, see
// `ring.rs`); `SlotWriter` and `SlotReader` aren't `Clone` and take `&mut self`, so there
// is one of each. Slot contents move between their threads, hence `T: Send`.
unsafe impl<T: Send> Send for Slots<T> {}
// SAFETY: as above.
unsafe impl<T: Send> Sync for Slots<T> {}

/// Why [`SlotWriter::write`] published nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotError<E> {
    /// Every slot holds an unread packet.
    Full,
    /// The fill closure failed; the slot stays free.
    Fill(E),
}

/// The writing half.
pub struct SlotWriter<T> {
    shared: Arc<Slots<T>>,
}

/// The reading half.
pub struct SlotReader<T> {
    shared: Arc<Slots<T>>,
}

/// `capacity` slots (at least 1), each made by `make`. Allocates here only.
///
/// # Panics
///
/// When `capacity` rounded up to a power of two overflows `usize`.
pub fn slot_ring<T: Send>(
    capacity: usize,
    mut make: impl FnMut() -> T,
) -> (SlotWriter<T>, SlotReader<T>) {
    let (indices, count) = Indices::new(capacity);
    // Every slot of the power-of-two array can be the next one written.
    let slots = (0..count).map(|_| UnsafeCell::new(make())).collect();
    let shared = Arc::new(Slots { indices, slots });
    (
        SlotWriter {
            shared: shared.clone(),
        },
        SlotReader { shared },
    )
}

impl<T: Send> SlotWriter<T> {
    /// `[audio-thread]` safe if `fill` is. Fills the next free slot with `fill` (which
    /// sees what the slot held before, so buffers are reused) and publishes it when `fill`
    /// returns `Ok`.
    ///
    /// # Errors
    ///
    /// [`SlotError::Full`] when every slot holds an unread packet (`fill` isn't called),
    /// and [`SlotError::Fill`] with `fill`'s own error; nothing is published either way.
    pub fn write<R, E>(
        &mut self,
        fill: impl FnOnce(&mut T) -> Result<R, E>,
    ) -> Result<R, SlotError<E>> {
        let shared = &*self.shared;
        let tail = shared.indices.writable().ok_or(SlotError::Full)?;
        // SAFETY: the slot at `tail` isn't visible to the reader until it is published,
        // and `&mut self` makes this the only writer.
        let result = shared.slots[shared.indices.slot(tail)]
            .with_mut(|slot| fill(unsafe { &mut *slot }))
            .map_err(SlotError::Fill)?;
        shared.indices.publish_write(tail);
        Ok(result)
    }

    /// The most packets queued at once.
    pub fn capacity(&self) -> usize {
        self.shared.indices.capacity()
    }
}

impl<T: Send> SlotReader<T> {
    /// `[audio-thread]` safe if `read` is. Hands the oldest packet to `read`, then frees its
    /// slot. `None` when nothing is queued.
    pub fn read<R>(&mut self, read: impl FnOnce(&T) -> R) -> Option<R> {
        let shared = &*self.shared;
        let head = shared.indices.readable()?;
        // SAFETY: the slot at `head` was published by the writer and won't be written
        // again until `head` moves past it; `&mut self` makes this the only reader.
        let result = shared.slots[shared.indices.slot(head)].with(|slot| read(unsafe { &*slot }));
        shared.indices.publish_read(head);
        Some(result)
    }

    /// Packets queued (the writer can only add more meanwhile).
    pub fn len(&self) -> usize {
        self.shared.indices.len()
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T> std::fmt::Debug for SlotWriter<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SlotWriter(..)")
    }
}

impl<T> std::fmt::Debug for SlotReader<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SlotReader(..)")
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn packets_come_out_in_order_a_full_ring_refuses_and_a_failed_fill_publishes_nothing() {
        let (mut writer, mut reader) = slot_ring(2, || vec![0_u8; 4]);
        assert_eq!(writer.capacity(), 2);
        let mut write = |value: u8| {
            writer.write::<(), ()>(|slot| {
                slot.fill(value);
                Ok(())
            })
        };
        assert_eq!(write(1), Ok(()));
        assert_eq!(write(2), Ok(()));
        assert_eq!(write(3), Err(SlotError::Full));
        assert_eq!(reader.len(), 2);
        assert_eq!(reader.read(|slot| slot[0]), Some(1));
        assert_eq!(
            writer.write(|slot: &mut Vec<u8>| {
                slot.fill(9);
                Err::<(), _>("encode failed")
            }),
            Err(SlotError::Fill("encode failed"))
        );
        assert_eq!(reader.read(|slot| slot[0]), Some(2));
        assert_eq!(reader.read(|_| unreachable!()), None::<()>);
        assert!(reader.is_empty());
    }

    #[test]
    fn a_writer_and_reader_thread_see_every_packet_in_order() {
        let (mut writer, mut reader) = slot_ring(4, || [0_u32; 2]);
        let count = if cfg!(miri) { 100 } else { 10_000 };
        let thread = std::thread::spawn(move || {
            let mut next = 0;
            while next < count {
                if writer
                    .write::<(), ()>(|slot| {
                        *slot = [next, next * 2];
                        Ok(())
                    })
                    .is_ok()
                {
                    next += 1;
                } else {
                    std::thread::yield_now();
                }
            }
        });
        let mut expected = 0;
        while expected < count {
            match reader.read(|slot| *slot) {
                Some(slot) => {
                    assert_eq!(slot, [expected, expected * 2]);
                    expected += 1;
                }
                None => std::thread::yield_now(),
            }
        }
        thread.join().unwrap();
    }
}
