//! MIDI 2.0 input: Universal MIDI Packets (CLAP's MIDI2 dialect) to [`Event`]s, keeping
//! their resolution, and note-on attributes.

use nova_plugin_api::{Midi2Event, MidiEvent, NoteExpression};

use super::{Event, EventKind, from_midi};

/// The per-note pitch-bend range MIDI 2.0 assumes before a controller sets one (semitones).
pub const MIDI2_PER_NOTE_BEND_RANGE: f64 = 48.0;

/// Converts one MIDI 2.0 Universal MIDI Packet (CLAP's MIDI2 dialect). MIDI 1.0 messages in
/// UMP (message type 2) go through [`from_midi`]; MIDI 2.0 channel voice messages (type 4)
/// keep their resolution: 16-bit velocity, 32-bit controllers, pressure and pitch bend.
/// Per-note pitch bend becomes a CLAP tuning expression (±48 semitones), and the registered
/// per-note controllers for volume (7), pan (10), expression (11), brightness (74) and
/// vibrato depth (77, sound controller 8) become the matching CLAP expressions, so `NoteExpressions` handles them like the rest.
/// Other per-note controllers, assignable and relative controllers and per-note
/// management arrive as their own events. A note-on's attribute comes separately
/// ([`from_midi2_attribute`]; the runtime delivers it right after the note). Anything else
/// (utility, system, SysEx, flex data) is ignored.
pub fn from_midi2(event: &Midi2Event) -> Option<Event> {
    let [word0, word1, ..] = event.data;
    let time = event.time;
    let port = event.port_index as i16;
    match word0 >> 28 {
        0x2 => from_midi(&MidiEvent {
            time,
            port_index: event.port_index,
            data: [
                (word0 >> 16) as u8,
                (word0 >> 8) as u8 & 0x7f,
                word0 as u8 & 0x7f,
            ],
        }),
        0x4 => {
            let status = (word0 >> 20) & 0xf;
            let channel = ((word0 >> 16) & 0xf) as u8;
            let key = ((word0 >> 8) & 0x7f) as u8;
            let unit = |value: u32| (value as f64 / u32::MAX as f64) as f32;
            let velocity = ((word1 >> 16) as f32) / 65_535.0;
            // Pitch bends are unsigned 32-bit, centred on 0x8000_0000.
            let centred = (word1 as f64 - 2_147_483_648.0) / 2_147_483_648.0;
            match status {
                // In MIDI 2.0 a velocity of 0 is a quiet note, not a release.
                0x9 => Some(Event {
                    time,
                    kind: EventKind::NoteOn {
                        key,
                        channel,
                        velocity,
                        note_id: -1,
                        port,
                    },
                }),
                0x8 => Some(Event {
                    time,
                    kind: EventKind::NoteOff {
                        key: Some(key),
                        channel: Some(channel),
                        velocity,
                        note_id: -1,
                        port,
                    },
                }),
                0xa => Some(Event {
                    time,
                    kind: EventKind::Pressure {
                        channel,
                        key: Some(key),
                        value: unit(word1),
                    },
                }),
                0xb => Some(Event {
                    time,
                    kind: EventKind::Control {
                        channel,
                        controller: key,
                        value: unit(word1),
                    },
                }),
                0xc => Some(Event {
                    time,
                    kind: EventKind::ProgramChange {
                        channel,
                        program: (word1 >> 24) as u8 & 0x7f,
                    },
                }),
                0xd => Some(Event {
                    time,
                    kind: EventKind::Pressure {
                        channel,
                        key: None,
                        value: unit(word1),
                    },
                }),
                0xe => Some(Event {
                    time,
                    kind: EventKind::PitchBend {
                        channel,
                        value: centred as f32,
                    },
                }),
                // Registered controller: bank and index in word 0, the whole value in word 1.
                0x2 => Some(Event {
                    time,
                    kind: EventKind::RegisteredParameter {
                        channel,
                        bank: key,
                        index: (word0 & 0x7f) as u8,
                        value: word1,
                    },
                }),
                0x3 => Some(Event {
                    time,
                    kind: EventKind::AssignableParameter {
                        channel,
                        bank: key,
                        index: (word0 & 0x7f) as u8,
                        value: word1,
                    },
                }),
                0x4 | 0x5 => Some(Event {
                    time,
                    kind: EventKind::RelativeParameter {
                        channel,
                        registered: status == 0x4,
                        bank: key,
                        index: (word0 & 0x7f) as u8,
                        delta: word1 as i32,
                    },
                }),
                0x1 => Some(Event {
                    time,
                    kind: EventKind::PerNoteController {
                        key,
                        channel,
                        registered: false,
                        index: word0 as u8,
                        value: word1,
                    },
                }),
                0xf => Some(Event {
                    time,
                    kind: EventKind::PerNoteManagement {
                        key,
                        channel,
                        detach: word0 & 2 != 0,
                        reset: word0 & 1 != 0,
                    },
                }),
                0x6 => Some(Event {
                    time,
                    kind: EventKind::Expression {
                        key: Some(key),
                        channel: Some(channel),
                        note_id: -1,
                        expression: NoteExpression::Tuning,
                        value: centred * MIDI2_PER_NOTE_BEND_RANGE,
                    },
                }),
                0x0 => {
                    let expression = match word0 & 0xff {
                        7 => NoteExpression::Volume,
                        10 => NoteExpression::Pan,
                        11 => NoteExpression::Expression,
                        74 => NoteExpression::Brightness,
                        77 => NoteExpression::Vibrato,
                        index => {
                            return Some(Event {
                                time,
                                kind: EventKind::PerNoteController {
                                    key,
                                    channel,
                                    registered: true,
                                    index: index as u8,
                                    value: word1,
                                },
                            });
                        }
                    };
                    Some(Event {
                        time,
                        kind: EventKind::Expression {
                            key: Some(key),
                            channel: Some(channel),
                            note_id: -1,
                            expression,
                            value: unit(word1) as f64,
                        },
                    })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// What a MIDI 2.0 note-on's attribute adds after the note [`from_midi2`] gives: pitch
/// 7.9 as a tuning expression for that note (the attribute's pitch minus the key, in
/// semitones), any other attribute as a [`EventKind::NoteAttribute`]. `None` for other
/// messages and notes without an attribute.
pub fn from_midi2_attribute(event: &Midi2Event) -> Option<Event> {
    let [word0, word1, ..] = event.data;
    // A MIDI 2.0 note on (type 4, status 9) with an attribute type.
    if word0 >> 28 != 0x4 || (word0 >> 20) & 0xf != 0x9 || word0 & 0xff == 0 {
        return None;
    }
    let key = ((word0 >> 8) & 0x7f) as u8;
    let channel = ((word0 >> 16) & 0xf) as u8;
    let kind = (word0 & 0xff) as u8;
    let value = word1 as u16;
    Some(match kind {
        3 => Event {
            time: event.time,
            kind: EventKind::Expression {
                key: Some(key),
                channel: Some(channel),
                note_id: -1,
                expression: NoteExpression::Tuning,
                value: f64::from(value) / 512.0 - f64::from(key),
            },
        },
        kind => Event {
            time: event.time,
            kind: EventKind::NoteAttribute {
                key,
                channel,
                kind,
                value,
            },
        },
    })
}
