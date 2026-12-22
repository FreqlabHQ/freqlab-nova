//! Universal MIDI Packets (MIDI 2.0, UMP 1.1).
//!
//! The packet model (message types and sizes, an iterator over a word stream, utility
//! messages with jitter-reduction timestamps), MIDI 1.0 messages to and from UMP, MIDI 1.0
//! values to and from MIDI 2.0 resolution, and a byte-stream reader (running status,
//! real-time bytes, SysEx) that produces packets. The submodules:
//!
//! - [`translate`]: a stateful MIDI 1.0 → 2.0 translator that folds (N)RPNs and bank
//!   select as the specification's default translation does.
//! - [`sysex`]: SysEx7 reassembly and UMP back to a MIDI 1.0 byte stream.
//! - [`stream`]: UMP stream messages for endpoint and function block discovery and
//!   protocol negotiation.
//! - [`midi2`]: MIDI 2.0 channel voice messages at full resolution.
//! - [`sysex8`]: SysEx8 messages.
//! - [`flex`]: flex data (tempo, time signature, metronome, text).
//!
//! The value scaling is the MIDI 2.0 specification's min-centre-max scaling, so a centred
//! bend or controller stays centred both ways.

pub mod flex;
pub mod midi2;
pub mod stream;
pub mod sysex;
pub mod sysex8;
pub mod translate;

use crate::message::{is_channel_message, is_system_message, length};

/// A UMP message type (the top four bits of a packet's first word).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageType {
    /// 0x0: NOOP, JR clock and timestamps, delta clockstamps (groupless).
    Utility,
    /// 0x1: system common and real-time.
    System,
    /// 0x2: MIDI 1.0 channel voice.
    Midi1ChannelVoice,
    /// 0x3: SysEx7 (64-bit data).
    Data64,
    /// 0x4: MIDI 2.0 channel voice.
    Midi2ChannelVoice,
    /// 0x5: SysEx8 and mixed data sets (128-bit data).
    Data128,
    /// 0xD: flex data (tempo, time signature, text…).
    FlexData,
    /// 0xF: UMP stream (endpoint and function block discovery, groupless).
    Stream,
    /// Types the specification reserves, by number.
    Reserved(u8),
}

impl MessageType {
    /// The type of the packet that starts with `word0`.
    pub fn of(word0: u32) -> Self {
        match word0 >> 28 {
            0x0 => Self::Utility,
            0x1 => Self::System,
            0x2 => Self::Midi1ChannelVoice,
            0x3 => Self::Data64,
            0x4 => Self::Midi2ChannelVoice,
            0x5 => Self::Data128,
            0xd => Self::FlexData,
            0xf => Self::Stream,
            other => Self::Reserved(other as u8),
        }
    }

    /// 32-bit words in a packet of this type (UMP 1.1 table 2, reserved types included).
    pub fn words(self) -> usize {
        match self {
            Self::Utility | Self::System | Self::Midi1ChannelVoice => 1,
            Self::Data64 | Self::Midi2ChannelVoice => 2,
            Self::Data128 | Self::FlexData | Self::Stream => 4,
            Self::Reserved(kind) => match kind {
                0x6 | 0x7 => 1,
                0x8..=0xa => 2,
                0xb | 0xc => 3,
                _ => 4,
            },
        }
    }

    /// Whether packets of this type carry a group (utility and stream messages don't).
    pub fn has_group(self) -> bool {
        !matches!(self, Self::Utility | Self::Stream)
    }
}

/// The group of a packet, for the types that have one.
pub fn group_of(word0: u32) -> Option<u8> {
    MessageType::of(word0)
        .has_group()
        .then_some(((word0 >> 24) & 15) as u8)
}

/// The packets in a stream of UMP words, each as the words it spans (sized by its message
/// type). A packet cut short at the end is left out.
pub fn packets(words: &[u32]) -> impl Iterator<Item = &[u32]> {
    let mut rest = words;
    std::iter::from_fn(move || {
        let size = MessageType::of(*rest.first()?).words();
        if rest.len() < size {
            rest = &[];
            return None;
        }
        let (packet, tail) = rest.split_at(size);
        rest = tail;
        Some(packet)
    })
}

