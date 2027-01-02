use super::*;
use crate::sys::{MIDIEventListAdd, MIDIEventListInit, MIDIProtocolID};
use nova_plugin_api::OutputEvent;

pub(super) fn sysex_event(data: &[u8]) -> OutputEvent<'_> {
    OutputEvent::MidiSysex(nova_plugin_api::MidiSysexEvent {
        time: 0,
        port_index: 0,
        data,
    })
}

pub(super) fn note_on(time: u32) -> OutputEvent<'static> {
    OutputEvent::Midi(nova_plugin_api::MidiEvent {
        time,
        port_index: 0,
        data: [0x90, 60, 100],
    })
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
fn a_hosts_event_list_is_queued_message_by_message_at_its_offsets() {
    // A list as CoreMIDI builds one: a packet per note (their time stamps differ) and one
    // for the SysEx7 message.
    let mut output = MidiOutput::new(false);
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
fn system_messages_reach_the_plugin_as_they_arrived() {
    for dialect in [
        nova_dialect(),
        Dialect::new(NoteDialects::MIDI, NoteDialects::MIDI),
    ] {
        for data in [[0xf8, 0, 0], [0xf2, 0x10, 0x02], [0xfa, 0, 0], [0xfc, 0, 0]] {
            let events = collect(HostEvent::Midi { data, offset: 5 }, dialect);
            assert!(
                matches!(events[..], [InputEvent::Midi(MidiEvent { time: 5, data: got, .. })] if got == data),
                "{data:x?}"
            );
        }
        // An undefined status starts no message.
        assert!(
            collect(
                HostEvent::Midi {
                    data: [0xf9, 0, 0],
                    offset: 0
                },
                dialect
            )
            .is_empty()
        );
    }
}

/// What a host's MIDI 1.0 or 2.0 event list of one packet of `words` queues.
fn queued(protocol: MIDIProtocolID, words: &[u32], dialect: Dialect) -> Vec<HostEvent> {
    #[repr(C, align(8))]
    struct List([u32; 16]);
    let mut list = List([0; 16]);
    let mut pending = Pending::new();
    // SAFETY: the storage is larger than a list of one packet of these words, and
    // CoreMIDI writes within the size it is told.
    unsafe {
        let pointer = list.0.as_mut_ptr().cast::<MIDIEventList>();
        let packet = MIDIEventListInit(pointer, protocol);
        let added = MIDIEventListAdd(pointer, 64, packet, 0, words.len(), words.as_ptr());
        assert!(!added.is_null());
        queue_event_list(&mut pending, pointer, 0, dialect);
    }
    let mut taken = Taken::new();
    pending.take_for_render(&mut taken);
    taken.events.clone()
}

#[test]
fn system_packets_in_an_event_list_arrive_as_their_bytes() {
    for protocol in [MIDIProtocolID::Protocol_1_0, MIDIProtocolID::Protocol_2_0] {
        assert_eq!(
            queued(protocol, &[0x10f8_0000, 0x10f2_1002], nova_dialect()),
            [
                HostEvent::Midi {
                    data: [0xf8, 0, 0],
                    offset: 0
                },
                HostEvent::Midi {
                    data: [0xf2, 0x10, 0x02],
                    offset: 0
                }
            ]
        );
    }
}

#[test]
fn per_note_controllers_reach_a_midi_2_plugin_whole() {
    let per_note = nova_midi::ump::midi2::registered_per_note_controller(0, 1, 60, 74, 7);
    assert_eq!(
        queued(MIDIProtocolID::Protocol_2_0, &per_note, nova_dialect()),
        [HostEvent::Midi2 {
            words: [per_note[0], per_note[1], 0, 0],
            offset: 0
        }]
    );
    // A plugin that doesn't take MIDI 2.0 gets what MIDI 1.0 can say: nothing, here.
    let midi1 = Dialect::new(NoteDialects::MIDI, NoteDialects::MIDI);
    assert!(queued(MIDIProtocolID::Protocol_2_0, &per_note, midi1).is_empty());
}
