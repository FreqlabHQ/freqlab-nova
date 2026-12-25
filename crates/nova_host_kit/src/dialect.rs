//! Notes in whatever dialect the host sends, translated to the dialects a hosted plugin
//! takes.
//!
//! A hosting plugin accepts everything its own host can send: CLAP notes and note
//! expressions (and so MPE-style per-note control), MIDI 1.0, MIDI 2.0. A hosted CLAP build
//! may take only some of these, and that changes between builds of a plugin under
//! development. [`DialectAdapter`] sits in front of the plugin and converts each event to a
//! dialect it takes, preferring the event's own:
//!
//! | From | To CLAP notes | To MIDI 1.0 | To MIDI 2.0 |
//! | --- | --- | --- | --- |
//! | CLAP note on/off/choke | as is | note on/off | via MIDI 1.0 |
//! | CLAP expression | as is | tuning → pitch bend (±48 semitones for a plugin that takes MPE, its default for per-note channels; ±2 otherwise), pressure → poly pressure, brightness → CC 74, volume → CC 7, pan → CC 10, expression → CC 11, vibrato → CC 1 | via MIDI 1.0 |
//! | MIDI 1.0 | note on/off, poly and channel pressure, pitch bend (±2 semitones) and those CCs as expressions | as is | the UMP default translation |
//! | MIDI 2.0 | via MIDI 1.0 | the UMP default translation | as is |
//!
//! What has no form in any dialect the plugin takes (a CC other than those, for a plugin
//! that takes only CLAP notes) is dropped. Plugins whose dialects aren't known (formats
//! other than CLAP translate in their own hosting code) get everything as is.

use nova_graph::{Event, EventBuffer, EventKind, Expression, Node, NodeLayout, NoteTarget};
use nova_midi::message::{
    channel_pressure, control_change, note_off, note_off_unit, note_on_unit, pitch_bend,
    pitch_bend_value, poly_pressure, unit_from_7bit, unit_to_7bit,
};
use nova_midi::ump::translate::{Midi1ToMidi2, midi2_to_midi1_messages};

/// `CLAP_NOTE_DIALECT_CLAP`.
pub const CLAP: u32 = 1 << 0;
/// `CLAP_NOTE_DIALECT_MIDI`.
pub const MIDI: u32 = 1 << 1;
/// `CLAP_NOTE_DIALECT_MIDI_MPE`: MIDI 1.0 with per-note channels.
pub const MIDI_MPE: u32 = 1 << 2;
/// `CLAP_NOTE_DIALECT_MIDI2`.
pub const MIDI2: u32 = 1 << 3;

/// Pitch-bend range of a plugin that takes MPE: its default for per-note channels.
const MPE_BEND_SEMITONES: f64 = 48.0;
/// Pitch-bend range of plain MIDI, in both directions (the General MIDI default).
const BEND_SEMITONES: f64 = 2.0;

/// Whether a plugin taking `dialects` needs an adapter in front of it: it takes some, but
/// not every one.
pub fn needs_adapter(dialects: u32) -> bool {
    let takes_midi = dialects & (MIDI | MIDI_MPE) != 0;
    dialects != 0 && !(dialects & CLAP != 0 && takes_midi && dialects & MIDI2 != 0)
}

/// The graph node translating events for a plugin that takes `dialects`. Real-time safe.
#[derive(Debug)]
pub struct DialectAdapter {
    dialects: u32,
    to_midi2: Midi1ToMidi2,
}

impl DialectAdapter {
    /// An adapter for a plugin taking `dialects` (`CLAP_NOTE_DIALECT_*` bits).
    pub fn new(dialects: u32) -> Self {
        Self {
            dialects,
            to_midi2: Midi1ToMidi2::new(0),
        }
    }

    fn takes(&self, dialect: u32) -> bool {
        self.dialects & dialect != 0
    }

    fn takes_midi(&self) -> bool {
        self.takes(MIDI | MIDI_MPE)
    }

    /// The pitch-bend range the plugin reads a bend with.
    fn bend_semitones(&self) -> f64 {
        if self.takes(MIDI_MPE) {
            MPE_BEND_SEMITONES
        } else {
            BEND_SEMITONES
        }
    }

    /// Adds `event` (from `from`) to `out` in a dialect the plugin takes.
    pub fn translate(&mut self, from: &EventBuffer, event: &Event, out: &mut EventBuffer) {
        let time = event.time;
        match event.kind {
            EventKind::NoteOn { .. }
            | EventKind::NoteOff { .. }
            | EventKind::NoteChoke { .. }
            | EventKind::NoteEnd { .. }
            | EventKind::NoteExpression { .. }
                if !self.takes(CLAP) =>
            {
                let range = self.bend_semitones();
                for (port, bytes) in note_to_midi(&event.kind, range).into_iter().flatten() {
                    self.midi1(time, port, bytes, out);
                }
            }
            EventKind::Midi { port, data } if !self.takes_midi() => {
                self.midi1(time, port, data, out);
            }
            EventKind::Midi2 { port, data } if !self.takes(MIDI2) => {
                ump_to_midi1([data[0], data[1]], |bytes| {
                    self.midi1(time, port, bytes, out)
                });
            }
            EventKind::SysEx { .. } if !self.takes_midi() => {}
            _ => {
                out.push_from(from, event, time);
            }
        }
    }