/// Where a packet falls in a message sent as several: SysEx7 and SysEx8 statuses, and the
/// form of stream and flex-data text packets, all use these four codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// The whole message in one packet.
    Complete,
    /// The first packet of several.
    Start,
    /// A packet between the first and the last.
    Continue,
    /// The last packet.
    End,
}

impl Form {
    pub(crate) const fn bits(self) -> u32 {
        match self {
            Form::Complete => 0,
            Form::Start => 1,
            Form::Continue => 2,
            Form::End => 3,
        }
    }

    pub(crate) const fn from_bits(bits: u32) -> Self {
        match bits & 3 {
            0 => Form::Complete,
            1 => Form::Start,
            2 => Form::Continue,
            _ => Form::End,
        }
    }

    /// Whether a packet of this form begins a message.
    pub(crate) const fn begins(self) -> bool {
        matches!(self, Form::Complete | Form::Start)
    }

    /// Whether a packet of this form ends a message.
    pub(crate) const fn ends(self) -> bool {
        matches!(self, Form::Complete | Form::End)
    }
}

/// `data` in pieces of up to `size` bytes, each with the form of the packet that carries
/// it. An empty message is one empty [`Form::Complete`] piece.
pub(crate) fn split(data: &[u8], size: usize) -> impl Iterator<Item = (Form, &[u8])> {
    let count = data.len().div_ceil(size).max(1);
    data.chunks(size)
        .chain(data.is_empty().then_some(&[][..]))
        .enumerate()
        .map(move |(index, piece)| {
            let form = match (index == 0, index + 1 == count) {
                (true, true) => Form::Complete,
                (true, false) => Form::Start,
                (false, false) => Form::Continue,
                (false, true) => Form::End,
            };
            (form, piece)
        })
}

/// A 128-bit packet's bytes, first byte first.
pub(crate) fn packet_bytes(packet: [u32; 4]) -> [u8; 16] {
    let mut bytes = [0; 16];
    for (chunk, word) in bytes.chunks_exact_mut(4).zip(packet) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    bytes
}

/// The 128-bit packet made of `bytes`, first byte first.
pub(crate) fn packet_from_bytes(bytes: [u8; 16]) -> [u32; 4] {
    std::array::from_fn(|index| {
        let at = index * 4;
        u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    })
}

/// A utility message (type 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Utility {
    /// Carries nothing: a receiver ignores it (status 0).
    Noop,
    /// The sender's time, in 1/31250 s ticks (wraps at 16 bits).
    JrClock(u16),
    /// The time of the message that follows, in the same ticks.
    JrTimestamp(u16),
    /// Delta clockstamp ticks per quarter note (MIDI clip files).
    TicksPerQuarter(u16),
    /// Ticks since the last event (20 bits).
    DeltaClockstamp(u32),
}

impl Utility {
    /// The packet (utility messages are groupless: the group bits are 0).
    pub fn word(self) -> u32 {
        match self {
            Self::Noop => 0,
            Self::JrClock(time) => (0x1 << 20) | u32::from(time),
            Self::JrTimestamp(time) => (0x2 << 20) | u32::from(time),
            Self::TicksPerQuarter(ticks) => (0x3 << 20) | u32::from(ticks),
            Self::DeltaClockstamp(ticks) => (0x4 << 20) | (ticks & 0xf_ffff),
        }
    }

    /// `None` for other message types and unknown utility statuses.
    pub fn parse(word: u32) -> Option<Self> {
        if word >> 28 != 0 {
            return None;
        }
        let time = word as u16;
        Some(match (word >> 20) & 15 {
            0x0 => Self::Noop,
            0x1 => Self::JrClock(time),
            0x2 => Self::JrTimestamp(time),
            0x3 => Self::TicksPerQuarter(time),
            0x4 => Self::DeltaClockstamp(word & 0xf_ffff),
            _ => return None,
        })
    }
}

