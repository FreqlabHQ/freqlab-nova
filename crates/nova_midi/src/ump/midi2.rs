//! MIDI 2.0 channel voice messages (UMP message type 4) built at full resolution: notes
//! with 16-bit velocity and an attribute, 32-bit controllers, registered and assignable
//! controllers (RPN/NRPN) and their relative forms, per-note controllers, per-note pitch
//! bend and per-note management, program change with bank, pressure and pitch bend.
//!
//! Every builder returns the packet's two words; groups and channels are 0..=15, and 7-bit
//! fields are masked. Read them back with [`parse`].

/// A note attribute (MIDI 2.0 note on/off attribute type).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attribute {
    /// No attribute (type 0): the attribute data is 0.
    None,
    /// Manufacturer-specific data.
    Manufacturer(u16),
    /// Profile-specific data.
    Profile(u16),
    /// Pitch 7.9: the note's pitch as a 7-bit note number and a 9-bit fraction of a
    /// semitone, overriding the note number for tuning.
    Pitch7_9(u16),
    /// Attribute types the specification hasn't defined: `(type, data)`.
    Other(u8, u16),
}

impl Attribute {
    fn split(self) -> (u8, u16) {
        match self {
            Self::None => (0, 0),
            Self::Manufacturer(data) => (1, data),
            Self::Profile(data) => (2, data),
            Self::Pitch7_9(data) => (3, data),
            Self::Other(kind, data) => (kind, data),
        }
    }

    pub(crate) fn join(kind: u8, data: u16) -> Self {
        match kind {
            0 => Self::None,
            1 => Self::Manufacturer(data),
            2 => Self::Profile(data),
            3 => Self::Pitch7_9(data),
            other => Self::Other(other, data),
        }
    }

    /// A pitch 7.9 attribute for a fractional note number (0..128, clamped).
    pub fn pitch(note: f32) -> Self {
        let fixed = (note.clamp(0.0, 127.998) * 512.0).round() as u32;
        Self::Pitch7_9(fixed.min(0xffff) as u16)
    }

    /// The fractional note number of a pitch 7.9 attribute.
    pub fn pitch_of(self) -> Option<f32> {
        match self {
            Self::Pitch7_9(data) => Some(f32::from(data) / 512.0),
            _ => None,
        }
    }
}

/// A channel-voice packet's first word: `status` is the 4-bit opcode, `byte3` and `byte4`
/// its last two bytes as given.
pub(crate) const fn word0(group: u8, status: u8, channel: u8, byte3: u8, byte4: u8) -> u32 {
    (0x4 << 28)
        | ((group as u32 & 15) << 24)
        | ((status as u32 & 15) << 20)
        | ((channel as u32 & 15) << 16)
        | ((byte3 as u32) << 8)
        | byte4 as u32
}

/// Note on with a 16-bit velocity (0 is a quiet note, not a release, in MIDI 2.0).
pub fn note_on(group: u8, channel: u8, key: u8, velocity: u16, attribute: Attribute) -> [u32; 2] {
    let (kind, data) = attribute.split();
    [
        word0(group, 0x9, channel, key & 0x7f, kind),
        (u32::from(velocity) << 16) | u32::from(data),
    ]
}

/// Note off with a 16-bit release velocity.
pub fn note_off(group: u8, channel: u8, key: u8, velocity: u16, attribute: Attribute) -> [u32; 2] {
    let (kind, data) = attribute.split();
    [
        word0(group, 0x8, channel, key & 0x7f, kind),
        (u32::from(velocity) << 16) | u32::from(data),
    ]
}

/// Polyphonic pressure, 32 bits.
pub const fn poly_pressure(group: u8, channel: u8, key: u8, value: u32) -> [u32; 2] {
    [word0(group, 0xa, channel, key & 0x7f, 0), value]
}

/// Control change, 32 bits. Bank select, data entry and (N)RPN controllers (0, 6, 32,
/// 38, 98–101) aren't sent this way in MIDI 2.0: use the controller messages below.
pub const fn control_change(group: u8, channel: u8, controller: u8, value: u32) -> [u32; 2] {
    [word0(group, 0xb, channel, controller & 0x7f, 0), value]
}

/// Program change, with a bank (`Some((msb, lsb))`) or without.
pub const fn program_change(
    group: u8,
    channel: u8,
    program: u8,
    bank: Option<(u8, u8)>,
) -> [u32; 2] {
    let (flags, msb, lsb) = match bank {
        Some((msb, lsb)) => (1, msb & 0x7f, lsb & 0x7f),
        None => (0, 0, 0),
    };
    [
        word0(group, 0xc, channel, 0, flags),
        ((program as u32 & 0x7f) << 24) | ((msb as u32) << 8) | lsb as u32,
    ]
}