    /// A MIDI 1.0 message, as is or in the plugin's other dialects.
    fn midi1(&mut self, time: u32, port: u16, bytes: [u8; 3], out: &mut EventBuffer) {
        if self.takes_midi() {
            out.push(Event {
                time,
                kind: EventKind::Midi { port, data: bytes },
            });
        } else if self.takes(MIDI2) {
            self.to_midi2.translate(bytes, |[word0, word1]| {
                out.push(Event {
                    time,
                    kind: EventKind::Midi2 {
                        port,
                        data: [word0, word1, 0, 0],
                    },
                });
            });
        } else if self.takes(CLAP)
            && let Some(kind) = midi_to_note(port, bytes)
        {
            out.push(Event { time, kind });
        }
    }
}

impl Node for DialectAdapter {
    fn layout(&self) -> NodeLayout {
        NodeLayout {
            audio_inputs: 0,
            audio_outputs: 0,
            event_input: true,
            event_output: true,
        }
    }

    fn name(&self) -> &str {
        "note dialects"
    }

    fn process(&mut self, context: &mut nova_graph::ProcessContext<'_>) {
        let (events_in, events_out) = context.events();
        for event in events_in.iter() {
            self.translate(events_in, event, events_out);
        }
    }
}

fn channel(note: &NoteTarget) -> u8 {
    note.channel.clamp(0, 15) as u8
}

fn port(note: &NoteTarget) -> u16 {
    note.port.max(0) as u16
}

/// The controllers expressions travel as in MIDI 1.0, both ways. Tuning and pressure have
/// messages of their own (pitch bend, aftertouch). Pan is -1..1 as an expression.
const EXPRESSION_CONTROLLERS: [(Expression, u8); 5] = [
    (Expression::Brightness, 74),
    (Expression::Volume, 7),
    (Expression::Pan, 10),
    (Expression::Expression, 11),
    (Expression::Vibrato, 1),
];

/// A CLAP note event as MIDI 1.0 messages (at most two: none for a note end, which is
/// the plugin's to send, or for a note without a key). Tuning becomes pitch bend over
/// ±`bend_semitones`.
fn note_to_midi(kind: &EventKind, bend_semitones: f64) -> [Option<(u16, [u8; 3])>; 2] {
    let mut out = [None, None];
    let key = |note: &NoteTarget| u8::try_from(note.key).ok().filter(|k| *k < 128);
    match *kind {
        EventKind::NoteOn { note, velocity } => {
            if let Some(key) = key(&note) {
                out[0] = Some((port(&note), note_on_unit(channel(&note), key, velocity)));
            }
        }
        EventKind::NoteOff { note, velocity } => {
            if let Some(key) = key(&note) {
                out[0] = Some((port(&note), note_off_unit(channel(&note), key, velocity)));
            }
        }
        EventKind::NoteChoke { note } => {
            if let Some(key) = key(&note) {
                out[0] = Some((port(&note), note_off(channel(&note), key, 0)));
            }
        }
        EventKind::NoteExpression {
            expression,
            note,
            value,
        } => {
            let (port, channel) = (port(&note), channel(&note));
            out[0] = match expression {
                Expression::Tuning => {
                    let bend = 8192.0 + value / bend_semitones * 8192.0;
                    Some(pitch_bend(channel, bend.round().clamp(0.0, 16383.0) as u16))
                }
                Expression::Pressure => Some(match key(&note) {
                    Some(key) => poly_pressure(channel, key, unit_to_7bit(value)),
                    None => channel_pressure(channel, unit_to_7bit(value)),
                }),
                Expression::Brightness
                | Expression::Volume
                | Expression::Pan
                | Expression::Expression
                | Expression::Vibrato => EXPRESSION_CONTROLLERS
                    .iter()
                    .find(|&&(controlled, _)| controlled == expression)
                    .map(|&(_, number)| {
                        let unit = if expression == Expression::Pan {
                            (value + 1.0) / 2.0
                        } else {
                            value
                        };
                        control_change(channel, number, unit_to_7bit(unit))
                    }),
            }
            .map(|bytes| (port, bytes));
        }
        _ => {}
    }
    out
}

