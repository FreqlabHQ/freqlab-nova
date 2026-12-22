//! SysEx8 (UMP message type 5, statuses 0–3): 8-bit system exclusive data in 128-bit
//! packets of up to 13 bytes, on one of 256 streams per group, split from a message and
//! joined back.
//!
//! The data is the message's body without F0 and F7: SysEx8 bytes may use all 8 bits.

use super::{Form, packet_bytes, packet_from_bytes, split};

/// Data bytes in one SysEx8 packet (after the stream ID).
pub const BYTES_PER_PACKET: usize = 13;

/// The highest status that is SysEx8 (above it, type 5 packets are mixed data sets).
const LAST_SYSEX8_STATUS: u8 = 3;

fn packet(group: u8, form: Form, stream: u8, data: &[u8]) -> [u32; 4] {
    let mut bytes = [0_u8; 16];
    // The byte count includes the stream ID.
    bytes[0] = 0x50 | (group & 15);
    bytes[1] = ((form.bits() as u8) << 4) | (data.len() as u8 + 1);
    bytes[2] = stream;
    bytes[3..3 + data.len()].copy_from_slice(data);
    packet_from_bytes(bytes)
}

/// `data` as SysEx8 packets on `group` and `stream`: one complete packet when it fits,
/// else a start, continues and an end. An empty message is one empty complete packet.
pub fn packets(group: u8, stream: u8, data: &[u8], mut emit: impl FnMut([u32; 4])) {
    for (form, piece) in split(data, BYTES_PER_PACKET) {
        emit(packet(group, form, stream, piece));
    }
}

/// How many packets [`packets`] makes for `len` bytes.
pub fn packet_count(len: usize) -> usize {
    len.div_ceil(BYTES_PER_PACKET).max(1)
}

/// One stream being joined.
#[derive(Debug, Clone)]
struct Stream {
    group: u8,
    id: u8,
    data: Vec<u8>,
    overflowed: bool,
    open: bool,
}

/// Joins SysEx8 packets back into messages, for up to a fixed number of streams at once
/// (each stream's packets in order; streams may interleave). A message longer than the
/// buffer is dropped; a start on a stream that was open drops what it had; a continue or
/// end without a start is ignored. Allocates in [`new`](Self::new) only.
#[derive(Debug, Clone)]
pub struct Sysex8Joiner {
    streams: Vec<Stream>,
    capacity: usize,
}

impl Sysex8Joiner {
    /// Up to `streams` streams at once (at least 1), messages up to `max_bytes` each.
    pub fn new(streams: usize, max_bytes: usize) -> Self {
        Self {
            streams: (0..streams.max(1))
                .map(|_| Stream {
                    group: 0,
                    id: 0,
                    data: Vec::with_capacity(max_bytes),
                    overflowed: false,
                    open: false,
                })
                .collect(),
            capacity: max_bytes,
        }
    }

    /// One packet; `emit(group, stream, data)` gets each complete message. Packets of other
    /// message types (and mixed data sets) are ignored.
    pub fn feed(&mut self, packet: [u32; 4], mut emit: impl FnMut(u8, u8, &[u8])) {
        if packet[0] >> 28 != 0x5 {
            return;
        }
        let bytes = packet_bytes(packet);
        let group = bytes[0] & 15;
        let status = bytes[1] >> 4;
        let count = usize::from(bytes[1] & 15).clamp(1, 14) - 1;
        let id = bytes[2];
        let data = &bytes[3..3 + count];
        if status > LAST_SYSEX8_STATUS {
            return;
        }
        let form = Form::from_bits(u32::from(status));
        if form == Form::Complete {
            if let Some(stream) = self.find(group, id) {
                stream.open = false;
            }
            emit(group, id, data);
            return;
        }
        let capacity = self.capacity;
        let stream = match form {
            Form::Start => {
                let slot = match self.find_index(group, id) {
                    Some(slot) => slot,
                    // A free slot, or (all busy) the first: its message is lost.
                    None => self.streams.iter().position(|s| !s.open).unwrap_or(0),
                };
                let stream = &mut self.streams[slot];
                stream.group = group;
                stream.id = id;
                stream.data.clear();
                stream.overflowed = false;
                stream.open = true;
                stream
            }
            _ => match self.find(group, id) {
                Some(stream) => stream,
                None => return,
            },
        };
        if stream.data.len() + data.len() > capacity {
            stream.overflowed = true;
        } else if !stream.overflowed {
            stream.data.extend_from_slice(data);
        }
        if form == Form::End {
            stream.open = false;
            if !stream.overflowed {
                emit(group, id, &stream.data);
            }
        }
    }

    fn find_index(&self, group: u8, id: u8) -> Option<usize> {
        self.streams
            .iter()
            .position(|stream| stream.open && stream.group == group && stream.id == id)
    }

    fn find(&mut self, group: u8, id: u8) -> Option<&mut Stream> {
        let index = self.find_index(group, id)?;
        Some(&mut self.streams[index])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_split_and_join_on_interleaved_streams() {
        let short = [0x7d, 0xff, 0x80];
        let mut out = Vec::new();
        packets(2, 9, &short, |packet| out.push(packet));
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0][0], 0x5204_097d,
            "complete, 3 bytes + stream ID, stream 9"
        );

        let long: Vec<u8> = (0..=255).collect();
        let mut a = Vec::new();
        packets(0, 1, &long, |packet| a.push(packet));
        assert_eq!(a.len(), packet_count(long.len()));
        assert_eq!(a.len(), 20);
        let mut b = Vec::new();
        packets(0, 2, &long[..30], |packet| b.push(packet));

        let mut joiner = Sysex8Joiner::new(2, 512);
        let mut joined: Vec<(u8, u8, Vec<u8>)> = Vec::new();
        // Interleave the two streams' packets.
        for index in 0..a.len().max(b.len()) {
            for packets in [&a, &b] {
                if let Some(&packet) = packets.get(index) {
                    joiner.feed(packet, |group, stream, data| {
                        joined.push((group, stream, data.to_vec()))
                    });
                }
            }
        }
        joiner.feed(out[0], |group, stream, data| {
            joined.push((group, stream, data.to_vec()))
        });
        assert_eq!(joined.len(), 3);
        assert!(joined.contains(&(0, 2, long[..30].to_vec())));
        assert!(joined.contains(&(0, 1, long)));
        assert!(joined.contains(&(2, 9, short.to_vec())));
    }

    #[test]
    fn overlong_and_orphaned_packets_are_dropped() {
        let mut joiner = Sysex8Joiner::new(1, 20);
        let mut count = 0;
        let mut packets_of = Vec::new();
        packets(0, 0, &[1; 40], |packet| packets_of.push(packet));
        for &packet in &packets_of {
            joiner.feed(packet, |_, _, _| count += 1);
        }
        assert_eq!(count, 0, "longer than the buffer");
        // An end with no start.
        joiner.feed(*packets_of.last().unwrap(), |_, _, _| count += 1);
        assert_eq!(count, 0);
        // Other message types.
        joiner.feed([0x4090_3c00, 0, 0, 0], |_, _, _| count += 1);
        assert_eq!(count, 0);
        // The joiner still works afterwards.
        let mut fits = Vec::new();
        packets(0, 0, &[2; 15], |packet| fits.push(packet));
        for &packet in &fits {
            joiner.feed(packet, |_, _, data| {
                assert_eq!(data, [2; 15]);
                count += 1;
            });
        }
        assert_eq!(count, 1);
    }
}
