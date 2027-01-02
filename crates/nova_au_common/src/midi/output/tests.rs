use super::*;
use crate::midi::tests::{note_on, sysex_event};
use crate::sys::{MIDIPacket, midi_event_packet_next};
use nova_midi::ump::midi2;
use nova_plugin_api::HostNote;

/// The UMP words of an output's event list, in order.
fn event_words(output: &MidiOutput) -> Vec<u32> {
    let mut words = Vec::new();
    // SAFETY: the output's own list, built by CoreMIDI.
    unsafe {
        let list = &*output.event_list();
        let mut packet: *const MIDIEventPacket = std::ptr::addr_of!(list.packet).cast();
        for index in 0..list.numPackets {
            let count = std::ptr::addr_of!((*packet).wordCount).read_unaligned() as usize;
            let first = std::ptr::addr_of!((*packet).words).cast::<u32>();
            for word in 0..count {
                words.push(first.add(word).read_unaligned());
            }
            if index + 1 < list.numPackets {
                packet = midi_event_packet_next(packet);
            }
        }
    }
    words
}

#[test]
fn a_message_too_long_for_the_lists_is_left_out_whole_and_counted() {
    let mut output = MidiOutput::new(false);
    output.send(&note_on(0));
    let before = event_words(&output);
    let mut long = vec![0x11; PACKET_LIST_BYTES];
    long[0] = 0xf0;
    *long.last_mut().unwrap() = 0xf7;
    output.send(&sysex_event(&long));
    assert_eq!(output.take_dropped(), 1);
    assert_eq!(event_words(&output), before, "no part of the message stays");

    // A later message still goes out, in both lists.
    output.send(&note_on(7));
    assert_eq!(output.take_dropped(), 0);
    assert_eq!(event_words(&output).len(), before.len() + 1);
    let mut packets = Vec::new();
    // SAFETY: the output's own packet list.
    unsafe {
        crate::sys::for_each_midi_packet(output.packet_list(), |time, bytes| {
            packets.push((time, bytes.to_vec()))
        })
    };
    assert_eq!(
        packets,
        [(0, vec![0x90, 60, 100]), (7, vec![0x90, 60, 100])]
    );
}

#[test]
fn a_short_sysex_goes_out_framed_in_both_lists() {
    let mut output = MidiOutput::new(false);
    output.send(&sysex_event(&[0xf0, 1, 2, 3, 0xf7]));
    assert!(output.has_events());
    assert_eq!(output.take_dropped(), 0);
    assert_eq!(event_words(&output), [0x3003_0102, 0x0300_0000]);
}

#[test]
fn outputs_carry_offsets_in_both_lists() {
    let mut output = MidiOutput::new(false);
    output.send(&OutputEvent::NoteOn(HostNote {
        time: 17,
        note_id: -1,
        port_index: 0,
        channel: 0,
        key: 60,
        velocity: 1.0,
    }));
    assert!(output.has_events());
    // SAFETY: the list was just written.
    unsafe {
        let list = &*output.packet_list();
        assert_eq!(list.numPackets, 1);
        let packet = std::ptr::addr_of!(list.packet)
            .cast::<MIDIPacket>()
            .read_unaligned();
        assert_eq!({ packet.timeStamp }, 17);
        assert_eq!(&packet.data[..3], &[0x90, 60, 127]);
        let events = &*output.event_list();
        assert_eq!(events.numPackets, 1);
        assert_eq!(events.packet[0].words[0], 0x2090_3c7f);
    }
    output.clear();
    assert!(!output.has_events());
}

/// The MIDI 1.0 bytes a note the plugin sends goes out as.
fn note_bytes(on: bool, velocity: f64) -> Vec<u8> {
    let note = HostNote {
        time: 0,
        note_id: -1,
        port_index: 0,
        channel: 2,
        key: 60,
        velocity,
    };
    let mut output = MidiOutput::new(false);
    output.send(&if on {
        OutputEvent::NoteOn(note)
    } else {
        OutputEvent::NoteOff(note)
    });
    let mut bytes = Vec::new();
    // SAFETY: the output's own packet list.
    unsafe {
        crate::sys::for_each_midi_packet(output.packet_list(), |_, packet| {
            bytes.extend_from_slice(packet)
        })
    };
    bytes
}

