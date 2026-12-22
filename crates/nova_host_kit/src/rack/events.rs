//! The rack's host events as graph events for the hosted plugin: notes, expressions and
//! MIDI pass through; the rack's own parameters don't (macros become the hosted
//! parameter's values, elsewhere). And back: the notes and MIDI the hosted plugin sends,
//! for the rack's host.

use nova_graph::{Event, EventBuffer, EventKind, Expression, NoteTarget};
use nova_plugin_api::{
    HostNote, InputEvent, Midi2Event, MidiEvent, MidiSysexEvent, NoteExpression,
    NoteExpressionEvent, OutputEvent,
};

fn target(note: &HostNote) -> NoteTarget {
    NoteTarget {
        port: note.port_index,
        channel: note.channel,
        key: note.key,
        note_id: note.note_id,
    }
}

fn expression(expression: NoteExpression, value: f64) -> (Expression, f64) {
    match expression {
        NoteExpression::Volume => (Expression::Volume, value),
        // The rack's host says 0..1; the graph's events say -1..1.
        NoteExpression::Pan => (Expression::Pan, value * 2.0 - 1.0),
        NoteExpression::Tuning => (Expression::Tuning, value),
        NoteExpression::Vibrato => (Expression::Vibrato, value),
        NoteExpression::Expression => (Expression::Expression, value),
        NoteExpression::Brightness => (Expression::Brightness, value),
        NoteExpression::Pressure => (Expression::Pressure, value),
    }
}

fn host_expression(expression: Expression, value: f64) -> (NoteExpression, f64) {
    match expression {
        Expression::Volume => (NoteExpression::Volume, value),
        // The graph's events say -1..1; the rack's host 0..1.
        Expression::Pan => (NoteExpression::Pan, (value + 1.0) / 2.0),
        Expression::Tuning => (NoteExpression::Tuning, value),
        Expression::Vibrato => (NoteExpression::Vibrato, value),
        Expression::Expression => (NoteExpression::Expression, value),
        Expression::Brightness => (NoteExpression::Brightness, value),
        Expression::Pressure => (NoteExpression::Pressure, value),
    }
}

fn host_note(time: u32, note: NoteTarget, velocity: f64) -> HostNote {
    HostNote {
        time,
        note_id: note.note_id,
        port_index: note.port,
        channel: note.channel,
        key: note.key,
        velocity,
    }
}

/// The hosted plugin's `event` (from `from`) for the rack's host: notes, expressions and
/// MIDI; `None` for what isn't the host's (parameter changes, which the macros follow
/// elsewhere). Real-time safe.
pub(crate) fn to_host<'a>(from: &'a EventBuffer, event: &Event) -> Option<OutputEvent<'a>> {
    let time = event.time;
    Some(match event.kind {
        EventKind::NoteOn { note, velocity } => {
            OutputEvent::NoteOn(host_note(time, note, velocity))
        }
        EventKind::NoteOff { note, velocity } => {
            OutputEvent::NoteOff(host_note(time, note, velocity))
        }
        EventKind::NoteChoke { note } => OutputEvent::NoteChoke(host_note(time, note, 0.0)),
        EventKind::NoteEnd { note } => OutputEvent::NoteEnd(host_note(time, note, 0.0)),
        EventKind::NoteExpression {
            expression,
            note,
            value,
        } => {
            let (expression, value) = host_expression(expression, value);
            OutputEvent::NoteExpression(NoteExpressionEvent {
                time,
                expression,
                note_id: note.note_id,
                port_index: note.port,
                channel: note.channel,
                key: note.key,
                value,
            })
        }
        EventKind::Midi { port, data } => OutputEvent::Midi(MidiEvent {
            time,
            port_index: port,
            data,
        }),
        EventKind::Midi2 { port, data } => OutputEvent::Midi2(Midi2Event {
            time,
            port_index: port,
            data,
        }),
        EventKind::SysEx { port, .. } => OutputEvent::MidiSysex(MidiSysexEvent {
            time,
            port_index: port,
            data: from.sysex(event)?,
        }),
        _ => return None,
    })
}