/// Channel pressure, 32 bits.
pub const fn channel_pressure(group: u8, channel: u8, value: u32) -> [u32; 2] {
    [word0(group, 0xd, channel, 0, 0), value]
}

/// Pitch bend, 32 bits unsigned, centred on `0x8000_0000`.
pub const fn pitch_bend(group: u8, channel: u8, value: u32) -> [u32; 2] {
    [word0(group, 0xe, channel, 0, 0), value]
}

/// A pitch bend from -1..=1 as its 32-bit value (min-centre-max: -1 is 0, 0 is
/// `0x8000_0000`, 1 is `u32::MAX`).
pub fn bend_value(bend: f64) -> u32 {
    let bend = if bend.is_nan() {
        0.0
    } else {
        bend.clamp(-1.0, 1.0)
    };
    if bend >= 0.0 {
        0x8000_0000 + (bend * f64::from(0x7fff_ffff_u32)).round() as u32
    } else {
        ((1.0 + bend) * 2_147_483_648.0).round() as u32
    }
}

/// A registered controller (RPN): `bank` and `index` are the RPN's MSB and LSB.
pub const fn registered_controller(
    group: u8,
    channel: u8,
    bank: u8,
    index: u8,
    value: u32,
) -> [u32; 2] {
    [word0(group, 0x2, channel, bank & 0x7f, index & 0x7f), value]
}

/// An assignable controller (NRPN).
pub const fn assignable_controller(
    group: u8,
    channel: u8,
    bank: u8,
    index: u8,
    value: u32,
) -> [u32; 2] {
    [word0(group, 0x3, channel, bank & 0x7f, index & 0x7f), value]
}

/// A relative registered controller: `delta` is added to the current value.
pub const fn relative_registered_controller(
    group: u8,
    channel: u8,
    bank: u8,
    index: u8,
    delta: i32,
) -> [u32; 2] {
    [
        word0(group, 0x4, channel, bank & 0x7f, index & 0x7f),
        delta as u32,
    ]
}

/// A relative assignable controller.
pub const fn relative_assignable_controller(
    group: u8,
    channel: u8,
    bank: u8,
    index: u8,
    delta: i32,
) -> [u32; 2] {
    [
        word0(group, 0x5, channel, bank & 0x7f, index & 0x7f),
        delta as u32,
    ]
}

/// A registered per-note controller (`index` 0..=255; 3 is pitch 7.25, 7 volume, 10 pan,
/// 74 brightness...).
pub const fn registered_per_note_controller(
    group: u8,
    channel: u8,
    key: u8,
    index: u8,
    value: u32,
) -> [u32; 2] {
    [word0(group, 0x0, channel, key & 0x7f, index), value]
}

/// An assignable per-note controller (`index` 0..=255, the receiver's own meaning).
pub const fn assignable_per_note_controller(
    group: u8,
    channel: u8,
    key: u8,
    index: u8,
    value: u32,
) -> [u32; 2] {
    [word0(group, 0x1, channel, key & 0x7f, index), value]
}

/// Per-note pitch bend, 32 bits centred on `0x8000_0000`.
pub const fn per_note_pitch_bend(group: u8, channel: u8, key: u8, value: u32) -> [u32; 2] {
    [word0(group, 0x6, channel, key & 0x7f, 0), value]
}

/// Per-note management: `detach` detaches the per-note controllers from earlier notes on
/// this key, `reset` sets them back to their defaults.
pub const fn per_note_management(
    group: u8,
    channel: u8,
    key: u8,
    detach: bool,
    reset: bool,
) -> [u32; 2] {
    let flags = ((detach as u8) << 1) | reset as u8;
    [word0(group, 0xf, channel, key & 0x7f, flags), 0]
}

