//! A bounded SPSC queue of encoded packets in fixed-size slots allocated up front.
//! Writing and reading never allocate, lock or block; a full queue refuses the write.

use nova_sync::{SlotError, SlotReader, SlotWriter, slot_ring};

use crate::types::OscTimeTag;

struct Slot {
    time: OscTimeTag,
    len: usize,
    bytes: Box<[u8]>,
}

pub(crate) fn packet_queue(capacity: usize, slot_size: usize) -> (Producer, Consumer) {
    let slot_size = slot_size.max(4);
    let (writer, reader) = slot_ring(capacity, || Slot {
        time: OscTimeTag::IMMEDIATELY,
        len: 0,
        bytes: vec![0; slot_size].into_boxed_slice(),
    });
    (Producer { writer, slot_size }, Consumer { reader })
}

/// Why a write didn't go into the queue.
pub(crate) enum WriteError<E> {
    Full,
    Fill(E),
}

pub(crate) struct Producer {
    writer: SlotWriter<Slot>,
    slot_size: usize,
}

impl Producer {
    pub(crate) fn slot_size(&self) -> usize {
        self.slot_size
    }

    /// `fill` writes a packet into the slot's buffer and returns its time tag and
    /// length; the slot is published only when it succeeds.
    pub(crate) fn write<E>(
        &mut self,
        fill: impl FnOnce(&mut [u8]) -> Result<(OscTimeTag, usize), E>,
    ) -> Result<(), WriteError<E>> {
        self.writer
            .write(|slot| {
                let (time, len) = fill(&mut slot.bytes)?;
                slot.time = time;
                slot.len = len.min(slot.bytes.len());
                Ok(())
            })
            .map_err(|error| match error {
                SlotError::Full => WriteError::Full,
                SlotError::Fill(error) => WriteError::Fill(error),
            })
    }
}

pub(crate) struct Consumer {
    reader: SlotReader<Slot>,
}

impl Consumer {
    /// Hands the oldest packet to `read`, then frees its slot. False when empty.
    pub(crate) fn read(&mut self, read: impl FnOnce(OscTimeTag, &[u8])) -> bool {
        self.reader
            .read(|slot| read(slot.time, &slot.bytes[..slot.len]))
            .is_some()
    }

    pub(crate) fn len(&self) -> usize {
        self.reader.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_come_out_in_order_and_a_full_queue_refuses() {
        let (mut producer, mut consumer) = packet_queue(2, 8);
        assert_eq!(producer.slot_size(), 8);
        let write = |p: &mut Producer, v: u8| {
            p.write::<()>(|buf| {
                buf[..3].fill(v);
                Ok((OscTimeTag(u64::from(v)), 3))
            })
        };
        assert!(write(&mut producer, 1).is_ok());
        assert!(write(&mut producer, 2).is_ok());
        assert!(matches!(write(&mut producer, 3), Err(WriteError::Full)));
        assert_eq!(consumer.len(), 2);
        // A failed fill publishes nothing.
        let mut seen = Vec::new();
        assert!(consumer.read(|t, b| seen.push((t.0, b.to_vec()))));
        assert!(matches!(
            producer.write(|_| Err::<(OscTimeTag, usize), _>("no")),
            Err(WriteError::Fill("no"))
        ));
        assert!(consumer.read(|t, b| seen.push((t.0, b.to_vec()))));
        assert!(!consumer.read(|_, _| unreachable!()));
        assert_eq!(seen, vec![(1, vec![1; 3]), (2, vec![2; 3])]);
    }

    #[test]
    fn a_producer_and_consumer_thread_see_every_packet_in_order() {
        let (mut producer, mut consumer) = packet_queue(16, 8);
        let writer = std::thread::spawn(move || {
            let mut n = 0u32;
            while n < 10_000 {
                let ok = producer.write::<()>(|buf| {
                    buf[..4].copy_from_slice(&n.to_le_bytes());
                    Ok((OscTimeTag::IMMEDIATELY, 4))
                });
                if ok.is_ok() {
                    n += 1;
                } else {
                    std::thread::yield_now();
                }
            }
        });
        let mut expected = 0u32;
        while expected < 10_000 {
            if !consumer.read(|_, b| {
                assert_eq!(u32::from_le_bytes([b[0], b[1], b[2], b[3]]), expected);
            }) {
                std::thread::yield_now();
                continue;
            }
            expected += 1;
        }
        writer.join().unwrap();
    }
}