/// A MIDI 1.0 message as a CLAP note event, when one says the same.
fn midi_to_note(port: u16, [status, data1, data2]: [u8; 3]) -> Option<EventKind> {
    let target = |key: i16| NoteTarget {
        port: port.min(i16::MAX as u16) as i16,
        channel: i16::from(status & 15),
        key,
        note_id: -1,
    };
    let expression = |expression, key, value| EventKind::NoteExpression {
        expression,
        note: target(key),
        value,
    };
    Some(match status >> 4 {
        0x9 if data2 > 0 => EventKind::NoteOn {
            note: target(i16::from(data1 & 0x7f)),
            velocity: unit_from_7bit(data2),
        },
        0x8 | 0x9 => EventKind::NoteOff {
            note: target(i16::from(data1 & 0x7f)),
            velocity: unit_from_7bit(data2),
        },
        0xa => expression(
            Expression::Pressure,
            i16::from(data1 & 0x7f),
            unit_from_7bit(data2),
        ),
        0xd => expression(Expression::Pressure, -1, unit_from_7bit(data1)),
        0xe => {
            let bend = i32::from(pitch_bend_value([status, data1, data2]));
            let semitones = f64::from(bend - 8192) / 8192.0 * BEND_SEMITONES;
            expression(Expression::Tuning, -1, semitones)
        }
        0xb => {
            let (expression_for, _) = EXPRESSION_CONTROLLERS
                .iter()
                .copied()
                .find(|&(_, number)| number == data1)?;
            let value = if expression_for == Expression::Pan {
                unit_from_7bit(data2) * 2.0 - 1.0
            } else {
                unit_from_7bit(data2)
            };
            expression(expression_for, -1, value)
        }
        _ => return None,
    })
}

