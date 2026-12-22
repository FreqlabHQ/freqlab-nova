//! The DSP's output events: [`Event`]s to the host's CLAP note, MIDI 1.0 and MIDI 2.0
//! output events, and to raw MIDI 1.0 messages.

use nova_plugin_api::{Midi2Event, MidiEvent, NoteExpressionEvent, OutputEvent};

use super::{Event, EventKind, HostNote};

/// `[audio-thread]` Converts an event the DSP sends to the host's output event(s), calling
/// `push` once per event (All Notes Off on every channel is 16 MIDI messages).
pub(crate) fn to_output(event: &Event, mut push: impl FnMut(OutputEvent<'static>)) {
    let midi = |time: u32, data: [u8; 3]| {
        OutputEvent::Midi(MidiEvent {
            time,
            port_index: 0,
            data,
        })
    };
    let note =
        |time: u32, key: i16, channel: i16, velocity: f32, note_id: i32, port: i16| HostNote {
            time,
            note_id,
            port_index: port,
            channel,
            key,
            velocity: velocity as f64,
        };
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 127.0).round() as u8;
    let time = event.time;
    match event.kind {
        EventKind::NoteOn {
            key,
            channel,
            velocity,
            note_id,
            port,
        } => push(OutputEvent::NoteOn(note(
            time,
            key as i16,
            channel as i16,
            velocity,
            note_id,
            port,
        ))),
        EventKind::NoteOff {
            key,
            channel,
            velocity,
            note_id,
            port,
        } => push(OutputEvent::NoteOff(note(
            time,
            key.map_or(-1, i16::from),
            channel.map_or(-1, i16::from),
            velocity,
            note_id,
            port,
        ))),
        EventKind::Choke {
            key,
            channel,
            note_id,
        } => push(OutputEvent::NoteChoke(note(
            time,
            key.map_or(-1, i16::from),
            channel.map_or(-1, i16::from),
            0.0,
            note_id,
            -1,
        ))),
        EventKind::AllNotesOff { channel } => match channel {
            Some(channel) => push(midi(time, [0xb0 | (channel & 0x0f), 123, 0])),
            None => (0..16).for_each(|channel| push(midi(time, [0xb0 | channel, 123, 0]))),
        },
        EventKind::ProgramChange { channel, program } => {
            push(midi(time, [0xc0 | (channel & 0x0f), program & 0x7f, 0]))
        }
        EventKind::Control {
            channel,
            controller,
            value,
        } => push(midi(
            time,
            [0xb0 | (channel & 0x0f), controller & 0x7f, byte(value)],
        )),
        EventKind::PitchBend { channel, value } => {
            let raw =
                ((value.clamp(-1.0, 1.0) * 8192.0).round() as i32 + 8192).clamp(0, 16383) as u16;
            push(midi(
                time,
                [
                    0xe0 | (channel & 0x0f),
                    (raw & 0x7f) as u8,
                    (raw >> 7) as u8,
                ],
            ))
        }
        EventKind::Pressure {
            channel,
            key: Some(key),
            value,
        } => push(midi(
            time,
            [0xa0 | (channel & 0x0f), key & 0x7f, byte(value)],
        )),
        EventKind::Pressure {
            channel,
            key: None,
            value,
        } => push(midi(time, [0xd0 | (channel & 0x0f), byte(value), 0])),
        // Modulation comes from the host; it isn't sent back out.
        EventKind::ParamMod { .. } => {}
        EventKind::MidiSystem { data } => push(midi(time, data)),
        // As MIDI 1.0: select the parameter, then data entry MSB and LSB (14 bits).
        EventKind::RegisteredParameter {
            channel,
            bank,
            index,
            value,
        } => {
            // The top 14 bits of the 32-bit value (MIDI 2.0's scaling down to MIDI 1.0).
            let number = (u16::from(bank & 0x7f) << 7) | u16::from(index & 0x7f);
            let value = (value >> 18) as u16;
            for data in nova_midi::mpe::parameter_number(channel, true, number, value) {
                push(midi(time, data));
            }
        }
        // As MIDI 1.0: an NRPN, data entry MSB and LSB.
        EventKind::AssignableParameter {
            channel,
            bank,
            index,
            value,
        } => {
            let number = (u16::from(bank & 0x7f) << 7) | u16::from(index & 0x7f);
            for data in
                nova_midi::mpe::parameter_number(channel, false, number, (value >> 18) as u16)
            {
                push(midi(time, data));
            }
        }
        // No MIDI 1.0 form (the default translation drops them).
        EventKind::RelativeParameter { .. }
        | EventKind::PerNoteController { .. }
        | EventKind::PerNoteManagement { .. }
        | EventKind::NoteAttribute { .. } => {}
        EventKind::Expression {
            key,
            channel,
            note_id,
            expression,
            value,
        } => push(OutputEvent::NoteExpression(NoteExpressionEvent {
            time,
            expression,
            note_id,
            port_index: 0,
            channel: channel.map_or(-1, i16::from),
            key: key.map_or(-1, i16::from),
            value,
        })),
    }
}

