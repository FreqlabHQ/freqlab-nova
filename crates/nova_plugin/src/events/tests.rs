use nova_plugin_api::{Midi2Event, OutputEvent};

use super::*;

fn midi(data: [u8; 3]) -> Option<Event> {
    from_midi(&MidiEvent {
        time: 7,
        port_index: 0,
        data,
    })
}

fn ump(word0: u32, word1: u32) -> Option<Event> {
    from_midi2(&Midi2Event {
        time: 3,
        port_index: 0,
        data: [word0, word1, 0, 0],
    })
}

#[test]
fn converts_midi2_channel_voice_messages() {
    // Note on, channel 2, key 60, velocity 0x8000 (about half).
    let Some(Event {
        kind:
            EventKind::NoteOn {
                key,
                channel,
                velocity,
                ..
            },
        ..
    }) = ump(0x4092_3c00, 0x8000_0000)
    else {
        panic!("note on");
    };
    assert_eq!((key, channel), (60, 2));
    assert!((velocity - 0.5).abs() < 1e-4);
    // Velocity 0 is still a note on in MIDI 2.0.
    assert!(
        matches!(ump(0x4090_3c00, 0), Some(Event { kind: EventKind::NoteOn { velocity, .. }, .. }) if velocity == 0.0)
    );
    assert!(matches!(
        ump(0x4080_3c00, 0),
        Some(Event {
            kind: EventKind::NoteOff { key: Some(60), .. },
            ..
        })
    ));
    // 32-bit pitch bend: centre is 0, full up is +1.
    assert!(
        matches!(ump(0x40e0_0000, 0x8000_0000), Some(Event { kind: EventKind::PitchBend { value, .. }, .. }) if value == 0.0)
    );
    assert!(
        matches!(ump(0x40e0_0000, u32::MAX), Some(Event { kind: EventKind::PitchBend { value, .. }, .. }) if (value - 1.0).abs() < 1e-6)
    );
    // CC 74 at full scale.
    assert!(
        matches!(ump(0x40b0_4a00, u32::MAX), Some(Event { kind: EventKind::Control { controller: 74, value, .. }, .. }) if value == 1.0)
    );
    // Per-note pitch bend: a quarter up is +12 semitones of tuning on that note.
    let Some(Event {
        kind:
            EventKind::Expression {
                key,
                expression,
                value,
                ..
            },
        ..
    }) = ump(0x4060_4000, 0xa000_0000)
    else {
        panic!("per-note bend");
    };
    assert_eq!((key, expression), (Some(64), NoteExpression::Tuning));
    assert!((value - 12.0).abs() < 1e-6, "{value}");
    // Registered per-note controller 74 (brightness).
    assert!(matches!(
        ump(0x4000_404a, u32::MAX),
        Some(Event {
            kind: EventKind::Expression {
                expression: NoteExpression::Brightness,
                ..
            },
            ..
        })
    ));
    // Registered per-note controller 77 (vibrato depth), as AU and standalone output send it.
    let Some(Event {
        kind:
            EventKind::Expression {
                key,
                expression,
                value,
                ..
            },
        ..
    }) = ump(0x4000_404d, 0x8000_0000)
    else {
        panic!("per-note vibrato");
    };
    assert_eq!((key, expression), (Some(64), NoteExpression::Vibrato));
    assert!((value - 0.5).abs() < 1e-6, "{value}");
    // MIDI 1.0 in UMP: note on, channel 0, key 60, velocity 100.
    assert!(matches!(
        ump(0x2090_3c64, 0),
        Some(Event {
            kind: EventKind::NoteOn { key: 60, .. },
            ..
        })
    ));
    // Utility messages are ignored.
    assert_eq!(ump(0x0000_0000, 0), None);
}

