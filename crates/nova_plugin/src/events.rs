//! One sample-accurate stream of note and MIDI events for the DSP.
//!
//! CLAP note events and MIDI 1.0 messages (which some wrapped formats deliver) become the
//! same [`Event`]s, so instrument code handles one representation.

use nova_plugin_api::{HostNote, InputEvent, MidiEvent};

pub use nova_plugin_api::NoteExpression;

mod midi2;
// Events to a host: the web build has none.
#[cfg(not(target_family = "wasm"))]
mod output;

pub use midi2::{MIDI2_PER_NOTE_BEND_RANGE, from_midi2, from_midi2_attribute};
#[cfg(not(target_family = "wasm"))]
pub(crate) use output::{to_midi1, to_output, to_output_midi2};

/// A note or MIDI event at a sample offset within the current block.
///
/// To start a voice:
///
/// ```
/// use nova_plugin::{Event, EventKind};
///
/// fn voice_for(event: &Event) -> Option<(u8, f32)> {
///     match event.kind {
///         EventKind::NoteOn { key, velocity, .. } => Some((key, velocity)),
///         _ => None,
///     }
/// }
/// assert_eq!(voice_for(&Event::note_on(0, 60, 0.5)), Some((60, 0.5)));
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Event {
    /// The sample offset within the current block.
    pub time: u32,
    /// What happened at `time`.
    pub kind: EventKind,
}