/// `[audio-thread]` As [`to_output`], for a host that takes MIDI 2.0 from the plugin:
/// channel messages go out as MIDI 2.0 channel voice packets at full resolution
/// (controllers, pressure and bend as 32 bits, registered and assignable controllers
/// whole), and the MIDI 2.0-only events (relative controllers, per-note controllers and
/// management) go out too. Notes, chokes, expressions and system messages are sent as
/// [`to_output`] sends them.
pub(crate) fn to_output_midi2(event: &Event, mut push: impl FnMut(OutputEvent<'static>)) {
    use nova_midi::ump::midi2;
    let packet = |time: u32, words: [u32; 2]| {
        OutputEvent::Midi2(Midi2Event {
            time,
            port_index: 0,
            data: [words[0], words[1], 0, 0],
        })
    };
    let unit = |value: f32| (f64::from(value.clamp(0.0, 1.0)) * f64::from(u32::MAX)).round() as u32;
    let time = event.time;
    match event.kind {
        EventKind::Control {
            channel,
            controller,
            value,
        } => push(packet(
            time,
            midi2::control_change(0, channel, controller, unit(value)),
        )),
        EventKind::PitchBend { channel, value } => push(packet(
            time,
            midi2::pitch_bend(0, channel, midi2::bend_value(f64::from(value))),
        )),
        EventKind::Pressure {
            channel,
            key: Some(key),
            value,
        } => push(packet(
            time,
            midi2::poly_pressure(0, channel, key, unit(value)),
        )),
        EventKind::Pressure {
            channel,
            key: None,
            value,
        } => push(packet(
            time,
            midi2::channel_pressure(0, channel, unit(value)),
        )),
        EventKind::ProgramChange { channel, program } => push(packet(
            time,
            midi2::program_change(0, channel, program, None),
        )),
        EventKind::AllNotesOff { channel } => {
            let off = |channel: u8| packet(time, midi2::control_change(0, channel, 123, 0));
            match channel {
                Some(channel) => push(off(channel)),
                None => (0..16).for_each(|channel| push(off(channel))),
            }
        }
        EventKind::RegisteredParameter {
            channel,
            bank,
            index,
            value,
        } => push(packet(
            time,
            midi2::registered_controller(0, channel, bank, index, value),
        )),
        EventKind::AssignableParameter {
            channel,
            bank,
            index,
            value,
        } => push(packet(
            time,
            midi2::assignable_controller(0, channel, bank, index, value),
        )),
        EventKind::RelativeParameter {
            channel,
            registered,
            bank,
            index,
            delta,
        } => push(packet(
            time,
            if registered {
                midi2::relative_registered_controller(0, channel, bank, index, delta)
            } else {
                midi2::relative_assignable_controller(0, channel, bank, index, delta)
            },
        )),
        EventKind::PerNoteController {
            key,
            channel,
            registered,
            index,
            value,
        } => push(packet(
            time,
            if registered {
                midi2::registered_per_note_controller(0, channel, key, index, value)
            } else {
                midi2::assignable_per_note_controller(0, channel, key, index, value)
            },
        )),
        EventKind::PerNoteManagement {
            key,
            channel,
            detach,
            reset,
        } => push(packet(
            time,
            midi2::per_note_management(0, channel, key, detach, reset),
        )),
        _ => to_output(event, push),
    }
}

/// `[audio-thread]` `event` as MIDI 1.0 channel or system messages: notes with a key and
/// channel, controllers, bend, pressure, program changes, RPNs. Chokes, note
/// expressions, wildcard releases and modulation have no MIDI 1.0 form and are skipped.
pub(crate) fn to_midi1(event: &Event, mut push: impl FnMut([u8; 3])) {
    let byte = |value: f64| (value.clamp(0.0, 1.0) * 127.0).round() as u8;
    to_output(event, |output| match output {
        OutputEvent::Midi(midi) => push(midi.data),
        OutputEvent::NoteOn(note) | OutputEvent::NoteOff(note)
            if (0..128).contains(&note.key) && (0..16).contains(&note.channel) =>
        {
            let on = matches!(output, OutputEvent::NoteOn(_));
            let status = if on { 0x90 } else { 0x80 } | note.channel as u8;
            // A note-on at velocity 0 would read as a release.
            let velocity = if on {
                byte(note.velocity).max(1)
            } else {
                byte(note.velocity)
            };
            push([status, note.key as u8, velocity]);
        }
        _ => {}
    });
}