/// Adds `event` to `out` if it is for the hosted plugin. Real-time safe (the buffer has
/// fixed capacity; what doesn't fit is counted as dropped).
pub(crate) fn forward(event: &InputEvent<'_>, out: &mut EventBuffer) {
    let (time, kind) = match event {
        InputEvent::NoteOn(note) => (
            note.time,
            EventKind::NoteOn {
                note: target(note),
                velocity: note.velocity,
            },
        ),
        InputEvent::NoteOff(note) => (
            note.time,
            EventKind::NoteOff {
                note: target(note),
                velocity: note.velocity,
            },
        ),
        InputEvent::NoteChoke(note) => (note.time, EventKind::NoteChoke { note: target(note) }),
        InputEvent::NoteEnd(note) => (note.time, EventKind::NoteEnd { note: target(note) }),
        InputEvent::NoteExpression(event) => {
            let (expression, value) = expression(event.expression, event.value);
            (
                event.time,
                EventKind::NoteExpression {
                    expression,
                    note: NoteTarget {
                        port: event.port_index,
                        channel: event.channel,
                        key: event.key,
                        note_id: event.note_id,
                    },
                    value,
                },
            )
        }
        InputEvent::Midi(midi) => (
            midi.time,
            EventKind::Midi {
                port: midi.port_index,
                data: midi.data,
            },
        ),
        InputEvent::Midi2(midi) => (
            midi.time,
            EventKind::Midi2 {
                port: midi.port_index,
                data: midi.data,
            },
        ),
        InputEvent::MidiSysex(sysex) => {
            out.push_sysex(sysex.time, sysex.port_index, sysex.data);
            return;
        }
        _ => return,
    };
    out.push(Event { time, kind });
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_plugin_api::{MidiEvent, MidiSysexEvent};

    #[test]
    fn notes_midi_and_sysex_pass_and_parameters_dont() {
        let mut out = EventBuffer::default();
        let note = HostNote {
            time: 3,
            note_id: 7,
            port_index: 0,
            channel: 1,
            key: 60,
            velocity: 0.5,
        };
        let sysex = [0xF0, 0x7D, 0x01, 0xF7];
        nova_alloc_check::assert_no_alloc(|| {
            forward(&InputEvent::NoteOn(note), &mut out);
            forward(
                &InputEvent::Midi(MidiEvent {
                    time: 4,
                    port_index: 0,
                    data: [0xB0, 1, 64],
                }),
                &mut out,
            );
            forward(
                &InputEvent::MidiSysex(MidiSysexEvent {
                    time: 5,
                    port_index: 0,
                    data: &sysex,
                }),
                &mut out,
            );
            forward(
                &InputEvent::ParamValue(nova_plugin_api::ParamValueEvent {
                    time: 0,
                    param_id: 1,
                    value: 0.5,
                    note_id: -1,
                    port_index: -1,
                    channel: -1,
                    key: -1,
                }),
                &mut out,
            );
        });
        assert_eq!(out.len(), 3);
        assert_eq!(
            out.as_slice()[0].kind,
            EventKind::NoteOn {
                note: NoteTarget {
                    port: 0,
                    channel: 1,
                    key: 60,
                    note_id: 7
                },
                velocity: 0.5
            }
        );
        assert_eq!(out.sysex(&out.as_slice()[2]), Some(&sysex[..]));
    }

    #[test]
    fn what_the_plugin_sends_reaches_the_host_and_its_parameters_dont() {
        let mut sent = EventBuffer::default();
        sent.push(Event {
            time: 2,
            kind: EventKind::Midi {
                port: 0,
                data: [0x90, 64, 100],
            },
        });
        sent.push(Event {
            time: 3,
            kind: EventKind::NoteExpression {
                expression: Expression::Pan,
                note: NoteTarget::key(64),
                value: 1.0,
            },
        });
        sent.push_sysex(4, 0, &[0xF0, 0x01, 0xF7]);
        sent.push(Event {
            time: 5,
            kind: EventKind::ParamValue {
                param_id: 1,
                note: NoteTarget::ALL,
                value: 0.5,
            },
        });
        let out = nova_alloc_check::assert_no_alloc(|| {
            let mut out = [None, None, None, None];
            for (slot, event) in out.iter_mut().zip(sent.iter()) {
                *slot = to_host(&sent, event);
            }
            out
        });
        assert!(matches!(
            out[0],
            Some(OutputEvent::Midi(MidiEvent {
                time: 2,
                port_index: 0,
                data: [0x90, 64, 100]
            }))
        ));
        assert!(
            matches!(out[1], Some(OutputEvent::NoteExpression(e)) if e.value == 1.0 && e.expression == NoteExpression::Pan)
        );
        assert!(matches!(out[2], Some(OutputEvent::MidiSysex(e)) if e.data == [0xF0, 0x01, 0xF7]));
        assert!(out[3].is_none());
    }
}