/// JR timestamps tick at 31250 per second: `seconds` as ticks, wrapped to 16 bits.
pub fn jr_ticks(seconds: f64) -> u16 {
    ((seconds * 31_250.0).round() as i64).rem_euclid(1 << 16) as u16
}

/// Scales `value` of `from` bits up to `to` bits (the MIDI 2.0 translation rule): 0 stays
/// 0, the centre stays the centre, the maximum becomes the maximum.
///
/// `0 < from <= to <= 32` (the MIDI widths are 7, 14, 16 and 32).
pub fn scale_up(value: u32, from: u32, to: u32) -> u32 {
    debug_assert!(
        0 < from && from <= to && to <= 32,
        "scale_up({from} -> {to} bits)"
    );
    if from == 0 || from >= to || to > 32 {
        return value;
    }
    let scale = to - from;
    let value = value & ((1 << from) - 1);
    let shifted = value << scale;
    let centre = 1u32 << (from - 1);
    if value <= centre {
        return shifted;
    }
    // Above the centre, repeat the bits below the top one to fill the low bits.
    let repeat_bits = from - 1;
    let mut repeat = value & ((1 << repeat_bits) - 1);
    if scale > repeat_bits {
        repeat <<= scale - repeat_bits;
    } else {
        repeat >>= repeat_bits - scale;
    }
    let mut result = shifted;
    while repeat != 0 {
        result |= repeat;
        repeat >>= repeat_bits;
    }
    result
}

/// Scales `value` of `from` bits down to `to` bits (drops the low bits).
///
/// `0 < to <= from <= 32`.
pub fn scale_down(value: u32, from: u32, to: u32) -> u32 {
    debug_assert!(
        0 < to && to <= from && from <= 32,
        "scale_down({from} -> {to} bits)"
    );
    if to == 0 || to > from || from > 32 {
        return value;
    }
    if to == 32 {
        return value;
    }
    (value >> (from - to)) & ((1 << to) - 1)
}

fn type_of(word: u32) -> u32 {
    word >> 28
}

/// A MIDI 1.0 channel message (`[status, data1, data2]`) as a MIDI 1.0 channel-voice UMP
/// (message type 2) in `group` (0..=15). `None` for anything but a channel message.
pub fn midi1_to_ump(group: u8, bytes: [u8; 3]) -> Option<u32> {
    let [status, data1, data2] = bytes;
    if !(0x80..0xf0).contains(&status) {
        return None;
    }
    Some(
        (0x2 << 28)
            | (u32::from(group & 15) << 24)
            | (u32::from(status) << 16)
            | (u32::from(data1 & 0x7f) << 8)
            | u32::from(data2 & 0x7f),
    )
}

/// The MIDI 1.0 bytes in a type-2 UMP. `None` for other message types.
pub fn ump_to_midi1(word: u32) -> Option<[u8; 3]> {
    (type_of(word) == 0x2).then_some(midi1_bytes(word))
}

/// The one MIDI 1.0 message `packet` carries, and how many of its bytes count: a system
/// message (type 1) or MIDI 1.0 channel-voice message (type 2) as it is, a MIDI 2.0
/// channel-voice message (type 4) as the closest MIDI 1.0 message ([`midi2_to_midi1`]).
/// `None` for packets with no single short MIDI 1.0 message (per-note and registered
/// controllers, SysEx, utility and stream messages) and for malformed ones: a packet cut
/// short, or a status that isn't one of the packet's type.
pub fn packet_to_midi1(packet: &[u32]) -> Option<([u8; 3], usize)> {
    let word = *packet.first()?;
    let bytes = match type_of(word) {
        0x1 => Some(midi1_bytes(word)).filter(|bytes| is_system_message(bytes[0])),
        0x2 => Some(midi1_bytes(word)).filter(|bytes| is_channel_message(bytes[0])),
        0x4 => midi2_to_midi1([word, *packet.get(1)?]),
        _ => None,
    }?;
    Some((bytes, length(bytes[0])))
}

/// The status and two data bytes a system (type 1) or MIDI 1.0 channel-voice (type 2)
/// packet carries.
pub(crate) fn midi1_bytes(word: u32) -> [u8; 3] {
    [
        (word >> 16) as u8,
        (word >> 8) as u8 & 0x7f,
        word as u8 & 0x7f,
    ]
}

