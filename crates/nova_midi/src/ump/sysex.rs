//! UMP back to a MIDI 1.0 byte stream, with SysEx7 packets rejoined into whole messages.

use super::midi1_bytes;
use super::translate::midi2_to_midi1_messages;
use crate::message::{is_channel_message, is_system_message, length};

/// Turns UMP into MIDI 1.0 messages: system and MIDI 1.0 channel-voice packets as their
/// bytes, MIDI 2.0 channel-voice packets through the default translation
/// ([`midi2_to_midi1_messages`]), and SysEx7 packets (type 3) collected into one complete
/// message (`F0 … F7`). Real-time and utility packets may come between a SysEx's packets
/// (real-time ones go out at once); any other packet of its group ends an unfinished
/// SysEx, which is dropped, as is one longer than the buffer. A system or MIDI 1.0
/// channel-voice packet whose status isn't one of that kind (a data byte, F0, F7, an
/// undefined status) emits nothing.
///
/// Every group goes to the one stream. One SysEx is collected at a time: packets of other
/// groups pass through without touching it, except a SysEx starting in another group,
/// which replaces it. Allocates in [`new`](Self::new) only.
#[derive(Debug, Clone)]
pub struct UmpToBytestream {
    sysex: Vec<u8>,
    capacity: usize,
    /// The group whose SysEx is being collected, while one is.
    open_group: Option<u8>,
    overflowed: bool,
}

impl UmpToBytestream {
    /// SysEx messages up to `max_sysex` bytes (F0 and F7 included).
    pub fn new(max_sysex: usize) -> Self {
        Self {
            sysex: Vec::with_capacity(max_sysex.max(2)),
            capacity: max_sysex.max(2),
            open_group: None,
            overflowed: false,
        }
    }

    /// Drops the unfinished SysEx if a packet of `group` that isn't part of it arrived.
    fn end_sysex_of(&mut self, group: u8) {
        if self.open_group == Some(group) {
            self.open_group = None;
        }
    }