/// What an [`Event`] is. Non-exhaustive, so a new MIDI message doesn't break a match: give
/// it a `_ => {}` arm.
///
/// Fields mean the same in every variant: `key` is a MIDI key (0..=127), `channel` a MIDI
/// channel (0..=15), `note_id` the host's CLAP note ID (-1 when it gives none), and `port`
/// the index of the note port the event arrived on. Controller-like values are normalised
/// (0..=1, or -1..=1 for pitch bend) unless a variant says otherwise.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum EventKind {
    /// A note starts.
    NoteOn {
        /// MIDI key, 0..=127.
        key: u8,
        /// MIDI channel, 0..=15; 0 when the host named none.
        channel: u8,
        /// 0..=1.
        velocity: f32,
        /// CLAP note ID, or -1 when the host doesn't use them.
        note_id: i32,
        /// Index of the note port it arrived on.
        port: i16,
    },
    /// A release. Without a `key` (CLAP allows a wildcard), match voices by `note_id`;
    /// without a `channel`, any channel matches.
    NoteOff {
        /// MIDI key, or `None` when only `note_id` names the note.
        key: Option<u8>,
        /// MIDI channel, or `None` for any.
        channel: Option<u8>,
        /// Release velocity, 0..=1.
        velocity: f32,
        /// CLAP note ID, or -1 when the host gives none (always -1 from MIDI).
        note_id: i32,
        /// Index of the note port it arrived on.
        port: i16,
    },
    /// Release every held note (MIDI CC 123, All Notes Off), keeping release tails.
    AllNotesOff {
        /// MIDI channel, 0..=15, or `None` for all of them.
        channel: Option<u8>,
    },
    /// Stop the voice immediately, without a release.
    Choke {
        /// MIDI key, or `None` for any (MIDI All Sound Off chokes a whole channel).
        key: Option<u8>,
        /// MIDI channel, or `None` for any.
        channel: Option<u8>,
        /// CLAP note ID, or -1 to match by `key` and `channel` alone.
        note_id: i32,
    },
    /// Polyphonic modulation of one voice (CLAP `param_mod` aimed at a note; plugin.toml
    /// `polyphonic = true`). `amount` is in the host's units for the parameter (0..1 of the
    /// range for continuous parameters, steps for stepped ones); turn it into a value with
    /// [`crate::Block::modulated`]. It holds for that voice until the next one for the same
    /// note, or until the note ends.
    ParamMod {
        /// Index into `nova_generated::param_index`.
        param: usize,
        /// CLAP note ID of the voice, or -1 when the host names it by key and channel.
        note_id: i32,
        /// MIDI key, or `None` for any.
        key: Option<u8>,
        /// MIDI channel, or `None` for any.
        channel: Option<u8>,
        /// Offset from the parameter's value, in the host's units.
        amount: f64,
    },
    /// MIDI program change.
    ProgramChange {
        /// MIDI channel, 0..=15.
        channel: u8,
        /// Program number, 0..=127.
        program: u8,
    },
    /// MIDI CC, 0..=1.
    Control {
        /// MIDI channel, 0..=15.
        channel: u8,
        /// Controller number, 0..=127; [`crate::midi::cc`] names the common ones.
        controller: u8,
        /// 0..=1: the 7-bit value over 127, or the 32-bit one from a MIDI 2.0 host.
        value: f32,
    },
    /// -1..=1 of the bend range.
    PitchBend {
        /// MIDI channel, 0..=15.
        channel: u8,
        /// -1..=1, 0 at the centre.
        value: f32,
    },
    /// Channel pressure when `key` is `None`, polyphonic otherwise. 0..=1.
    Pressure {
        /// MIDI channel, 0..=15.
        channel: u8,
        /// The key pressed (polyphonic pressure), or `None` for the whole channel.
        key: Option<u8>,
        /// 0..=1.
        value: f32,
    },
    /// A per-note expression: which one, and its value in that expression's units
    /// (documented on [`NoteExpression`]: semitones for tuning, 0..=4 gain for volume,
    /// 0..=1 otherwise). [`NoteExpressions`](crate::NoteExpressions) keeps them per
    /// voice.
    Expression {
        /// MIDI key, or `None` for any.
        key: Option<u8>,
        /// MIDI channel, or `None` for any.
        channel: Option<u8>,
        /// CLAP note ID, or -1 when the host gives none.
        note_id: i32,
        /// Which expression `value` sets.
        expression: NoteExpression,
        /// In the expression's own units: semitones, 0..=4 gain or 0..=1.
        value: f64,
    },
    /// A MIDI 2.0 registered controller (RPN) with its whole 32-bit value: MPE
    /// configuration and pitch-bend ranges arrive this way from MIDI 2.0 hosts.
    RegisteredParameter {
        /// MIDI channel, 0..=15.
        channel: u8,
        /// RPN MSB (bank) and LSB (index): 0/0 is pitch-bend range, 0/6 MPE configuration.
        bank: u8,
        /// RPN LSB, 0..=127.
        index: u8,
        /// The 32-bit value; its top 14 bits are the MIDI 1.0 data-entry MSB and LSB.
        value: u32,
    },
    /// A MIDI system message, as the bytes arrived: clock (`F8`), start (`FA`), continue
    /// (`FB`), stop (`FC`), song position (`F2 lsb msb`), MTC quarter frame (`F1 data`),
    /// song select (`F3 song`), tune request (`F6`), active sensing (`FE`), reset (`FF`).
    /// CLAP and AU deliver these; VST3 has no MIDI system messages. Sending one passes it
    /// out unchanged.
    MidiSystem {
        /// Status byte, then two data bytes (7 bits each); a shorter message ignores the rest.
        data: [u8; 3],
    },
    /// A MIDI 2.0 assignable controller (NRPN) with its whole 32-bit value.
    AssignableParameter {
        /// MIDI channel, 0..=15.
        channel: u8,
        /// NRPN MSB (bank) and LSB (index).
        bank: u8,
        /// NRPN LSB, 0..=127.
        index: u8,
        /// The 32-bit value, in the receiver's own meaning.
        value: u32,
    },
    /// A MIDI 2.0 relative registered (`registered`) or assignable controller: add
    /// `delta` to the parameter's current value. No MIDI 1.0 form: sent only to MIDI 2.0
    /// hosts.
    RelativeParameter {
        /// MIDI channel, 0..=15.
        channel: u8,
        /// `true` for a registered controller (RPN), `false` for an assignable one (NRPN).
        registered: bool,
        /// RPN or NRPN MSB, 0..=127.
        bank: u8,
        /// RPN or NRPN LSB, 0..=127.
        index: u8,
        /// Signed amount to add, on the 32-bit scale of the absolute value.
        delta: i32,
    },
    /// A MIDI 2.0 per-note controller with no CLAP expression of its own: assignable ones
    /// (`registered` false, the receiver's own meaning) and registered ones other than
    /// volume, pan, expression and brightness (which arrive as [`EventKind::Expression`]).
    /// 32-bit `value`. Sent only to MIDI 2.0 hosts.
    PerNoteController {
        /// MIDI key, 0..=127.
        key: u8,
        /// MIDI channel, 0..=15.
        channel: u8,
        /// `true` for a registered per-note controller, `false` for an assignable one.
        registered: bool,
        /// Controller number, 0..=255.
        index: u8,
        /// 0 to `u32::MAX`.
        value: u32,
    },
    /// A MIDI 2.0 note-on's attribute other than pitch 7.9 (which arrives as a
    /// [`EventKind::Expression`] tuning right after the note): `kind` 1 manufacturer-specific,
    /// 2 profile-specific, others as the specification adds them; 16-bit `value`. Follows
    /// its note on at the same time. Not sent back out.
    NoteAttribute {
        /// MIDI key, 0..=127.
        key: u8,
        /// MIDI channel, 0..=15.
        channel: u8,
        /// Attribute type, 1..=255; 3 (pitch 7.9) never arrives here.
        kind: u8,
        /// The attribute's 16 bits; `kind` gives their meaning.
        value: u16,
    },
    /// MIDI 2.0 per-note management: `detach` the per-note controllers from earlier notes
    /// on this key, `reset` them to their defaults. Sent only to MIDI 2.0 hosts.
    PerNoteManagement {
        /// MIDI key, 0..=127.
        key: u8,
        /// MIDI channel, 0..=15.
        channel: u8,
        /// Earlier notes on the key stop following its per-note controllers.
        detach: bool,
        /// The key's per-note controllers return to their defaults.
        reset: bool,
    },
}

