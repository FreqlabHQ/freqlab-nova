//! MIDI through AAX's MIDI nodes: channel messages one packet each, and SysEx as runs of
//! packets of up to four bytes, the first starting with `F0` and the last holding `F7`.

use nova_format_runtime::MAX_SYSEX_BYTES;
use nova_plugin_api::{InputEvent, InputEventBlock, MidiSysexEvent};

use crate::sys::AAX_CMidiPacket;

/// The most SysEx messages one block passes on; later ones are dropped.
const MAX_SYSEX_MESSAGES: usize = 256;

/// SysEx taking shape from a node's packets. A message may span blocks; those it
/// completes are kept for the block's events. Both buffers are sized once, so nothing
/// allocates on the audio thread.
pub(crate) struct SysexIn {
    /// The message being assembled, from its `F0`.
    partial: Vec<u8>,
    /// Too long to keep: the rest of it is skipped.
    overflowed: bool,
    /// Whether a message is being assembled (`partial` may be empty while overflowed).
    active: bool,
    /// This block's completed messages, back to back, and where each is.
    complete: Vec<u8>,
    messages: Vec<(u32, usize, usize)>,
    /// Messages dropped in this block: too long, cut off, or no room left.
    dropped: u32,
}

impl SysexIn {
    pub(crate) fn new() -> Self {
        Self {
            partial: Vec::with_capacity(MAX_SYSEX_BYTES),
            overflowed: false,
            active: false,
            complete: Vec::with_capacity(MAX_SYSEX_BYTES),
            messages: Vec::with_capacity(MAX_SYSEX_MESSAGES),
            dropped: 0,
        }
    }

    /// Forgets the last block's messages. `[realtime-safe]`
    fn begin_block(&mut self) {
        self.complete.clear();
        self.messages.clear();
        self.dropped = 0;
    }

    /// Takes a packet's bytes if they are SysEx: true when they were. `[realtime-safe]`
    fn feed(&mut self, time: u32, bytes: &[u8]) -> bool {
        let Some(&first) = bytes.first() else {
            return false;
        };
        if first == 0xF0 {
            if self.active {
                // A message that never ended.
                self.dropped += 1;
            }
            self.partial.clear();
            self.overflowed = false;
            self.active = true;
        } else if !self.active || (first >= 0x80 && first != 0xF7) {
            // A status byte ends any message without its `F7`.
            if self.active && first < 0xF8 {
                self.active = false;
                self.dropped += 1;
            }
            return false;
        }
        for &byte in bytes {
            if self.partial.len() < self.partial.capacity() {
                self.partial.push(byte);
            } else {
                self.overflowed = true;
            }
            if byte == 0xF7 {
                self.finish(time);
                break;
            }
        }
        true
    }

    fn finish(&mut self, time: u32) {
        self.active = false;
        let start = self.complete.len();
        let fits = start + self.partial.len() <= self.complete.capacity()
            && self.messages.len() < self.messages.capacity();
        if self.overflowed || !fits {
            self.dropped += 1;
            return;
        }
        self.complete.extend_from_slice(&self.partial);
        self.messages.push((time, start, self.partial.len()));
    }

    fn messages(&self) -> impl Iterator<Item = (u32, &[u8])> {
        self.messages
            .iter()
            .map(|&(time, start, len)| (time, &self.complete[start..start + len]))
    }
}

/// A block's MIDI input: each channel message, and each SysEx message the packets
/// complete, at its time (clamped into the block). Returns how many SysEx messages were
/// dropped. `[realtime-safe]`
pub(crate) fn read_input<'a>(
    packets: &[AAX_CMidiPacket],
    frames: u32,
    sysex: &'a mut SysexIn,
    block: &mut InputEventBlock<'a>,
) -> u32 {
    sysex.begin_block();
    let last = frames.saturating_sub(1);
    for packet in packets {
        let length = (packet.mLength as usize).min(packet.mData.len());
        let bytes = &packet.mData[..length];
        let time = packet.mTimestamp.min(last);
        if sysex.feed(time, bytes) {
            continue;
        }
        if (1..=3).contains(&length) && (0x80..0xF0).contains(&bytes[0]) {
            let data = [packet.mData[0], packet.mData[1], packet.mData[2]];
            block.push(InputEvent::from_midi1(time, 0, data));
        }
    }
    let dropped = sysex.dropped;
    let sysex: &'a SysexIn = sysex;
    for (time, data) in sysex.messages() {
        block.push(InputEvent::MidiSysex(MidiSysexEvent {
            time,
            port_index: 0,
            data,
        }));
    }
    dropped
}

