//! Flex data (UMP message type 0xD): tempo, time signature and metronome messages, and
//! text (metadata such as the project or clip name, and performance text such as
//! lyrics) split over as many 128-bit packets as it needs, built and read back.
//!
//! Each packet is addressed to one channel or to the whole group. Chord name messages
//! aren't built here.

use super::{Form, packet_from_bytes, split};

/// Who a flex data message is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Address {
    /// One channel (0..=15) of the group.
    Channel(u8),
    /// The whole group.
    Group,
}

/// Status banks.
pub mod bank {
    /// Setup and performance: tempo, time signature, metronome, key signature, chord.
    pub const SETUP: u8 = 0x00;
    /// Metadata text.
    pub const METADATA_TEXT: u8 = 0x01;
    /// Performance text (lyrics).
    pub const PERFORMANCE_TEXT: u8 = 0x02;
}

/// Metadata text statuses (bank [`bank::METADATA_TEXT`]).
pub mod metadata {
    /// Text of no stated kind.
    pub const UNKNOWN: u8 = 0x00;
    /// Name of the project the material belongs to.
    pub const PROJECT_NAME: u8 = 0x01;
    /// Name of the composition or song.
    pub const COMPOSITION_NAME: u8 = 0x02;
    /// Name of the MIDI clip.
    pub const CLIP_NAME: u8 = 0x03;
    /// Copyright notice.
    pub const COPYRIGHT: u8 = 0x04;
    /// Composer's name.
    pub const COMPOSER: u8 = 0x05;
    /// Lyricist's name.
    pub const LYRICIST: u8 = 0x06;
    /// Arranger's name.
    pub const ARRANGER: u8 = 0x07;
    /// Publisher's name.
    pub const PUBLISHER: u8 = 0x08;
    /// Name of the primary performer.
    pub const PRIMARY_PERFORMER: u8 = 0x09;
    /// Name of an accompanying performer.
    pub const ACCOMPANYING_PERFORMER: u8 = 0x0a;
    /// Date of the recording or concert.
    pub const RECORDING_DATE: u8 = 0x0b;
    /// Place of the recording or concert.
    pub const RECORDING_LOCATION: u8 = 0x0c;
}

/// Performance text statuses (bank [`bank::PERFORMANCE_TEXT`]).
pub mod performance {
    /// Performance text of no stated kind.
    pub const UNKNOWN: u8 = 0x00;
    /// Lyrics, sent at the time they are sung.
    pub const LYRICS: u8 = 0x01;
    /// The language of the lyrics that follow, as a language tag (`en-GB`).
    pub const LYRICS_LANGUAGE: u8 = 0x02;
    /// Ruby: small pronunciation text shown beside the lyrics, as with Japanese furigana.
    pub const RUBY: u8 = 0x03;
    /// The language of the ruby text that follows, as a language tag.
    pub const RUBY_LANGUAGE: u8 = 0x04;
}

const TEMPO: u8 = 0x00;
const TIME_SIGNATURE: u8 = 0x01;
const METRONOME: u8 = 0x02;
const KEY_SIGNATURE: u8 = 0x05;

/// A key signature ([`key_signature`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySignature {
    /// Sharps (positive) or flats (negative), -7..=7; -8 marks a non-standard key.
    pub sharps: i8,
    /// The tonic: 1 is A, 2 B ... 7 G; 0 unknown.
    pub tonic: u8,
}

/// Text bytes in one packet.
pub const TEXT_PER_PACKET: usize = 12;

fn word0(group: u8, form: Form, address: Address, status_bank: u8, status: u8) -> u32 {
    let (addrs, channel) = match address {
        Address::Channel(channel) => (0, channel & 15),
        Address::Group => (1, 0),
    };
    (0xd << 28)
        | (u32::from(group & 15) << 24)
        | (form.bits() << 22)
        | (addrs << 20)
        | (u32::from(channel) << 16)
        | (u32::from(status_bank) << 8)
        | u32::from(status)
}