#[test]
fn a_note_on_keeps_a_velocity_above_zero_whatever_the_plugin_sends() {
    assert_eq!(note_bytes(true, 0.5), [0x92, 60, 64]);
    assert_eq!(note_bytes(true, 1.0), [0x92, 60, 127]);
    // Just past full scale is full scale, not the 0 its low seven bits spell.
    assert_eq!(note_bytes(true, 1.01), [0x92, 60, 127]);
    assert_eq!(note_bytes(true, 7.0), [0x92, 60, 127]);
    // Too quiet for seven bits, and still a note-on.
    assert_eq!(note_bytes(true, 0.001), [0x92, 60, 1]);
    assert_eq!(note_bytes(true, 0.0), [0x92, 60, 1]);
    assert_eq!(note_bytes(true, -1.0), [0x92, 60, 1]);
    assert_eq!(note_bytes(true, f64::NAN), [0x92, 60, 1]);
}

#[test]
fn a_note_off_velocity_is_clamped_and_may_be_zero() {
    assert_eq!(note_bytes(false, 0.0), [0x82, 60, 0]);
    assert_eq!(note_bytes(false, 0.5), [0x82, 60, 64]);
    assert_eq!(note_bytes(false, 1.5), [0x82, 60, 127]);
}

#[test]
fn pressure_as_midi_is_rounded_to_the_nearest_step() {
    let pressure = |value, key| {
        expression_to_midi1(&NoteExpressionEvent {
            time: 0,
            expression: NoteExpression::Pressure,
            note_id: -1,
            port_index: 0,
            channel: 2,
            key,
            value,
        })
    };
    // 0.999 of 127 is 126.87: the top step, not one below it.
    assert_eq!(pressure(0.999, 60), Some([0xa2, 60, 127]));
    assert_eq!(pressure(0.5, 60), Some([0xa2, 60, 64]));
    assert_eq!(pressure(2.0, -1), Some([0xd2, 127, 0]));
}

/// The bytes of an output's packet list, in order (messages of one time stamp share a
/// packet).
fn packet_bytes(output: &MidiOutput) -> Vec<u8> {
    let mut stream = Vec::new();
    // SAFETY: the output's own packet list.
    unsafe {
        crate::sys::for_each_midi_packet(output.packet_list(), |_, bytes| {
            stream.extend_from_slice(bytes)
        })
    };
    stream
}

fn midi(data: [u8; 3]) -> OutputEvent<'static> {
    OutputEvent::Midi(nova_plugin_api::MidiEvent {
        time: 0,
        port_index: 0,
        data,
    })
}

fn ump(words: [u32; 2]) -> OutputEvent<'static> {
    OutputEvent::Midi2(nova_plugin_api::Midi2Event {
        time: 0,
        port_index: 0,
        data: [words[0], words[1], 0, 0],
    })
}

fn expression(expression: NoteExpression, key: i16, value: f64) -> OutputEvent<'static> {
    OutputEvent::NoteExpression(NoteExpressionEvent {
        time: 0,
        expression,
        note_id: -1,
        port_index: 0,
        channel: 3,
        key,
        value,
    })
}

#[test]
fn clock_transport_and_song_position_go_out_in_both_lists() {
    for midi2 in [false, true] {
        let mut output = MidiOutput::new(midi2);
        // Clock, song position (two data bytes), start, continue, stop; then an
        // undefined status, which has no message to send.
        for data in [
            [0xf8, 0, 0],
            [0xf2, 0x10, 0x02],
            [0xfa, 0, 0],
            [0xfb, 0, 0],
            [0xfc, 0, 0],
            [0xf9, 0, 0],
        ] {
            output.send(&midi(data));
        }
        assert_eq!(output.take_dropped(), 0);
        assert_eq!(
            packet_bytes(&output),
            [0xf8, 0xf2, 0x10, 0x02, 0xfa, 0xfb, 0xfc]
        );
        assert_eq!(
            event_words(&output),
            [
                0x10f8_0000,
                0x10f2_1002,
                0x10fa_0000,
                0x10fb_0000,
                0x10fc_0000
            ],
            "system messages are the same packets in either protocol"
        );
    }
}