#[test]
fn midi2_only_messages_arrive_and_go_back_out_whole() {
    use nova_midi::ump::midi2;
    // Assignable controller (NRPN 3/4), relative registered controller, an assignable
    // per-note controller, an unmapped registered per-note controller, per-note
    // management.
    let cases = [
        midi2::assignable_controller(0, 1, 3, 4, 0x1234_5678),
        midi2::relative_registered_controller(0, 1, 0, 0, -3),
        midi2::assignable_per_note_controller(0, 1, 60, 200, 9),
        midi2::registered_per_note_controller(0, 1, 60, 3, 7),
        midi2::per_note_management(0, 1, 60, true, true),
    ];
    let events: Vec<Event> = cases
        .iter()
        .map(|packet| ump(packet[0], packet[1]).expect("converted"))
        .collect();
    assert!(matches!(
        events[0].kind,
        EventKind::AssignableParameter {
            channel: 1,
            bank: 3,
            index: 4,
            value: 0x1234_5678
        }
    ));
    assert!(matches!(
        events[1].kind,
        EventKind::RelativeParameter {
            registered: true,
            delta: -3,
            ..
        }
    ));
    assert!(matches!(
        events[2].kind,
        EventKind::PerNoteController {
            key: 60,
            registered: false,
            index: 200,
            value: 9,
            ..
        }
    ));
    assert!(matches!(
        events[3].kind,
        EventKind::PerNoteController {
            registered: true,
            index: 3,
            ..
        }
    ));
    assert!(matches!(
        events[4].kind,
        EventKind::PerNoteManagement {
            key: 60,
            detach: true,
            reset: true,
            ..
        }
    ));
    // To a MIDI 2.0 host each goes back out as the packet it came from.
    for (event, packet) in events.iter().zip(cases) {
        let mut sent = Vec::new();
        to_output_midi2(event, |out| sent.push(out));
        match sent.as_slice() {
            [OutputEvent::Midi2(midi)] => assert_eq!(midi.data[..2], packet),
            other => panic!("{other:?}"),
        }
    }
    // To a MIDI 1.0 host the NRPN becomes four controllers; the rest has no form.
    let mut sent = Vec::new();
    to_output(&events[0], |out| sent.push(out));
    assert_eq!(sent.len(), 4);
    for event in &events[1..] {
        let mut none = Vec::new();
        to_output(event, |out| none.push(out));
        assert!(none.is_empty(), "{event:?}");
    }
}

#[test]
fn note_attributes_follow_their_note() {
    use nova_midi::ump::midi2::{self, Attribute};
    let attribute = |packet: [u32; 2]| {
        from_midi2_attribute(&Midi2Event {
            time: 4,
            port_index: 0,
            data: [packet[0], packet[1], 0, 0],
        })
    };
    // Pitch 7.9: key 60 sounding at 60.5 is half a semitone of tuning on that note.
    let pitched = midi2::note_on(0, 2, 60, 0x8000, Attribute::pitch(60.5));
    assert!(matches!(
        ump(pitched[0], pitched[1]),
        Some(Event {
            kind: EventKind::NoteOn { key: 60, .. },
            ..
        })
    ));
    match attribute(pitched) {
        Some(Event {
            time: 4,
            kind:
                EventKind::Expression {
                    key: Some(60),
                    channel: Some(2),
                    expression,
                    value,
                    ..
                },
        }) => {
            assert_eq!(expression, NoteExpression::Tuning);
            assert!((value - 0.5).abs() < 1e-9);
        }
        other => panic!("{other:?}"),
    }
    let profile = midi2::note_on(0, 0, 61, 1, Attribute::Profile(77));
    assert_eq!(
        attribute(profile),
        Some(Event {
            time: 4,
            kind: EventKind::NoteAttribute {
                key: 61,
                channel: 0,
                kind: 2,
                value: 77
            }
        })
    );
    assert_eq!(
        attribute(midi2::note_on(0, 0, 61, 1, Attribute::None)),
        None
    );
    assert_eq!(
        attribute(midi2::note_off(0, 0, 61, 1, Attribute::Profile(1))),
        None,
        "offs carry none we use"
    );
    // The processor adds the follow-up after the note.
    let event = InputEvent::Midi2(Midi2Event {
        time: 0,
        port_index: 0,
        data: [pitched[0], pitched[1], 0, 0],
    });
    assert!(follow_up(&event).is_some());
}