/// Set Tempo: `bpm` as 10-nanosecond units per quarter note.
pub fn tempo(group: u8, address: Address, bpm: f64) -> [u32; 4] {
    let units = if bpm > 0.0 && bpm.is_finite() {
        (6e9 / bpm).round().clamp(1.0, f64::from(u32::MAX)) as u32
    } else {
        // 120 BPM.
        50_000_000
    };
    [
        word0(group, Form::Complete, address, bank::SETUP, TEMPO),
        units,
        0,
        0,
    ]
}

/// Set Time Signature: `numerator / 2^denominator_power` (6/8 is `(6, 3)`) and the
/// thirty-second notes per quarter (8 normally), as in a Standard MIDI File.
pub fn time_signature(
    group: u8,
    address: Address,
    numerator: u8,
    denominator_power: u8,
    thirty_seconds_per_quarter: u8,
) -> [u32; 4] {
    [
        word0(group, Form::Complete, address, bank::SETUP, TIME_SIGNATURE),
        (u32::from(numerator) << 24)
            | (u32::from(denominator_power) << 16)
            | (u32::from(thirty_seconds_per_quarter) << 8),
        0,
        0,
    ]
}

/// A metronome setting ([`metronome`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Metronome {
    /// MIDI clocks (24 per quarter) per primary click.
    pub clocks_per_click: u8,
    /// Bar accent pattern: the clicks in each of up to three parts.
    pub accents: [u8; 3],
    /// Subdivision clicks between primary clicks (two levels).
    pub subdivisions: [u8; 2],
}

/// Set Metronome.
pub fn metronome(group: u8, address: Address, metronome: Metronome) -> [u32; 4] {
    let [a, b, c] = metronome.accents;
    let [s1, s2] = metronome.subdivisions;
    [
        word0(group, Form::Complete, address, bank::SETUP, METRONOME),
        u32::from_be_bytes([metronome.clocks_per_click, a, b, c]),
        u32::from_be_bytes([s1, s2, 0, 0]),
        0,
    ]
}

/// Set Key Signature: sharps or flats in the top four bits of the data word (signed), the
/// tonic note in the next four.
pub fn key_signature(group: u8, address: Address, key: KeySignature) -> [u32; 4] {
    let sharps = (key.sharps.clamp(-8, 7) as u8) & 0x0f;
    [
        word0(group, Form::Complete, address, bank::SETUP, KEY_SIGNATURE),
        (u32::from(sharps) << 28) | (u32::from(key.tonic & 0x0f) << 24),
        0,
        0,
    ]
}

/// `text` (UTF-8) as flex data packets of `status_bank` and `status` (one of
/// [`metadata`] or [`performance`]): one complete packet when it fits in 12 bytes, else a
/// start, continues and an end. A text cut mid-character is joined back whole.
pub fn text(
    group: u8,
    address: Address,
    status_bank: u8,
    status: u8,
    text: &str,
    mut emit: impl FnMut([u32; 4]),
) {
    for (form, piece) in split(text.as_bytes(), TEXT_PER_PACKET) {
        let mut bytes = [0_u8; 16];
        bytes[4..4 + piece.len()].copy_from_slice(piece);
        let mut packet = packet_from_bytes(bytes);
        packet[0] = word0(group, form, address, status_bank, status);
        emit(packet);
    }
}

/// A flex data message read back by [`FlexReader`].
#[derive(Debug, Clone, PartialEq)]
pub enum Flex {
    /// Beats per minute.
    Tempo(f64),
    /// Set Time Signature.
    TimeSignature {
        /// Beats in a bar, as written: 6 for 6/8.
        numerator: u8,
        /// The beat's note value as a power of two: 2 for a quarter, 3 for an eighth.
        denominator_power: u8,
        /// 32nd notes per quarter note; 8 normally.
        thirty_seconds_per_quarter: u8,
    },
    /// Set Metronome.
    Metronome(Metronome),
    /// Set Key Signature.
    KeySignature(KeySignature),
    /// Text from the metadata or performance text bank, joined from its packets.
    Text {
        /// The status bank: [`bank::METADATA_TEXT`] or [`bank::PERFORMANCE_TEXT`].
        status_bank: u8,
        /// Which text it is: a [`metadata`] or [`performance`] status, by bank.
        status: u8,
        /// The text of every packet joined, cut at the reader's limit or at its first byte that
        /// isn't UTF-8.
        text: String,
    },
    /// Any other status (chord name, unknown banks): the bank, status and
    /// the first packet's three data words.
    Other {
        /// The status bank byte of the packet's first word.
        status_bank: u8,
        /// The status byte of the packet's first word.
        status: u8,
        /// The packet's second, third and fourth words, undecoded.
        data: [u32; 3],
    },
}