/// A MIDI 2.0 channel voice message, read from its two words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    /// Note off (status 0x8).
    NoteOff {
        /// Note number, 0..=127.
        key: u8,
        /// Release velocity, 0..=65535.
        velocity: u16,
        /// The attribute type and data from the packet.
        attribute: Attribute,
    },
    /// Note on (status 0x9).
    NoteOn {
        /// Note number, 0..=127.
        key: u8,
        /// Velocity, 0..=65535; 0 is the quietest note, not a note off.
        velocity: u16,
        /// The attribute type and data from the packet.
        attribute: Attribute,
    },
    /// Polyphonic pressure (status 0xA).
    PolyPressure {
        /// Note number, 0..=127.
        key: u8,
        /// Pressure on that note, full 32-bit range.
        value: u32,
    },
    /// Control change (status 0xB).
    ControlChange {
        /// Controller number, 0..=127.
        controller: u8,
        /// Controller value, full 32-bit range.
        value: u32,
    },
    /// Program change (status 0xC).
    ProgramChange {
        /// Program number, 0..=127.
        program: u8,
        /// Bank select `(msb, lsb)`, 7 bits each; `None` when the packet's bank-valid flag is
        /// clear.
        bank: Option<(u8, u8)>,
    },
    /// Channel pressure (status 0xD).
    ChannelPressure {
        /// Pressure for the whole channel, full 32-bit range.
        value: u32,
    },
    /// Pitch bend (status 0xE).
    PitchBend {
        /// Unsigned 32-bit bend; `0x8000_0000` is centre.
        value: u32,
    },
    /// Registered controller, MIDI 1.0's RPN (status 0x2).
    RegisteredController {
        /// The RPN's MSB, 0..=127.
        bank: u8,
        /// The RPN's LSB, 0..=127.
        index: u8,
        /// The parameter's value, full 32-bit range.
        value: u32,
    },
    /// Assignable controller, MIDI 1.0's NRPN (status 0x3).
    AssignableController {
        /// The NRPN's MSB, 0..=127.
        bank: u8,
        /// The NRPN's LSB, 0..=127.
        index: u8,
        /// The parameter's value, full 32-bit range.
        value: u32,
    },
    /// Relative registered controller (status 0x4).
    RelativeRegisteredController {
        /// The RPN's MSB, 0..=127.
        bank: u8,
        /// The RPN's LSB, 0..=127.
        index: u8,
        /// Signed amount to add to the parameter's 32-bit value.
        delta: i32,
    },
    /// Relative assignable controller (status 0x5).
    RelativeAssignableController {
        /// The NRPN's MSB, 0..=127.
        bank: u8,
        /// The NRPN's LSB, 0..=127.
        index: u8,
        /// Signed amount to add to the parameter's 32-bit value.
        delta: i32,
    },
    /// Registered per-note controller (status 0x0).
    RegisteredPerNoteController {
        /// Note number the controller applies to, 0..=127.
        key: u8,
        /// Per-note controller number, 0..=255, as the specification assigns them.
        index: u8,
        /// Controller value, full 32-bit range.
        value: u32,
    },
    /// Assignable per-note controller (status 0x1).
    AssignablePerNoteController {
        /// Note number the controller applies to, 0..=127.
        key: u8,
        /// Per-note controller number, 0..=255; the receiver gives it its meaning.
        index: u8,
        /// Controller value, full 32-bit range.
        value: u32,
    },
    /// Per-note pitch bend (status 0x6).
    PerNotePitchBend {
        /// Note number the bend applies to, 0..=127.
        key: u8,
        /// Unsigned 32-bit bend; `0x8000_0000` is centre.
        value: u32,
    },
    /// Per-note management (status 0xF).
    PerNoteManagement {
        /// Note number, 0..=127.
        key: u8,
        /// The D flag: later per-note controllers on this key no longer reach notes already
        /// sounding.
        detach: bool,
        /// The S flag: the key's per-note controllers go back to their defaults.
        reset: bool,
    },
}