/// A MIDI 1.0 channel message as a MIDI 2.0 channel-voice packet (type 4, two words) in
/// `group`, with the values scaled up: note on/off (velocity 7 → 16 bits; a note on with
/// velocity 0 becomes a note off), poly and channel pressure and controllers (7 → 32),
/// program change and pitch bend (14 → 32). Controllers stay controllers: RPN/NRPN
/// sequences aren't merged into MIDI 2.0 registered controllers.
pub fn midi1_to_midi2(group: u8, bytes: [u8; 3]) -> Option<[u32; 2]> {
    let [status, data1, data2] = bytes;
    let (data1, data2) = (u32::from(data1 & 0x7f), u32::from(data2 & 0x7f));
    let channel = u32::from(status & 0x0f);
    let mut kind = u32::from(status >> 4);
    let word1 = match kind {
        0x9 if data2 == 0 => {
            kind = 0x8;
            0x8000 << 16
        }
        0x8 | 0x9 => scale_up(data2, 7, 16) << 16,
        0xa | 0xb => scale_up(data2, 7, 32),
        0xc => data1 << 24,
        0xd => scale_up(data1, 7, 32),
        0xe => scale_up((data2 << 7) | data1, 14, 32),
        _ => return None,
    };
    let index = match kind {
        0x8..=0xb => data1 << 8,
        _ => 0,
    };
    Some([
        (0x4 << 28) | (u32::from(group & 15) << 24) | (kind << 20) | (channel << 16) | index,
        word1,
    ])
}

/// A MIDI 2.0 channel-voice packet as the MIDI 1.0 message closest to it (values scaled
/// down; a note on with velocity that scales to 0 plays at 1, since 0 would be a note
/// off). `None` for messages MIDI 1.0 has no single message for (per-note controllers and
/// bend, registered controllers, per-note management) and for other message types.
pub fn midi2_to_midi1(packet: [u32; 2]) -> Option<[u8; 3]> {
    let [word0, word1] = packet;
    if type_of(word0) != 0x4 {
        return None;
    }
    let kind = (word0 >> 20) & 0xf;
    let channel = ((word0 >> 16) & 0xf) as u8;
    let index = ((word0 >> 8) & 0x7f) as u8;
    let status = ((kind as u8) << 4) | channel;
    Some(match kind {
        0x9 => [status, index, (scale_down(word1 >> 16, 16, 7) as u8).max(1)],
        0x8 => [status, index, scale_down(word1 >> 16, 16, 7) as u8],
        0xa | 0xb => [status, index, scale_down(word1, 32, 7) as u8],
        0xc => [status, (word1 >> 24) as u8 & 0x7f, 0],
        0xd => [status, scale_down(word1, 32, 7) as u8, 0],
        0xe => {
            let bend = scale_down(word1, 32, 14);
            [status, (bend & 0x7f) as u8, (bend >> 7) as u8]
        }
        _ => return None,
    })
}

/// Turns a MIDI 1.0 byte stream (from a DIN port, a file or a host's raw MIDI) into UMP:
/// channel messages as type-2 packets (running status understood), system common and
/// real-time messages as type-1 packets, and SysEx as type-3 packets of up to 6 bytes
/// each (without the F0/F7). Real-time bytes may arrive in the middle of other messages.
/// Bytes with no packet form are dropped: the undefined statuses (F4, F5, F9, FD), an F7
/// with no SysEx to end, and data bytes with no status. A status byte that interrupts a
/// SysEx drops it: no end packet is sent, so a reader such as
/// [`UmpToBytestream`](sysex::UmpToBytestream) drops it as unfinished instead of passing
/// on a cut-short SysEx framed as complete.
#[derive(Debug, Clone, Default)]
pub struct BytestreamToUmp {
    group: u8,
    status: u8,
    data: [u8; 2],
    have: usize,
    sysex: [u8; 6],
    sysex_len: usize,
    in_sysex: bool,
    sysex_started: bool,
}