impl Event {
    /// A note on at `time` (channel 0, no note ID): `Event::note_on(0, 60, 0.8)`.
    pub fn note_on(time: u32, key: u8, velocity: f32) -> Self {
        Self {
            time,
            kind: EventKind::NoteOn {
                key,
                channel: 0,
                velocity,
                note_id: -1,
                port: 0,
            },
        }
    }

    /// A note off at `time` (channel 0, no note ID).
    pub fn note_off(time: u32, key: u8) -> Self {
        Self {
            time,
            kind: EventKind::NoteOff {
                key: Some(key),
                channel: Some(0),
                velocity: 0.0,
                note_id: -1,
                port: 0,
            },
        }
    }

    /// A MIDI controller (`value` 0..=1) on channel 0.
    pub fn cc(time: u32, controller: u8, value: f32) -> Self {
        Self {
            time,
            kind: EventKind::Control {
                channel: 0,
                controller,
                value,
            },
        }
    }

    /// The event moved by `offset` samples (clamped at 0 and `u32::MAX`).
    pub fn with_time_offset(self, offset: i64) -> Self {
        let time = (i64::from(self.time) + offset).clamp(0, i64::from(u32::MAX)) as u32;
        Self { time, ..self }
    }
}

fn key(value: i16) -> Option<u8> {
    (0..=127).contains(&value).then_some(value as u8)
}

fn channel(value: i16) -> Option<u8> {
    (0..=15).contains(&value).then_some(value as u8)
}

/// A note-on, unless its key is out of range or its velocity isn't a number: a NaN would
/// become the voice's gain, and from there the whole block's output.
fn note_on(note: &HostNote) -> Option<Event> {
    if !note.velocity.is_finite() {
        return None;
    }
    Some(Event {
        time: note.time,
        kind: EventKind::NoteOn {
            key: key(note.key)?,
            channel: channel(note.channel).unwrap_or(0),
            velocity: note.velocity.clamp(0.0, 1.0) as f32,
            note_id: note.note_id,
            port: note.port_index,
        },
    })
}

/// A release velocity in 0..=1. One that isn't a number becomes 0: the release itself
/// must still arrive, or the note sticks.
fn release_velocity(velocity: f64) -> f32 {
    if velocity.is_finite() {
        velocity.clamp(0.0, 1.0) as f32
    } else {
        0.0
    }
}

fn note_off(note: &HostNote) -> Option<Event> {
    let key = key(note.key);
    // Without a key, the note ID is the only way to find the voice.
    if key.is_none() && note.note_id < 0 {
        return None;
    }
    Some(Event {
        time: note.time,
        kind: EventKind::NoteOff {
            key,
            channel: channel(note.channel),
            velocity: release_velocity(note.velocity),
            note_id: note.note_id,
            port: note.port_index,
        },
    })
}