#[test]
fn a_midi_2_host_gets_notes_and_controllers_at_full_resolution() {
    let mut output = MidiOutput::new(true);
    // SAFETY: the output's own list.
    let protocol = unsafe { (*output.event_list()).protocol };
    assert_eq!(protocol, MIDIProtocolID::Protocol_2_0);
    output.send(&OutputEvent::NoteOn(HostNote {
        time: 0,
        note_id: -1,
        port_index: 0,
        channel: 1,
        key: 60,
        velocity: 0.5,
    }));
    output.send(&midi([0xb1, 7, 127]));
    assert_eq!(
        event_words(&output),
        [0x4091_3c00, 0x8000_0000, 0x40b1_0700, 0xffff_ffff]
    );
    assert_eq!(packet_bytes(&output), [0x91, 60, 64, 0xb1, 7, 127]);
}

#[test]
fn per_note_controllers_reach_a_midi_2_host_and_nothing_else() {
    let per_note = midi2::registered_per_note_controller(0, 2, 60, 7, 0x1234_5678);
    let mut midi2_output = MidiOutput::new(true);
    midi2_output.send(&ump(per_note));
    assert!(midi2_output.has_events());
    assert_eq!(event_words(&midi2_output), per_note);
    assert!(packet_bytes(&midi2_output).is_empty(), "no MIDI 1.0 form");
    assert_eq!(midi2_output.take_dropped(), 0);

    let mut midi1_output = MidiOutput::new(false);
    midi1_output.send(&ump(per_note));
    assert!(!midi1_output.has_events());
    assert_eq!(
        midi1_output.take_dropped(),
        0,
        "left out, not lost for room"
    );
    // A MIDI 2.0 controller goes to a MIDI 1.0 host scaled down.
    midi1_output.send(&ump(midi2::control_change(0, 2, 74, u32::MAX)));
    assert_eq!(event_words(&midi1_output), [0x20b2_4a7f]);
    assert_eq!(packet_bytes(&midi1_output), [0xb2, 74, 127]);
}

#[test]
fn note_expressions_go_out_as_per_note_controllers_to_a_midi_2_host() {
    let mut output = MidiOutput::new(true);
    output.send(&expression(NoteExpression::Volume, 60, 0.5));
    output.send(&expression(NoteExpression::Brightness, 60, 1.0));
    output.send(&expression(NoteExpression::Tuning, 60, 12.0));
    output.send(&expression(NoteExpression::Pressure, 60, 1.0));
    // Without a key, the channel's.
    output.send(&expression(NoteExpression::Pan, -1, 0.0));
    let half = 0x8000_0000;
    let mut expected = Vec::new();
    for words in [
        midi2::registered_per_note_controller(0, 3, 60, 7, half),
        midi2::registered_per_note_controller(0, 3, 60, 74, u32::MAX),
        midi2::per_note_pitch_bend(0, 3, 60, midi2::bend_value(0.25)),
        midi2::poly_pressure(0, 3, 60, u32::MAX),
        midi2::control_change(0, 3, 10, 0),
    ] {
        expected.extend(words);
    }
    assert_eq!(event_words(&output), expected);
    // The packet list has each one's MIDI 1.0 form, on the note's channel.
    assert_eq!(
        packet_bytes(&output),
        [
            0xb3, 7, 64, 0xb3, 74, 127, 0xe3, 0x7f, 0x7f, 0xa3, 60, 127, 0xb3, 10, 0
        ]
    );
}

#[test]
fn note_expressions_go_out_on_the_notes_channel_to_a_midi_1_host() {
    let mut output = MidiOutput::new(false);
    output.send(&expression(NoteExpression::Expression, 60, 1.0));
    output.send(&expression(NoteExpression::Vibrato, 60, 0.0));
    output.send(&expression(NoteExpression::Tuning, 60, 1.0));
    output.send(&expression(NoteExpression::Volume, 60, f64::NAN));
    assert_eq!(
        packet_bytes(&output),
        [0xb3, 11, 127, 0xb3, 77, 0, 0xe3, 0, 0x60]
    );
    assert_eq!(
        event_words(&output),
        [0x20b3_0b7f, 0x20b3_4d00, 0x20e3_0060]
    );
}
