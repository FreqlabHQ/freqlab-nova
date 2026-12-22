/// An input event for [`ClapTestHost::process`](crate::ClapTestHost::process). Times are
/// samples into the block.
#[derive(Debug, Clone, Copy)]
pub enum TestEvent {
    /// A parameter value change, for every port, channel, key and note.
    Param {
        /// Samples into the block.
        time: u32,
        /// The CLAP parameter ID.
        param_id: u32,
        /// The new value, in the parameter's own (plain) range.
        value: f64,
    },
    /// A CLAP note-on on port 0, channel 0.
    NoteOn {
        /// Samples into the block.
        time: u32,
        /// The MIDI key, 0..=127.
        key: i16,
        /// CLAP velocity, 0 to 1.
        velocity: f64,
        /// The note ID, or -1 for none.
        note_id: i32,
    },
    /// A CLAP note-off on port 0, channel 0, with velocity 0. `key` -1 is CLAP's wildcard
    /// (match by `note_id`).
    NoteOff {
        /// Samples into the block.
        time: u32,
        /// The MIDI key, or -1 for any.
        key: i16,
        /// The note ID, or -1 for any.
        note_id: i32,
    },
    /// A MIDI 1.0 message on port 0.
    Midi {
        /// Samples into the block.
        time: u32,
        /// The status byte and two data bytes.
        data: [u8; 3],
    },
    /// A MIDI SysEx message on port 0.
    SysEx {
        /// Samples into the block.
        time: u32,
        /// The whole message, `0xF0` to `0xF7`.
        data: &'static [u8],
    },
    /// A MIDI 2.0 Universal MIDI Packet (CLAP_EVENT_MIDI2; words a message doesn't use
    /// are 0) on port 0. Offer the MIDI 2.0 dialect with
    /// [`ClapTestHost::set_note_dialects`](crate::ClapTestHost::set_note_dialects) first.
    Midi2 {
        /// Samples into the block.
        time: u32,
        /// The packet's four 32-bit words.
        data: [u32; 4],
    },
    /// CLAP param_mod. `note_id` and `key` -1 for mono modulation.
    ParamMod {
        /// Samples into the block.
        time: u32,
        /// The CLAP parameter ID.
        param_id: u32,
        /// The modulation offset, in the parameter's own (plain) range.
        amount: f64,
        /// The voice's note ID, or -1.
        note_id: i32,
        /// The voice's key, or -1.
        key: i16,
    },
    /// CLAP note expression (`expression` is a `CLAP_NOTE_EXPRESSION_*` ID). `note_id`
    /// or `key` -1 as wildcards.
    NoteExpression {
        /// Samples into the block.
        time: u32,
        /// The `CLAP_NOTE_EXPRESSION_*` ID.
        expression: i32,
        /// The note ID, or -1 for any.
        note_id: i32,
        /// The key, or -1 for any (which also makes the channel a wildcard).
        key: i16,
        /// The expression's value, in CLAP's range for that expression.
        value: f64,
    },
}

impl TestEvent {
    /// A [`NoteOn`](Self::NoteOn).
    pub fn note_on(time: u32, key: i16, velocity: f64, note_id: i32) -> Self {
        Self::NoteOn {
            time,
            key,
            velocity,
            note_id,
        }
    }

    /// A [`NoteOff`](Self::NoteOff).
    pub fn note_off(time: u32, key: i16, note_id: i32) -> Self {
        Self::NoteOff { time, key, note_id }
    }

    /// A [`Param`](Self::Param) value change.
    pub fn param(time: u32, param_id: u32, value: f64) -> Self {
        Self::Param {
            time,
            param_id,
            value,
        }
    }

    pub(super) fn time(&self) -> u32 {
        match *self {
            Self::Param { time, .. }
            | Self::NoteOn { time, .. }
            | Self::NoteOff { time, .. }
            | Self::Midi { time, .. }
            | Self::SysEx { time, .. }
            | Self::Midi2 { time, .. }
            | Self::ParamMod { time, .. }
            | Self::NoteExpression { time, .. } => time,
        }
    }
}