#[test]
fn channel_messages_go_to_midi2_hosts_at_full_resolution() {
    let packets = |event: Event| {
        let mut sent = Vec::new();
        to_output_midi2(&event, |out| {
            if let OutputEvent::Midi2(midi) = out {
                sent.push([midi.data[0], midi.data[1]]);
            }
        });
        sent
    };
    assert_eq!(packets(Event::cc(3, 74, 0.5)), [[0x40b0_4a00, 0x8000_0000]]);
    assert_eq!(
        packets(Event {
            time: 0,
            kind: EventKind::PitchBend {
                channel: 2,
                value: 1.0
            }
        }),
        [[0x40e2_0000, u32::MAX]]
    );
    assert_eq!(
        packets(Event {
            time: 0,
            kind: EventKind::Pressure {
                channel: 0,
                key: None,
                value: 1.0
            }
        }),
        [[0x40d0_0000, u32::MAX]]
    );
    assert_eq!(
        packets(Event {
            time: 0,
            kind: EventKind::ProgramChange {
                channel: 0,
                program: 5
            }
        }),
        [[0x40c0_0000, 5 << 24]]
    );
    assert_eq!(
        packets(Event {
            time: 0,
            kind: EventKind::AllNotesOff { channel: None }
        })
        .len(),
        16
    );
    assert_eq!(
        packets(Event {
            time: 0,
            kind: EventKind::RegisteredParameter {
                channel: 0,
                bank: 0,
                index: 6,
                value: 7
            }
        }),
        [[0x4020_0006, 7]]
    );
    // Notes stay CLAP notes.
    let mut sent = Vec::new();
    to_output_midi2(&Event::note_on(0, 60, 1.0), |out| sent.push(out));
    assert!(matches!(sent.as_slice(), [OutputEvent::NoteOn(_)]));
}

#[test]
fn system_messages_go_out_as_midi() {
    // Timing clock, song position (two data bytes), start.
    for data in [[0xf8, 0, 0], [0xf2, 0x10, 0x02], [0xfa, 0, 0]] {
        let mut sent = Vec::new();
        to_output(
            &Event {
                time: 12,
                kind: EventKind::MidiSystem { data },
            },
            |event| {
                if let OutputEvent::Midi(midi) = event {
                    sent.push((midi.time, midi.data));
                }
            },
        );
        assert_eq!(sent, vec![(12, data)]);
    }
}

#[test]
fn a_registered_controller_goes_out_as_four_controllers() {
    // RPN 0 (bend range) to 48 semitones and 25 cents, MIDI 2.0 style.
    let event = Event {
        time: 3,
        kind: EventKind::RegisteredParameter {
            channel: 2,
            bank: 0,
            index: 0,
            value: (48 << 25) | (25 << 18),
        },
    };
    let mut sent = Vec::new();
    to_output(&event, |event| {
        if let OutputEvent::Midi(midi) = event {
            sent.push(midi.data);
        }
    });
    assert_eq!(
        sent,
        vec![
            [0xb2, 101, 0],
            [0xb2, 100, 0],
            [0xb2, 6, 48],
            [0xb2, 38, 25]
        ]
    );
}