impl BytestreamToUmp {
    /// Packets go to UMP group `group` (0..=15).
    pub fn new(group: u8) -> Self {
        Self {
            group: group & 15,
            ..Self::default()
        }
    }

    /// One byte; `out` receives each packet it completes (1 word for types 1 and 2, 2 for
    /// SysEx).
    pub fn feed(&mut self, byte: u8, mut out: impl FnMut(&[u32])) {
        let group = u32::from(self.group) << 24;
        if byte >= 0xf8 {
            // Real-time: on its own, even mid-message.
            if is_system_message(byte) {
                out(&[(0x1 << 28) | group | (u32::from(byte) << 16)]);
            }
            return;
        }
        if self.in_sysex {
            if byte == 0xf7 {
                self.flush_sysex(true, &mut out);
                self.in_sysex = false;
                return;
            }
            if byte < 0x80 {
                if self.sysex_len == 6 {
                    self.flush_sysex(false, &mut out);
                }
                self.sysex[self.sysex_len] = byte;
                self.sysex_len += 1;
                return;
            }
            // Any other status ends a SysEx that lost its F7, unfinished.
            self.sysex = [0; 6];
            self.sysex_len = 0;
            self.in_sysex = false;
        }
        if byte == 0xf0 {
            self.in_sysex = true;
            self.sysex_started = false;
            self.sysex_len = 0;
            self.status = 0;
            return;
        }
        if byte >= 0x80 {
            self.have = 0;
            if data_bytes(byte) > 0 {
                // A channel message, or MTC quarter frame, song position or song select.
                self.status = byte;
            } else {
                // A system common byte ends running status. Tune request is a message on
                // its own; a stray F7 and the undefined F4 and F5 are nothing.
                self.status = 0;
                if is_system_message(byte) {
                    out(&[(0x1 << 28) | group | (u32::from(byte) << 16)]);
                }
            }
            return;
        }
        if self.status == 0 {
            return; // data with no status: dropped
        }
        self.data[self.have] = byte;
        self.have += 1;
        let needed = data_bytes(self.status);
        if self.have < needed {
            return;
        }
        self.have = 0;
        let (d1, d2) = (
            u32::from(self.data[0]),
            if needed == 2 {
                u32::from(self.data[1])
            } else {
                0
            },
        );
        let kind = if self.status >= 0xf0 { 0x1 } else { 0x2 };
        out(&[(kind << 28) | group | (u32::from(self.status) << 16) | (d1 << 8) | d2]);
        if self.status >= 0xf0 {
            // System common messages don't set running status.
            self.status = 0;
        }
    }

    fn flush_sysex(&mut self, last: bool, out: &mut impl FnMut(&[u32])) {
        let form = match (self.sysex_started, last) {
            (false, true) => Form::Complete,
            (false, false) => Form::Start,
            (true, false) => Form::Continue,
            (true, true) => Form::End,
        };
        self.sysex_started = true;
        let bytes = &self.sysex;
        let word0 = (0x3 << 28)
            | (u32::from(self.group) << 24)
            | (form.bits() << 20)
            | ((self.sysex_len as u32) << 16)
            | (u32::from(bytes[0]) << 8)
            | u32::from(bytes[1]);
        let word1 = (u32::from(bytes[2]) << 24)
            | (u32::from(bytes[3]) << 16)
            | (u32::from(bytes[4]) << 8)
            | u32::from(bytes[5]);
        out(&[word0, word1]);
        self.sysex = [0; 6];
        self.sysex_len = 0;
    }
}

