use super::*;

fn sysex_event(data: &[u8]) -> OutputEvent<'_> {
    OutputEvent::MidiSysex(nova_plugin_api::MidiSysexEvent {
        time: 0,
        port_index: 0,
        data,
    })
}

fn note_on(time: u32) -> OutputEvent<'static> {
    OutputEvent::Midi(nova_plugin_api::MidiEvent {
        time,
        port_index: 0,
        data: [0x90, 60, 100],
    })
}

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
    let mut output = MidiOutput::new();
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
    let mut output = MidiOutput::new();
    output.send(&sysex_event(&[0xf0, 1, 2, 3, 0xf7]));
    assert!(output.has_events());
    assert_eq!(output.take_dropped(), 0);
    assert_eq!(event_words(&output), [0x3003_0102, 0x0300_0000]);
}

fn collect(event: HostEvent, dialect: Dialect) -> Vec<InputEvent<'static>> {
    let taken = Box::leak(Box::new(Taken::new()));
    let mut events = Vec::new();
    translate(&event, 512, dialect, taken, |event| events.push(event));
    events
}

fn nova_dialect() -> Dialect {
    Dialect::new(
        NoteDialects::NOTE,
        NoteDialects::NOTE | NoteDialects::MIDI | NoteDialects::MIDI2,
    )
}

#[test]
fn midi_notes_become_note_events_with_single_precision_velocity() {
    let events = collect(
        HostEvent::Midi {
            data: [0x91, 60, 100],
            offset: 700,
        },
        nova_dialect(),
    );
    let [InputEvent::NoteOn(note)] = events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(note.time, 511, "clamped into the block");
    assert_eq!(note.channel, 1);
    assert_eq!(note.velocity, f64::from(100.0_f32 / 127.0));
    let events = collect(
        HostEvent::Midi {
            data: [0x90, 60, 0],
            offset: 0,
        },
        nova_dialect(),
    );
    assert!(matches!(events[..], [InputEvent::NoteOff(_)]));
}

#[test]
fn bend_and_pressure_stay_midi_for_a_plugin_that_reads_midi() {
    let events = collect(
        HostEvent::Midi {
            data: [0xe2, 0, 0x60],
            offset: 3,
        },
        nova_dialect(),
    );
    assert!(matches!(
        events[..],
        [InputEvent::Midi(MidiEvent {
            data: [0xe2, 0, 0x60],
            ..
        })]
    ));
    let notes_only = Dialect::new(NoteDialects::NOTE, NoteDialects::NOTE);
    let events = collect(
        HostEvent::Midi {
            data: [0xe2, 0, 0x60],
            offset: 3,
        },
        notes_only,
    );
    let [InputEvent::NoteExpression(expression)] = events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(expression.expression, NoteExpression::Tuning);
    assert_eq!(expression.value, 1.0);
}

#[test]
fn a_ramp_becomes_points_inside_the_block() {
    let mut events = Vec::new();
    ramp(7, -32, 128, 0.0, 1.0, 64, &mut |event| events.push(event));
    let points: Vec<(u32, f64)> = events
        .iter()
        .map(|event| match event {
            InputEvent::ParamValue(value) => (value.time, value.value),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(points, [(0, 0.25), (32, 0.5)]);
    events.clear();
    ramp(7, 0, 16, 0.0, 1.0, 64, &mut |event| events.push(event));
    assert_eq!(events.len(), 2, "start and end");
}

#[test]
fn midi2_scales_down_like_the_wrapper() {
    assert_eq!(
        midi2_to_midi1(&[0x4091_3c00, 0x0000_0000]),
        Some(([0x91, 60, 1], 3)),
        "a note on never becomes a note off"
    );
    assert_eq!(
        midi2_to_midi1(&[0x40e0_0000, 0x8000_0000]),
        Some(([0xe0, 0, 0x40], 3))
    );
    assert_eq!(midi2_to_midi1(&[0x2090_3c64]), None);
}

#[test]
fn outputs_carry_offsets_in_both_lists() {
    let mut output = MidiOutput::new();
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
    let mut output = MidiOutput::new();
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
fn a_hosts_event_list_is_queued_message_by_message_at_its_offsets() {
    // A list as CoreMIDI builds one: a packet per note (their time stamps differ) and one
    // for the SysEx7 message.
    let mut output = MidiOutput::new();
    output.send(&note_on(3));
    output.send(&note_on(40));
    output.send(&sysex_event(&[0xf0, 1, 2, 3, 0xf7]));
    // SAFETY: the list was just written.
    assert_eq!(unsafe { (*output.event_list()).numPackets }, 3);

    let mut pending = Pending::new();
    // SAFETY: the output's own list, whose packets follow its header.
    unsafe { queue_event_list(&mut pending, output.event_list(), 100, nova_dialect()) };
    let mut taken = Taken::new();
    pending.take_for_render(&mut taken);
    let note = [0x90, 60, 100];
    assert_eq!(
        taken.events,
        [
            HostEvent::Midi {
                data: note,
                offset: 103
            },
            HostEvent::Midi {
                data: note,
                offset: 140
            },
            HostEvent::Sysex {
                start: 0,
                len: 5,
                offset: 100
            },
        ]
    );
    assert_eq!(taken.sysex_bytes(0, 5), [0xf0, 1, 2, 3, 0xf7]);
}

#[test]
fn a_packet_that_ends_inside_a_message_queues_only_what_is_whole() {
    // One packet of three words: a MIDI 1.0 note, then the first word of a two-word
    // SysEx7 message whose second word the packet doesn't hold.
    #[repr(C, align(8))]
    struct List([u32; 8]);
    let mut list = List([0; 8]);
    let words = [0x2090_3c64u32, 0x3003_0102, 0];
    // SAFETY: the storage is larger than a list of one three-word packet, and CoreMIDI
    // writes within the size it is told.
    unsafe {
        let pointer = list.0.as_mut_ptr().cast::<MIDIEventList>();
        let packet = MIDIEventListInit(pointer, MIDIProtocolID::Protocol_1_0);
        // Two words only: the message's second is cut off.
        let added = MIDIEventListAdd(pointer, 32, packet, 9, 2, words.as_ptr());
        assert!(!added.is_null());
        let mut pending = Pending::new();
        queue_event_list(&mut pending, pointer, 0, nova_dialect());
        let mut taken = Taken::new();
        pending.take_for_render(&mut taken);
        assert_eq!(
            taken.events,
            [HostEvent::Midi {
                data: [0x90, 60, 100],
                offset: 9
            }]
        );
    }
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