/// The group, channel and message of a MIDI 2.0 channel voice packet; `None` for other
/// message types and undefined statuses.
pub fn parse(packet: [u32; 2]) -> Option<(u8, u8, Message)> {
    let [word0, word1] = packet;
    if word0 >> 28 != 0x4 {
        return None;
    }
    let group = ((word0 >> 24) & 15) as u8;
    let channel = ((word0 >> 16) & 15) as u8;
    let byte3 = (word0 >> 8) as u8;
    let byte4 = word0 as u8;
    let key = byte3 & 0x7f;
    let message = match (word0 >> 20) & 15 {
        0x0 => Message::RegisteredPerNoteController {
            key,
            index: byte4,
            value: word1,
        },
        0x1 => Message::AssignablePerNoteController {
            key,
            index: byte4,
            value: word1,
        },
        0x2 => Message::RegisteredController {
            bank: key,
            index: byte4 & 0x7f,
            value: word1,
        },
        0x3 => Message::AssignableController {
            bank: key,
            index: byte4 & 0x7f,
            value: word1,
        },
        0x4 => Message::RelativeRegisteredController {
            bank: key,
            index: byte4 & 0x7f,
            delta: word1 as i32,
        },
        0x5 => Message::RelativeAssignableController {
            bank: key,
            index: byte4 & 0x7f,
            delta: word1 as i32,
        },
        0x6 => Message::PerNotePitchBend { key, value: word1 },
        0x8 => Message::NoteOff {
            key,
            velocity: (word1 >> 16) as u16,
            attribute: Attribute::join(byte4, word1 as u16),
        },
        0x9 => Message::NoteOn {
            key,
            velocity: (word1 >> 16) as u16,
            attribute: Attribute::join(byte4, word1 as u16),
        },
        0xa => Message::PolyPressure { key, value: word1 },
        0xb => Message::ControlChange {
            controller: key,
            value: word1,
        },
        0xc => Message::ProgramChange {
            program: (word1 >> 24) as u8 & 0x7f,
            bank: (byte4 & 1 != 0).then_some(((word1 >> 8) as u8 & 0x7f, word1 as u8 & 0x7f)),
        },
        0xd => Message::ChannelPressure { value: word1 },
        0xe => Message::PitchBend { value: word1 },
        0xf => Message::PerNoteManagement {
            key,
            detach: byte4 & 2 != 0,
            reset: byte4 & 1 != 0,
        },
        _ => return None,
    };
    Some((group, channel, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_channel_voice_message_round_trips() {
        let cases: [([u32; 2], Message); 15] = [
            (
                note_on(1, 2, 60, 0xffff, Attribute::pitch(60.5)),
                Message::NoteOn {
                    key: 60,
                    velocity: 0xffff,
                    attribute: Attribute::Pitch7_9(60 * 512 + 256),
                },
            ),
            (
                note_off(1, 2, 60, 0x8000, Attribute::None),
                Message::NoteOff {
                    key: 60,
                    velocity: 0x8000,
                    attribute: Attribute::None,
                },
            ),
            (
                poly_pressure(0, 0, 61, 7),
                Message::PolyPressure { key: 61, value: 7 },
            ),
            (
                control_change(0, 0, 74, u32::MAX),
                Message::ControlChange {
                    controller: 74,
                    value: u32::MAX,
                },
            ),
            (
                program_change(0, 3, 9, Some((1, 2))),
                Message::ProgramChange {
                    program: 9,
                    bank: Some((1, 2)),
                },
            ),
            (
                program_change(0, 3, 9, None),
                Message::ProgramChange {
                    program: 9,
                    bank: None,
                },
            ),
            (
                channel_pressure(0, 0, 5),
                Message::ChannelPressure { value: 5 },
            ),
            (
                pitch_bend(0, 0, 0x8000_0000),
                Message::PitchBend { value: 0x8000_0000 },
            ),
            (
                registered_controller(0, 0, 0, 6, 1 << 25),
                Message::RegisteredController {
                    bank: 0,
                    index: 6,
                    value: 1 << 25,
                },
            ),
            (
                assignable_controller(0, 0, 3, 4, 9),
                Message::AssignableController {
                    bank: 3,
                    index: 4,
                    value: 9,
                },
            ),
            (
                relative_registered_controller(0, 0, 0, 0, -5),
                Message::RelativeRegisteredController {
                    bank: 0,
                    index: 0,
                    delta: -5,
                },
            ),
            (
                relative_assignable_controller(0, 0, 1, 1, 5),
                Message::RelativeAssignableController {
                    bank: 1,
                    index: 1,
                    delta: 5,
                },
            ),
            (
                assignable_per_note_controller(0, 0, 60, 200, 1),
                Message::AssignablePerNoteController {
                    key: 60,
                    index: 200,
                    value: 1,
                },
            ),
            (
                per_note_pitch_bend(0, 0, 60, 0),
                Message::PerNotePitchBend { key: 60, value: 0 },
            ),
            (
                per_note_management(0, 0, 60, true, false),
                Message::PerNoteManagement {
                    key: 60,
                    detach: true,
                    reset: false,
                },
            ),
        ];
        for (packet, message) in cases {
            let (_, _, parsed) = parse(packet).expect("a MIDI 2.0 message");
            assert_eq!(parsed, message, "{packet:08x?}");
        }
        let (group, channel, _) = parse(note_on(1, 2, 60, 1, Attribute::None)).unwrap();
        assert_eq!((group, channel), (1, 2));
        assert_eq!(note_on(0, 0, 60, 0, Attribute::None)[0], 0x4090_3c00);
        assert_eq!(parse([0x2090_3c40, 0]), None, "MIDI 1.0 in UMP");
        assert_eq!(parse([0x4070_0000, 0]), None, "undefined status");
        assert_eq!(
            parse(registered_per_note_controller(0, 0, 60, 7, 3)),
            Some((
                0,
                0,
                Message::RegisteredPerNoteController {
                    key: 60,
                    index: 7,
                    value: 3
                }
            ))
        );
    }

    #[test]
    fn bend_values_keep_the_centre_and_ends() {
        assert_eq!(bend_value(0.0), 0x8000_0000);
        assert_eq!(bend_value(1.0), u32::MAX);
        assert_eq!(bend_value(-1.0), 0);
        assert_eq!(bend_value(f64::NAN), 0x8000_0000);
        assert_eq!(bend_value(5.0), u32::MAX);
        assert!((Attribute::pitch(61.25).pitch_of().unwrap() - 61.25).abs() < 1e-3);
        assert_eq!(Attribute::None.pitch_of(), None);
    }
}