/// Converts one MIDI 1.0 channel message.
pub fn from_midi(event: &MidiEvent) -> Option<Event> {
    let [status, data1, data2] = event.data;
    let channel = status & 0x0f;
    let time = event.time;
    let port = event.port_index as i16;
    let d1 = data1 & 0x7f;
    let d2 = data2 & 0x7f;
    match status & 0xf0 {
        // A note-on with velocity 0 is a note-off.
        0x90 if d2 > 0 => Some(Event {
            time,
            kind: EventKind::NoteOn {
                key: d1,
                channel,
                velocity: d2 as f32 / 127.0,
                note_id: -1,
                port,
            },
        }),
        0x80 | 0x90 => Some(Event {
            time,
            kind: EventKind::NoteOff {
                key: Some(d1),
                channel: Some(channel),
                velocity: d2 as f32 / 127.0,
                note_id: -1,
                port,
            },
        }),
        0xa0 => Some(Event {
            time,
            kind: EventKind::Pressure {
                channel,
                key: Some(d1),
                value: d2 as f32 / 127.0,
            },
        }),
        0xb0 => match d1 {
            // All Sound Off cuts immediately; All Notes Off releases, keeping tails (hosts
            // send it on stop and at loop points).
            120 => Some(Event {
                time,
                kind: EventKind::Choke {
                    key: None,
                    channel: Some(channel),
                    note_id: -1,
                },
            }),
            123 => Some(Event {
                time,
                kind: EventKind::AllNotesOff {
                    channel: Some(channel),
                },
            }),
            controller => Some(Event {
                time,
                kind: EventKind::Control {
                    channel,
                    controller,
                    value: d2 as f32 / 127.0,
                },
            }),
        },
        0xc0 => Some(Event {
            time,
            kind: EventKind::ProgramChange {
                channel,
                program: d1,
            },
        }),
        0xd0 => Some(Event {
            time,
            kind: EventKind::Pressure {
                channel,
                key: None,
                value: d1 as f32 / 127.0,
            },
        }),
        0xe0 => {
            let raw = ((d2 as i32) << 7) | d1 as i32;
            Some(Event {
                time,
                kind: EventKind::PitchBend {
                    channel,
                    value: ((raw - 8192) as f32 / 8192.0).clamp(-1.0, 1.0),
                },
            })
        }
        // System common and real-time (not SysEx, which arrives as its own event).
        0xf0 if status != 0xf0 && status != 0xf7 => Some(Event {
            time,
            kind: EventKind::MidiSystem {
                data: [status, d1, d2],
            },
        }),
        _ => None,
    }
}

/// `[audio-thread]` Updates the `notes` signal state for one event at `position` (samples
/// since activation, already including the event's time).
pub(crate) fn record_note_state(notes: &nova_signal::NoteState, note: &Event, position: u64) {
    match note.kind {
        EventKind::NoteOn {
            key,
            channel,
            velocity,
            note_id,
            ..
        } => notes.note_on(key, channel, note_id, velocity, position),
        EventKind::NoteOff { key: Some(key), .. } | EventKind::Choke { key: Some(key), .. } => {
            notes.note_off(key, position)
        }
        EventKind::NoteOff {
            key: None, note_id, ..
        }
        | EventKind::Choke {
            key: None,
            channel: None,
            note_id,
        } if note_id >= 0 => notes.note_off_by_id(note_id, position),
        EventKind::Choke {
            key: None,
            channel: Some(channel),
            ..
        }
        | EventKind::AllNotesOff {
            channel: Some(channel),
        } => notes.channel_off(channel, position),
        EventKind::Choke {
            key: None,
            channel: None,
            ..
        }
        | EventKind::AllNotesOff { channel: None } => notes.all_off(position),
        _ => {}
    }
}

/// A second event some input events carry ([`from_midi2_attribute`]).
#[cfg(not(target_family = "wasm"))]
pub(crate) fn follow_up(event: &InputEvent<'_>) -> Option<Event> {
    match event {
        InputEvent::Midi2(midi) => from_midi2_attribute(midi),
        _ => None,
    }
}

/// Converts an adapter input event, if it's a note or MIDI event.
pub fn from_input(event: &InputEvent<'_>) -> Option<Event> {
    match event {
        InputEvent::NoteOn(note) => note_on(note),
        InputEvent::NoteOff(note) => note_off(note),
        InputEvent::NoteChoke(note) => Some(Event {
            time: note.time,
            kind: EventKind::Choke {
                key: key(note.key),
                channel: channel(note.channel),
                note_id: note.note_id,
            },
        }),
        InputEvent::Midi(midi) => from_midi(midi),
        InputEvent::Midi2(midi) => from_midi2(midi),
        // A value that isn't a number says nothing about the note: the voice keeps the
        // expression it has.
        InputEvent::NoteExpression(expression) if expression.value.is_finite() => Some(Event {
            time: expression.time,
            kind: EventKind::Expression {
                key: key(expression.key),
                channel: channel(expression.channel),
                note_id: expression.note_id,
                expression: expression.expression,
                value: expression.value,
            },
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