/// A SysEx message as the packets AAX carries it in: up to four bytes each, with how many.
pub(crate) fn sysex_packets(data: &[u8]) -> impl Iterator<Item = ([u8; 4], u32)> + '_ {
    data.chunks(4).map(|chunk| {
        let mut bytes = [0; 4];
        bytes[..chunk.len()].copy_from_slice(chunk);
        (bytes, chunk.len() as u32)
    })
}

/// Bytes in a MIDI 1.0 channel message; 0 for anything else.
pub(crate) fn channel_message_length(status: u8) -> u32 {
    match status & 0xF0 {
        0x80 | 0x90 | 0xA0 | 0xB0 | 0xE0 => 3,
        0xC0 | 0xD0 => 2,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use nova_plugin_api::InputEventQueue;

    use super::*;

    fn packet(time: u32, bytes: &[u8]) -> AAX_CMidiPacket {
        let mut data = [0; 4];
        data[..bytes.len()].copy_from_slice(bytes);
        AAX_CMidiPacket {
            mTimestamp: time,
            mLength: bytes.len() as u32,
            mData: data,
            mIsImmediate: 0,
        }
    }

    /// The block's events as (time, bytes): SysEx whole, controller messages' three bytes.
    fn read(packets: &[AAX_CMidiPacket], sysex: &mut SysexIn) -> Vec<(u32, Vec<u8>)> {
        let mut queue = InputEventQueue::with_capacity(64);
        let mut block = queue.begin();
        read_input(packets, 64, sysex, &mut block);
        let events = block.events();
        events
            .iter()
            .map(|event| match event {
                InputEvent::MidiSysex(event) => (event.time, event.data.to_vec()),
                InputEvent::Midi(event) => (event.time, event.data.to_vec()),
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }

    #[test]
    fn sysex_is_assembled_from_its_packets() {
        let mut sysex = SysexIn::new();
        let packets = [
            packet(3, &[0xB0, 1, 64]),
            packet(5, &[0xF0, 0x7E, 0x7F, 0x06]),
            packet(5, &[0x01, 0xF7]),
        ];
        assert_eq!(
            read(&packets, &mut sysex),
            [
                (3, vec![0xB0, 1, 64]),
                (5, vec![0xF0, 0x7E, 0x7F, 0x06, 0x01, 0xF7])
            ]
        );
    }

    #[test]
    fn a_message_may_span_blocks() {
        let mut sysex = SysexIn::new();
        assert!(read(&[packet(60, &[0xF0, 0x01, 0x02, 0x03])], &mut sysex).is_empty());
        assert_eq!(
            read(&[packet(0, &[0x04, 0xF7])], &mut sysex),
            [(0, vec![0xF0, 0x01, 0x02, 0x03, 0x04, 0xF7])]
        );
    }

    #[test]
    fn a_message_cut_off_by_a_status_byte_is_dropped() {
        let mut sysex = SysexIn::new();
        let packets = [
            packet(0, &[0xF0, 0x01, 0x02, 0x03]),
            packet(1, &[0xB0, 1, 0]),
            packet(2, &[0x04, 0xF7]),
        ];
        assert_eq!(read(&packets, &mut sysex), [(1, vec![0xB0, 1, 0])]);
        assert_eq!(sysex.dropped, 1);
    }

    #[test]
    fn a_message_longer_than_the_limit_is_dropped_whole() {
        let mut sysex = SysexIn::new();
        let mut packets = vec![packet(0, &[0xF0, 0, 0, 0])];
        packets.extend((0..MAX_SYSEX_BYTES / 4).map(|_| packet(0, &[1, 2, 3, 4])));
        packets.push(packet(0, &[0xF7]));
        packets.push(packet(1, &[0xF0, 0x05, 0xF7]));
        assert_eq!(read(&packets, &mut sysex), [(1, vec![0xF0, 0x05, 0xF7])]);
        assert_eq!(sysex.dropped, 1);
    }

    #[test]
    fn timestamps_past_the_block_are_clamped() {
        let mut sysex = SysexIn::new();
        assert_eq!(
            read(&[packet(500, &[0xB0, 7, 100])], &mut sysex),
            [(63, vec![0xB0, 7, 100])]
        );
    }

    #[test]
    fn sysex_goes_out_four_bytes_a_packet() {
        let message = [0xF0, 1, 2, 3, 4, 5, 0xF7];
        let packets: Vec<_> = sysex_packets(&message).collect();
        assert_eq!(packets, [([0xF0, 1, 2, 3], 4), ([4, 5, 0xF7, 0], 3)]);
    }
}