/// A UMP's MIDI 1.0 messages: a MIDI 1.0 channel voice packet as it is, a MIDI 2.0 one by
/// the default translation; other packets have none.
fn ump_to_midi1(packet: [u32; 2], mut emit: impl FnMut([u8; 3])) {
    match packet[0] >> 28 {
        0x2 => {
            let word = packet[0];
            emit([
                (word >> 16) as u8,
                (word >> 8) as u8 & 0x7f,
                word as u8 & 0x7f,
            ]);
        }
        0x4 => midi2_to_midi1_messages(packet, emit),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translated(dialects: u32, events: &[EventKind]) -> Vec<EventKind> {
        let mut from = EventBuffer::default();
        for kind in events {
            from.push(Event {
                time: 3,
                kind: *kind,
            });
        }
        let mut out = EventBuffer::default();
        let mut adapter = DialectAdapter::new(dialects);
        nova_alloc_check::assert_no_alloc(|| {
            for event in from.iter() {
                adapter.translate(&from, event, &mut out);
            }
        });
        assert!(out.iter().all(|e| e.time == 3), "times kept");
        out.iter().map(|e| e.kind).collect()
    }

    fn note_on(key: i16, channel: i16) -> EventKind {
        EventKind::NoteOn {
            note: NoteTarget {
                port: 0,
                channel,
                key,
                note_id: 7,
            },
            velocity: 1.0,
        }
    }

    #[test]
    fn only_plugins_missing_a_dialect_get_an_adapter() {
        assert!(!needs_adapter(0), "unknown: as is");
        assert!(!needs_adapter(CLAP | MIDI | MIDI2));
        assert!(needs_adapter(CLAP));
        assert!(needs_adapter(MIDI | MIDI2));
        assert!(needs_adapter(CLAP | MIDI_MPE));
    }

    #[test]
    fn clap_notes_and_expressions_become_midi_for_a_midi_plugin() {
        let tuning = EventKind::NoteExpression {
            expression: Expression::Tuning,
            note: NoteTarget {
                port: 0,
                channel: 2,
                key: 60,
                note_id: 7,
            },
            value: 1.0,
        };
        let pressure = EventKind::NoteExpression {
            expression: Expression::Pressure,
            note: NoteTarget::key(60),
            value: 1.0,
        };
        let off = EventKind::NoteOff {
            note: NoteTarget::key(60),
            velocity: 0.0,
        };
        assert_eq!(
            translated(MIDI, &[note_on(60, 2), tuning, pressure, off]),
            [
                EventKind::Midi {
                    port: 0,
                    data: [0x92, 60, 127]
                },
                // Half of the ±2 semitone range up.
                EventKind::Midi {
                    port: 0,
                    data: [0xe2, 0, 96]
                },
                EventKind::Midi {
                    port: 0,
                    data: [0xa0, 60, 127]
                },
                EventKind::Midi {
                    port: 0,
                    data: [0x80, 60, 0]
                },
            ]
        );
    }

    #[test]
    fn controller_expressions_go_out_and_come_back_as_themselves() {
        for (expression, number, value, byte) in [
            (Expression::Brightness, 74, 1.0, 127),
            (Expression::Volume, 7, 0.0, 0),
            (Expression::Pan, 10, -1.0, 0),
            (Expression::Pan, 10, 1.0, 127),
            (Expression::Expression, 11, 1.0, 127),
            (Expression::Vibrato, 1, 0.0, 0),
        ] {
            let note = EventKind::NoteExpression {
                expression,
                note: NoteTarget::key(60),
                value,
            };
            let [Some((0, midi)), None] = note_to_midi(&note, BEND_SEMITONES) else {
                panic!("{expression:?}: not one message");
            };
            assert_eq!(midi, [0xb0, number, byte], "{expression:?}");
            let Some(EventKind::NoteExpression {
                expression: back,
                value: back_value,
                ..
            }) = midi_to_note(0, midi)
            else {
                panic!("{expression:?}: not an expression");
            };
            assert_eq!((back, back_value), (expression, value));
        }
    }

    #[test]
    fn tuning_becomes_pitch_bend_at_the_range_the_plugin_reads_it_with() {
        let octave = EventKind::NoteExpression {
            expression: Expression::Tuning,
            note: NoteTarget::key(60),
            value: 12.0,
        };
        let bend = |dialects| match translated(dialects, &[octave])[..] {
            [EventKind::Midi { data, .. }] => u16::from(data[1]) | u16::from(data[2]) << 7,
            ref other => panic!("expected one pitch bend, got {other:?}"),
        };
        // A quarter of MPE's ±48 semitones up.
        assert_eq!(bend(MIDI_MPE), 8192 + 2048);
        assert_eq!(bend(MIDI | MIDI_MPE), 8192 + 2048);
        // Past plain MIDI's ±2: as far up as a bend goes.
        assert_eq!(bend(MIDI), 16383);
    }

    #[test]
    fn midi_becomes_clap_notes_for_a_clap_only_plugin_and_the_rest_is_dropped() {
        let out = translated(
            CLAP,
            &[
                EventKind::Midi {
                    port: 1,
                    data: [0x93, 64, 127],
                },
                EventKind::Midi {
                    port: 1,
                    data: [0x93, 64, 0],
                },
                EventKind::Midi {
                    port: 1,
                    data: [0xe3, 0x7f, 0x7f],
                },
                // Sustain has no CLAP note form.
                EventKind::Midi {
                    port: 1,
                    data: [0xb3, 64, 127],
                },
            ],
        );
        let at = NoteTarget {
            port: 1,
            channel: 3,
            key: 64,
            note_id: -1,
        };
        assert_eq!(out.len(), 3);
        assert_eq!(
            out[0],
            EventKind::NoteOn {
                note: at,
                velocity: 1.0
            }
        );
        assert_eq!(
            out[1],
            EventKind::NoteOff {
                note: at,
                velocity: 0.0
            }
        );
        let EventKind::NoteExpression {
            expression: Expression::Tuning,
            note,
            value,
        } = out[2]
        else {
            panic!("{:?}", out[2]);
        };
        assert_eq!(note.key, -1, "every note on the channel");
        assert!((value - 2.0).abs() < 1e-3, "{value}");
    }

    #[test]
    fn midi_2_and_midi_1_meet_in_the_middle() {
        // A MIDI 2.0 note on (group 0, channel 0, key 60, velocity full) for a MIDI 1.0
        // plugin, and a MIDI 1.0 note on for a MIDI 2.0 one.
        let ump_note_on = EventKind::Midi2 {
            port: 0,
            data: [0x4090_3c00, 0xffff_0000, 0, 0],
        };
        assert_eq!(
            translated(MIDI, &[ump_note_on]),
            [EventKind::Midi {
                port: 0,
                data: [0x90, 60, 127]
            }]
        );
        let out = translated(
            MIDI2,
            &[EventKind::Midi {
                port: 0,
                data: [0x90, 60, 127],
            }],
        );
        let [EventKind::Midi2 { data, .. }] = out.as_slice() else {
            panic!("{out:?}");
        };
        assert_eq!(data[0] >> 28, 0x4, "a MIDI 2.0 channel voice packet");
        assert_eq!((data[0] >> 8) & 0x7f, 60);
        // A CLAP note for a MIDI 2.0 plugin goes through MIDI 1.0.
        assert!(matches!(
            translated(MIDI2, &[note_on(62, 0)]).as_slice(),
            [EventKind::Midi2 { .. }]
        ));
    }

    #[test]
    fn what_the_plugin_takes_passes_untouched() {
        let events = [
            note_on(60, 0),
            EventKind::Midi {
                port: 0,
                data: [0xb0, 1, 3],
            },
            EventKind::ParamValue {
                param_id: 4,
                note: NoteTarget::ALL,
                value: 0.5,
            },
        ];
        assert_eq!(translated(CLAP | MIDI, &events), events);
    }
}