/// Reads flex data packets, joining multi-packet text. Text longer than its limit is cut
/// there (on a character boundary), and text that isn't UTF-8 at its first bad byte.
/// Allocates in [`new`](Self::new) and when it returns a text.
#[derive(Debug, Clone)]
pub struct FlexReader {
    text: Vec<u8>,
    limit: usize,
    open: Option<(u8, u8, u8, Address)>,
}

impl FlexReader {
    /// Joined texts up to `max_text` bytes.
    pub fn new(max_text: usize) -> Self {
        Self {
            text: Vec::with_capacity(max_text),
            limit: max_text,
            open: None,
        }
    }

    /// One packet: `Some((group, address, message))` when it completes a message.
    pub fn feed(&mut self, packet: [u32; 4]) -> Option<(u8, Address, Flex)> {
        let word0 = packet[0];
        if word0 >> 28 != 0xd {
            return None;
        }
        let group = ((word0 >> 24) & 15) as u8;
        let form = Form::from_bits(word0 >> 22);
        let address = match (word0 >> 20) & 3 {
            0 => Address::Channel(((word0 >> 16) & 15) as u8),
            _ => Address::Group,
        };
        let status_bank = (word0 >> 8) as u8;
        let status = word0 as u8;
        if status_bank == bank::METADATA_TEXT || status_bank == bank::PERFORMANCE_TEXT {
            let key = (group, status_bank, status, address);
            if form.begins() {
                self.text.clear();
                self.open = Some(key);
            } else if self.open != Some(key) {
                return None;
            }
            for word in &packet[1..] {
                for byte in word.to_be_bytes() {
                    if byte != 0 && self.text.len() < self.limit {
                        self.text.push(byte);
                    }
                }
            }
            if form.ends() {
                self.open = None;
                // Up to the first byte that isn't UTF-8 (a text cut at the limit).
                let valid = match std::str::from_utf8(&self.text) {
                    Ok(text) => text.len(),
                    Err(error) => error.valid_up_to(),
                };
                let text = String::from_utf8_lossy(&self.text[..valid]).into_owned();
                return Some((
                    group,
                    address,
                    Flex::Text {
                        status_bank,
                        status,
                        text,
                    },
                ));
            }
            return None;
        }
        let message = match (status_bank, status) {
            (bank::SETUP, TEMPO) if packet[1] > 0 => Flex::Tempo(6e9 / f64::from(packet[1])),
            (bank::SETUP, TIME_SIGNATURE) => {
                let [numerator, denominator_power, thirty_seconds_per_quarter, _] =
                    packet[1].to_be_bytes();
                Flex::TimeSignature {
                    numerator,
                    denominator_power,
                    thirty_seconds_per_quarter,
                }
            }
            (bank::SETUP, METRONOME) => {
                let [clocks_per_click, a, b, c] = packet[1].to_be_bytes();
                let [s1, s2, _, _] = packet[2].to_be_bytes();
                Flex::Metronome(Metronome {
                    clocks_per_click,
                    accents: [a, b, c],
                    subdivisions: [s1, s2],
                })
            }
            (bank::SETUP, KEY_SIGNATURE) => {
                let nibble = (packet[1] >> 28) as u8;
                // Sign-extend the four-bit count.
                let sharps = ((nibble << 4) as i8) >> 4;
                Flex::KeySignature(KeySignature {
                    sharps,
                    tonic: ((packet[1] >> 24) & 0x0f) as u8,
                })
            }
            _ => Flex::Other {
                status_bank,
                status,
                data: [packet[1], packet[2], packet[3]],
            },
        };
        Some((group, address, message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_messages_round_trip() {
        let mut reader = FlexReader::new(256);
        let packet = tempo(3, Address::Group, 120.0);
        assert_eq!(
            packet[0], 0xd310_0000,
            "group 3, complete, group-addressed, tempo"
        );
        assert_eq!(packet[1], 50_000_000);
        assert_eq!(
            reader.feed(packet),
            Some((3, Address::Group, Flex::Tempo(120.0)))
        );
        assert_eq!(
            reader.feed(time_signature(0, Address::Channel(4), 6, 3, 8)),
            Some((
                0,
                Address::Channel(4),
                Flex::TimeSignature {
                    numerator: 6,
                    denominator_power: 3,
                    thirty_seconds_per_quarter: 8
                }
            ))
        );
        let click = Metronome {
            clocks_per_click: 24,
            accents: [4, 0, 0],
            subdivisions: [2, 0],
        };
        assert_eq!(
            reader.feed(metronome(0, Address::Group, click)),
            Some((0, Address::Group, Flex::Metronome(click)))
        );
        for key in [
            KeySignature {
                sharps: -3,
                tonic: 3,
            },
            KeySignature {
                sharps: 7,
                tonic: 6,
            },
            KeySignature {
                sharps: -8,
                tonic: 0,
            },
        ] {
            assert_eq!(
                reader.feed(key_signature(2, Address::Channel(1), key)),
                Some((2, Address::Channel(1), Flex::KeySignature(key)))
            );
        }
        assert_eq!(
            key_signature(
                0,
                Address::Group,
                KeySignature {
                    sharps: -1,
                    tonic: 6
                }
            )[1],
            0xf600_0000,
            "one flat (F major), tonic F"
        );
        assert_eq!(reader.feed([0x4090_3c00, 0, 0, 0]), None, "not flex data");
        assert!(matches!(
            reader.feed([0xd010_0006, 1, 2, 3]),
            Some((_, _, Flex::Other { status: 6, .. }))
        ));
    }

    #[test]
    fn text_splits_and_joins() {
        let name = "Verse 2 — strings and choir";
        let mut packets = Vec::new();
        text(
            1,
            Address::Group,
            bank::METADATA_TEXT,
            metadata::CLIP_NAME,
            name,
            |p| packets.push(p),
        );
        assert_eq!(packets.len(), name.len().div_ceil(TEXT_PER_PACKET));
        let mut reader = FlexReader::new(256);
        let mut got = None;
        for packet in packets {
            got = reader.feed(packet).or(got);
        }
        assert_eq!(
            got,
            Some((
                1,
                Address::Group,
                Flex::Text {
                    status_bank: bank::METADATA_TEXT,
                    status: metadata::CLIP_NAME,
                    text: name.to_string()
                }
            ))
        );
        // A short lyric fits in one packet; an empty text is one empty packet.
        let mut one = Vec::new();
        text(
            0,
            Address::Channel(0),
            bank::PERFORMANCE_TEXT,
            performance::LYRICS,
            "la",
            |p| one.push(p),
        );
        text(
            0,
            Address::Channel(0),
            bank::PERFORMANCE_TEXT,
            performance::LYRICS,
            "",
            |p| one.push(p),
        );
        assert_eq!(one.len(), 2);
        assert!(
            matches!(reader.feed(one[0]), Some((_, _, Flex::Text { ref text, .. })) if text == "la")
        );
        assert!(
            matches!(reader.feed(one[1]), Some((_, _, Flex::Text { ref text, .. })) if text.is_empty())
        );
        // A continue with no start is ignored.
        let mut long = Vec::new();
        text(
            0,
            Address::Group,
            bank::METADATA_TEXT,
            0,
            &"x".repeat(30),
            |p| long.push(p),
        );
        assert_eq!(reader.feed(long[1]), None);
    }
}