/// Data bytes after a status byte.
fn data_bytes(status: u8) -> usize {
    length(status).saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(packet: &[u32]) -> Option<Vec<u8>> {
        packet_to_midi1(packet).map(|(bytes, len)| bytes[..len].to_vec())
    }

    #[test]
    fn a_packet_becomes_the_one_midi1_message_it_carries() {
        // MIDI 1.0 channel voice: note on (group 3, channel 2), program change, bend.
        assert_eq!(message(&[0x2392_3c64]), Some(vec![0x92, 60, 100]));
        assert_eq!(message(&[0x20c5_0700]), Some(vec![0xc5, 7]));
        assert_eq!(message(&[0x20e0_0040]), Some(vec![0xe0, 0, 0x40]));
        // System: clock, song position, song select.
        assert_eq!(message(&[0x10f8_0000]), Some(vec![0xf8]));
        assert_eq!(message(&[0x10f2_1020]), Some(vec![0xf2, 0x10, 0x20]));
        assert_eq!(message(&[0x10f3_0500]), Some(vec![0xf3, 5]));
        // MIDI 2.0 channel voice: note on at full velocity.
        assert_eq!(
            message(&[0x4090_3c00, 0xffff_0000]),
            Some(vec![0x90, 60, 127])
        );
    }

    #[test]
    fn packets_with_no_single_midi1_message_are_none() {
        // A MIDI 2.0 packet with its second word missing, and a per-note controller.
        assert_eq!(message(&[0x4090_3c00]), None);
        assert_eq!(message(&[0x4000_3c01, 0x8000_0000]), None);
        // A SysEx7 packet, a utility NOOP, nothing at all.
        assert_eq!(message(&[0x3016_7e7f, 0x0601_0000]), None);
        assert_eq!(message(&[0x0000_0000]), None);
        assert_eq!(message(&[]), None);
        // Type 2 with a system status, type 1 with a channel status, with F7 and with
        // the undefined F4 and FD.
        assert_eq!(message(&[0x20f8_0000]), None);
        assert_eq!(message(&[0x1090_3c64]), None);
        assert_eq!(message(&[0x10f7_0000]), None);
        assert_eq!(message(&[0x10f4_0000]), None);
        assert_eq!(message(&[0x10fd_0000]), None);
    }

    #[test]
    fn scaling_keeps_zero_centre_and_maximum() {
        assert_eq!(scale_up(0, 7, 32), 0);
        assert_eq!(scale_up(64, 7, 32), 0x8000_0000);
        assert_eq!(scale_up(127, 7, 32), 0xffff_ffff);
        assert_eq!(scale_up(127, 7, 16), 0xffff);
        assert_eq!(scale_up(0x2000, 14, 32), 0x8000_0000);
        assert_eq!(scale_up(0x3fff, 14, 32), 0xffff_ffff);
        for value in 0..128 {
            assert_eq!(scale_down(scale_up(value, 7, 32), 32, 7), value, "{value}");
            assert_eq!(scale_down(scale_up(value, 7, 16), 16, 7), value, "{value}");
        }
    }

    #[test]
    fn midi1_and_midi2_round_trip() {
        for bytes in [
            [0x93, 60, 100],
            [0x83, 60, 0],
            [0xb1, 74, 127],
            [0xe0, 0x00, 0x40],
            [0xc5, 12, 0],
            [0xd2, 33, 0],
            [0xa0, 61, 5],
        ] {
            let packet = midi1_to_midi2(0, bytes).unwrap();
            assert_eq!(midi2_to_midi1(packet), Some(bytes), "{bytes:x?}");
            let word = midi1_to_ump(3, bytes).unwrap();
            assert_eq!(word >> 24 & 0xf, 3);
            assert_eq!(ump_to_midi1(word), Some(bytes));
        }
        // Note on with velocity 0 is a note off in MIDI 2.0.
        let off = midi1_to_midi2(0, [0x90, 60, 0]).unwrap();
        assert_eq!((off[0] >> 20) & 0xf, 0x8);
        // A MIDI 2.0 velocity too small for 7 bits still plays.
        assert_eq!(
            midi2_to_midi1([0x4090_3c00, 0x0001_0000]),
            Some([0x90, 60, 1])
        );
        assert_eq!(midi1_to_ump(0, [0xf0, 1, 2]), None);
    }

    #[test]
    fn the_byte_stream_reader_handles_running_status_realtime_and_sysex() {
        let mut reader = BytestreamToUmp::new(0);
        let mut packets: Vec<Vec<u32>> = Vec::new();
        let bytes = [
            0x90, 60, 100, 62, 101, // running status
            0x90, 0xf8, 64, 90, // clock in the middle
            0xf0, 1, 2, 3, 4, 5, 6, 7, 8, 0xf7, // 8 bytes of SysEx: two packets
            0xf0, 9, 0xf7, // one short packet
        ];
        for byte in bytes {
            reader.feed(byte, |packet| packets.push(packet.to_vec()));
        }
        assert_eq!(packets[0], [0x2090_3c64]);
        assert_eq!(packets[1], [0x2090_3e65]);
        assert_eq!(packets[2], [0x10f8_0000]);
        assert_eq!(packets[3], [0x2090_405a]);
        assert_eq!(packets[4], [0x3016_0102, 0x0304_0506], "start, 6 bytes");
        assert_eq!(packets[5], [0x3032_0708, 0x0000_0000], "end, 2 bytes");
        assert_eq!(packets[6], [0x3001_0900, 0x0000_0000], "complete, 1 byte");
        assert_eq!(packets.len(), 7);
    }

    #[test]
    fn a_status_that_interrupts_a_sysex_leaves_it_unfinished() {
        let packets_of = |bytes: &[u8]| {
            let mut reader = BytestreamToUmp::new(0);
            let mut packets: Vec<Vec<u32>> = Vec::new();
            for &byte in bytes {
                reader.feed(byte, |packet| packets.push(packet.to_vec()));
            }
            packets
        };
        // Short: nothing of it was sent, and nothing is.
        assert_eq!(packets_of(&[0xf0, 1, 2, 0x80, 60, 0]), [vec![0x2080_3c00]]);
        // Long: its start went out, and no end follows.
        assert_eq!(
            packets_of(&[0xf0, 1, 2, 3, 4, 5, 6, 7, 0x80, 60, 0]),
            [vec![0x3016_0102, 0x0304_0506], vec![0x2080_3c00]]
        );
    }

    #[test]
    fn packets_are_sized_by_message_type() {
        // Utility, system, MIDI 1.0 voice, SysEx7, MIDI 2.0 voice, SysEx8, flex, stream,
        // and a reserved 96-bit type, back to back.
        let words = [
            0x0020_0100, // JR timestamp
            0x10f8_0000,
            0x2390_3c64,
            0x3301_0100,
            0,
            0x4490_3c00,
            0x8000_0000,
            0x5500_0000,
            0,
            0,
            0,
            0xd010_0000,
            0,
            0,
            0,
            0xf000_0101,
            0x1f,
            0,
            0,
            0xb000_0000,
            0,
            0,
            0x2090, // cut short: a lone 0x0 word is utility, so add a truncated type 4
            0x4000_0000,
        ];
        let sizes: Vec<usize> = packets(&words).map(<[u32]>::len).collect();
        assert_eq!(sizes, [1, 1, 1, 2, 2, 4, 4, 4, 3, 1]);
        let groups: Vec<Option<u8>> = packets(&words).map(|p| group_of(p[0])).collect();
        assert_eq!(&groups[..5], &[None, Some(0), Some(3), Some(3), Some(4)]);
        assert_eq!(groups[7], None, "stream messages are groupless");
        assert_eq!(MessageType::of(0xd000_0000), MessageType::FlexData);
        assert_eq!(MessageType::of(0x6000_0000), MessageType::Reserved(6));
        // Utility messages.
        assert_eq!(
            Utility::parse(0x0020_0100),
            Some(Utility::JrTimestamp(0x100))
        );
        for utility in [
            Utility::Noop,
            Utility::JrClock(0xbeef),
            Utility::JrTimestamp(7),
            Utility::TicksPerQuarter(960),
            Utility::DeltaClockstamp(0xf_ffff),
        ] {
            assert_eq!(Utility::parse(utility.word()), Some(utility));
        }
        assert_eq!(Utility::JrClock(0x1234).word(), 0x0010_1234);
        assert_eq!(jr_ticks(1.0), 31_250);
        assert_eq!(jr_ticks(2.5), ((2.5 * 31_250.0) as u32 % 65_536) as u16);
    }
}
