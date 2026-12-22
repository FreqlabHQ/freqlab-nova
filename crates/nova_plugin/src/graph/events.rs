//! A graph's events as the plugin core's, and back. Both are shaped after CLAP's, so each
//! maps field for field; the DSP's own [`Event`](crate::Event)s are then made by the code
//! every plugin format uses.

use nova_graph::{Event, EventKind, Expression, NoteTarget};
use nova_plugin_api::{
    HostNote, InputEvent, Midi2Event, NoteExpression, NoteExpressionEvent, OutputEvent,
};

use crate::{NoteEnd, Transport};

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

fn target(note: &HostNote) -> NoteTarget {
    NoteTarget {
        port: note.port_index,
        channel: note.channel,
        key: note.key,
        note_id: note.note_id,
    }
}

fn plugin_expression(expression: Expression) -> NoteExpression {
    match expression {
        Expression::Volume => NoteExpression::Volume,
        Expression::Pan => NoteExpression::Pan,
        Expression::Tuning => NoteExpression::Tuning,
        Expression::Vibrato => NoteExpression::Vibrato,
        Expression::Expression => NoteExpression::Expression,
        Expression::Brightness => NoteExpression::Brightness,
        Expression::Pressure => NoteExpression::Pressure,
    }
}

fn graph_expression(expression: NoteExpression) -> Expression {
    match expression {
        NoteExpression::Volume => Expression::Volume,
        NoteExpression::Pan => Expression::Pan,
        NoteExpression::Tuning => Expression::Tuning,
        NoteExpression::Vibrato => Expression::Vibrato,
        NoteExpression::Expression => Expression::Expression,
        NoteExpression::Brightness => Expression::Brightness,
        NoteExpression::Pressure => Expression::Pressure,
    }
}

/// A note, expression or MIDI event from the graph as the core's input event. `None` for
/// the kinds the node handles itself (parameter values, SysEx) or not at all.
pub(super) fn input(event: &Event) -> Option<InputEvent<'static>> {
    let time = event.time;
    Some(match event.kind {
        EventKind::NoteOn { note, velocity } => InputEvent::NoteOn(host_note(time, note, velocity)),
        EventKind::NoteOff { note, velocity } => {
            InputEvent::NoteOff(host_note(time, note, velocity))
        }
        EventKind::NoteChoke { note } => InputEvent::NoteChoke(host_note(time, note, 0.0)),
        EventKind::NoteExpression {
            expression,
            note,
            value,
        } => InputEvent::NoteExpression(NoteExpressionEvent {
            time,
            expression: plugin_expression(expression),
            note_id: note.note_id,
            port_index: note.port,
            channel: note.channel,
            key: note.key,
            value,
        }),
        EventKind::Midi { port, data } => InputEvent::from_midi1(time, port, data),
        EventKind::Midi2 { port, data } => InputEvent::Midi2(Midi2Event {
            time,
            port_index: port,
            data,
        }),
        _ => return None,
    })
}

/// An event the DSP sends, as the graph's. `None` for the kinds a graph has no event for.
pub(super) fn output(event: &OutputEvent<'_>) -> Option<Event> {
    let kind = match event {
        OutputEvent::NoteOn(note) => EventKind::NoteOn {
            note: target(note),
            velocity: note.velocity,
        },
        OutputEvent::NoteOff(note) => EventKind::NoteOff {
            note: target(note),
            velocity: note.velocity,
        },
        OutputEvent::NoteChoke(note) => EventKind::NoteChoke { note: target(note) },
        OutputEvent::NoteExpression(expression) => EventKind::NoteExpression {
            expression: graph_expression(expression.expression),
            note: NoteTarget {
                port: expression.port_index,
                channel: expression.channel,
                key: expression.key,
                note_id: expression.note_id,
            },
            value: expression.value,
        },
        OutputEvent::Midi(midi) => EventKind::Midi {
            port: midi.port_index,
            data: midi.data,
        },
        _ => return None,
    };
    Some(Event {
        time: event.time(),
        kind,
    })
}

pub(super) fn note_end(end: &NoteEnd) -> Event {
    Event {
        time: end.time,
        kind: EventKind::NoteEnd {
            note: NoteTarget {
                port: end.port,
                channel: end.channel,
                key: end.key,
                note_id: end.note_id,
            },
        },
    }
}

pub(super) fn transport(transport: &nova_graph::Transport) -> Transport {
    Transport {
        playing: transport.playing,
        recording: transport.recording,
        tempo: transport.tempo,
        position_beats: transport.position_beats,
        position_seconds: transport.position_seconds,
        time_signature: transport.time_signature,
        bar_start_beats: transport.bar_start_beats,
        bar_number: transport.bar_number,
        loop_beats: transport.loop_beats,
        ..Default::default()
    }
}