    /// One packet (its words, as [`super::packets`] yields them); `emit` gets each
    /// complete message.
    pub fn feed(&mut self, packet: &[u32], mut emit: impl FnMut(&[u8])) {
        let Some(&word0) = packet.first() else {
            return;
        };
        let group = ((word0 >> 24) & 15) as u8;
        match word0 >> 28 {
            0x0 => {}
            0x1 => {
                let bytes = midi1_bytes(word0);
                let status = bytes[0];
                if status < 0xf8 {
                    self.end_sysex_of(group);
                }
                if is_system_message(status) {
                    emit(&bytes[..length(status)]);
                }
            }
            0x2 => {
                self.end_sysex_of(group);
                let bytes = midi1_bytes(word0);
                if is_channel_message(bytes[0]) {
                    emit(&bytes[..length(bytes[0])]);
                }
            }
            0x3 => {
                let Some(&word1) = packet.get(1) else {
                    return;
                };
                let count = (((word0 >> 16) & 15) as usize).min(6);
                let bytes = [
                    (word0 >> 8) as u8,
                    word0 as u8,
                    (word1 >> 24) as u8,
                    (word1 >> 16) as u8,
                    (word1 >> 8) as u8,
                    word1 as u8,
                ];
                let status = (word0 >> 20) & 15;
                if status <= 1 {
                    // Complete in one packet, or a start: a new message.
                    self.sysex.clear();
                    self.sysex.push(0xf0);
                    self.open_group = Some(group);
                    self.overflowed = false;
                } else if self.open_group != Some(group) {
                    return; // a continuation of nothing
                }
                if self.sysex.len() + count + 1 > self.capacity {
                    self.overflowed = true;
                } else {
                    self.sysex
                        .extend(bytes[..count].iter().map(|byte| byte & 0x7f));
                }
                if status == 0 || status == 3 {
                    self.open_group = None;
                    if !self.overflowed {
                        self.sysex.push(0xf7);
                        emit(&self.sysex);
                    }
                }
            }
            0x4 => {
                self.end_sysex_of(group);
                let Some(&word1) = packet.get(1) else {
                    return;
                };
                midi2_to_midi1_messages([word0, word1], |bytes| {
                    emit(&bytes[..length(bytes[0])]);
                });
            }
            // Stream messages (type 15) have no group, so they end nothing. Every other
            // type, the reserved ones included, carries one.
            0xf => {}
            _ => self.end_sysex_of(group),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{BytestreamToUmp, packets};
    use super::*;

    fn bytes_of(words: &[u32]) -> Vec<Vec<u8>> {
        let mut translator = UmpToBytestream::new(64);
        let mut out = Vec::new();
        for packet in packets(words) {
            translator.feed(packet, |bytes| out.push(bytes.to_vec()));
        }
        out
    }

    #[test]
    fn sysex_packets_rejoin_around_realtime_and_utility_packets() {
        // Start, clock, JR timestamp, continue, end.
        let words = [
            0x3016_0102,
            0x0304_0506, // start, 6 bytes
            0x10f8_0000, // clock
            0x0020_1234, // JR timestamp
            0x3026_0708,
            0x090a_0b0c, // continue, 6 bytes
            0x3032_0d0e,
            0x0000_0000, // end, 2 bytes
        ];
        assert_eq!(
            bytes_of(&words),
            [
                vec![0xf8],
                vec![0xf0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 0xf7],
            ]
        );
        // Any other packet ends the message unfinished.
        let words = [0x3016_0102, 0x0304_0506, 0x2090_3c64, 0x3032_0d0e, 0];
        assert_eq!(bytes_of(&words), [vec![0x90, 0x3c, 0x64]]);
    }

    #[test]
    fn a_sysex_is_joined_from_its_own_group_only() {
        // Group 0 starts; group 1 plays a note and sends a stray continuation; group 0
        // ends. The note goes out, and neither it nor the stray bytes touch the message.
        let words = [
            0x3012_0102,
            0x0000_0000, // group 0: start, 2 bytes
            0x2190_3c64, // group 1: note on
            0x3122_7071,
            0x0000_0000, // group 1: continue, 2 bytes
            0x3031_0300,
            0x0000_0000, // group 0: end, 1 byte
        ];
        assert_eq!(
            bytes_of(&words),
            [vec![0x90, 0x3c, 0x64], vec![0xf0, 1, 2, 3, 0xf7]]
        );
        // A SysEx starting in another group replaces the unfinished one, whose end then
        // belongs to nothing.
        let words = [
            0x3012_0102,
            0x0000_0000, // group 0: start
            0x3112_0a0b,
            0x0000_0000, // group 1: start
            0x3031_0300,
            0x0000_0000, // group 0: end
            0x3131_0c00,
            0x0000_0000, // group 1: end
        ];
        assert_eq!(bytes_of(&words), [vec![0xf0, 0x0a, 0x0b, 0x0c, 0xf7]]);
    }

    #[test]
    fn packets_with_a_status_midi_1_cannot_carry_emit_nothing() {
        // System packets (type 1) holding a data byte, the SysEx framing bytes or an
        // undefined status; MIDI 1.0 channel-voice packets (type 2) holding a data byte or
        // a system status.
        for word in [
            0x1000_0000_u32,
            0x107f_0000,
            0x10f0_0000,
            0x10f7_0000,
            0x10f4_0000,
            0x10f5_0000,
            0x10f9_0000,
            0x10fd_0000,
            0x2010_3c64,
            0x20f8_0000,
            0x20f2_0102,
        ] {
            assert_eq!(bytes_of(&[word]), Vec::<Vec<u8>>::new(), "{word:#010x}");
        }
        // Their neighbours still go through.
        assert_eq!(
            bytes_of(&[0x10f6_0000, 0x10fe_0000, 0x20ef_0102]),
            [vec![0xf6], vec![0xfe], vec![0xef, 1, 2]]
        );
    }

    #[test]
    fn a_stray_sysex_end_or_undefined_status_makes_no_packet() {
        for byte in [0xf7_u8, 0xf4, 0xf5, 0xf9, 0xfd] {
            let mut reader = BytestreamToUmp::new(0);
            let mut words = Vec::new();
            // After a note on: the stray byte emits nothing, and a system common byte ends
            // running status, so the data after it is dropped too.
            for input in [0x90, 60, 100, byte, 62, 101] {
                reader.feed(input, |packet| words.extend_from_slice(packet));
            }
            let expected: &[u32] = if byte >= 0xf8 {
                // Real-time bytes leave running status alone.
                &[0x2090_3c64, 0x2090_3e65]
            } else {
                &[0x2090_3c64]
            };
            assert_eq!(words, expected, "{byte:#04x}");
        }
    }

    #[test]
    fn a_byte_stream_round_trips_through_ump() {
        let stream: Vec<u8> = [
            &[0x90, 60, 100, 0xc3, 7, 0xf8, 0xf2, 1, 2, 0xf3, 5, 0xf6][..],
            &[
                0xf0, 0x7e, 0x7f, 0x0d, 0x70, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0xf7,
            ][..],
            &[0xe0, 0, 64, 0xd2, 33][..],
        ]
        .concat();
        let mut reader = BytestreamToUmp::new(0);
        let mut words = Vec::new();
        for &byte in &stream {
            reader.feed(byte, |packet| words.extend_from_slice(packet));
        }
        let rejoined: Vec<u8> = bytes_of(&words).concat();
        assert_eq!(rejoined, stream);
        // MIDI 2.0 packets come back through the default translation.
        let out = bytes_of(&[0x4020_0000, 0x1800_0000]);
        assert_eq!(out.len(), 4, "an RPN is four controllers");
        // Too long for the buffer: dropped whole.
        let mut small = UmpToBytestream::new(4);
        let mut seen = 0;
        small.feed(&[0x3016_0102, 0x0304_0506], |_| seen += 1);
        small.feed(&[0x3031_0700, 0], |_| seen += 1);
        assert_eq!(seen, 0);
    }
}