#[test]
fn converts_midi_channel_messages() {
    assert_eq!(
        midi([0x91, 60, 127]),
        Some(Event {
            time: 7,
            kind: EventKind::NoteOn {
                key: 60,
                channel: 1,
                velocity: 1.0,
                note_id: -1,
                port: 0
            }
        })
    );
    assert!(matches!(
        midi([0x90, 60, 0]),
        Some(Event {
            kind: EventKind::NoteOff { key: Some(60), .. },
            ..
        })
    ));
    assert!(matches!(
        midi([0x80, 60, 64]),
        Some(Event {
            kind: EventKind::NoteOff { key: Some(60), .. },
            ..
        })
    ));
    assert!(matches!(
        midi([0xb0, 1, 127]),
        Some(Event { kind: EventKind::Control { controller: 1, value, .. }, .. }) if value == 1.0
    ));
    assert!(matches!(
        midi([0xb3, 120, 0]),
        Some(Event {
            kind: EventKind::Choke {
                channel: Some(3),
                ..
            },
            ..
        })
    ));
    assert_eq!(
        midi([0xc2, 17, 0]),
        Some(Event {
            time: 7,
            kind: EventKind::ProgramChange {
                channel: 2,
                program: 17
            }
        })
    );
    assert!(matches!(
        midi([0xb3, 123, 0]),
        Some(Event {
            kind: EventKind::AllNotesOff { channel: Some(3) },
            ..
        })
    ));
    assert!(matches!(
        midi([0xe0, 0, 64]),
        Some(Event { kind: EventKind::PitchBend { value, .. }, .. }) if value == 0.0
    ));
    assert!(matches!(
        midi([0xe0, 0x7f, 0x7f]),
        Some(Event { kind: EventKind::PitchBend { value, .. }, .. }) if value > 0.99
    ));
    assert!(matches!(
        midi([0xd0, 64, 0]),
        Some(Event {
            kind: EventKind::Pressure { key: None, .. },
            ..
        })
    ));
    assert!(
        matches!(
            midi([0xf8, 0, 0]),
            Some(Event {
                kind: EventKind::MidiSystem {
                    data: [0xf8, 0, 0],
                    ..
                },
                ..
            })
        ),
        "clock passes through as a system message"
    );
    assert!(matches!(
        midi([0xf2, 0x10, 0x01]),
        Some(Event {
            kind: EventKind::MidiSystem {
                data: [0xf2, 0x10, 0x01],
                ..
            },
            ..
        })
    ));
}

#[test]
fn rejects_out_of_range_clap_keys() {
    let note = HostNote {
        time: 0,
        note_id: 3,
        port_index: 0,
        channel: 0,
        key: -1,
        velocity: 0.5,
    };
    assert_eq!(from_input(&InputEvent::NoteOn(note)), None);
    let note = HostNote { key: 64, ..note };
    assert!(matches!(
        from_input(&InputEvent::NoteOn(note)),
        Some(Event {
            kind: EventKind::NoteOn {
                key: 64,
                note_id: 3,
                ..
            },
            ..
        })
    ));
}

fn host_note(velocity: f64) -> HostNote {
    HostNote {
        time: 0,
        note_id: 4,
        port_index: 0,
        channel: 0,
        key: 60,
        velocity,
    }
}

#[test]
fn a_note_on_whose_velocity_is_not_a_number_starts_no_voice() {
    for velocity in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(from_input(&InputEvent::NoteOn(host_note(velocity))), None);
    }
    // Out-of-range but finite velocities are clamped.
    assert!(matches!(
        from_input(&InputEvent::NoteOn(host_note(7.0))),
        Some(Event {
            kind: EventKind::NoteOn { velocity, .. },
            ..
        }) if velocity == 1.0
    ));
}

#[test]
fn a_note_off_whose_velocity_is_not_a_number_still_releases_the_note() {
    for velocity in [f64::NAN, f64::INFINITY] {
        let Some(Event {
            kind:
                EventKind::NoteOff {
                    key,
                    velocity,
                    note_id,
                    ..
                },
            ..
        }) = from_input(&InputEvent::NoteOff(host_note(velocity)))
        else {
            panic!("the release was lost");
        };
        assert_eq!((key, velocity, note_id), (Some(60), 0.0, 4));
    }
}

#[test]
fn an_expression_whose_value_is_not_a_number_is_ignored() {
    let expression = |value| {
        InputEvent::NoteExpression(nova_plugin_api::NoteExpressionEvent {
            time: 0,
            expression: NoteExpression::Tuning,
            note_id: 4,
            port_index: 0,
            channel: 0,
            key: 60,
            value,
        })
    };
    assert_eq!(from_input(&expression(f64::NAN)), None);
    assert_eq!(from_input(&expression(f64::INFINITY)), None);
    assert!(matches!(
        from_input(&expression(-2.0)),
        Some(Event {
            kind: EventKind::Expression {
                expression: NoteExpression::Tuning,
                value,
                ..
            },
            ..
        }) if value == -2.0
    ));
}
