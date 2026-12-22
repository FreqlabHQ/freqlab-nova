use super::*;
use crate::voices::VoiceId;

fn voice(key: u8, channel: u8, note_id: i32) -> VoiceId {
    VoiceId {
        key,
        channel,
        note_id,
        port: 0,
    }
}

#[test]
fn clap_expressions_reach_the_matching_voice_only() {
    let mut voices = VoiceAllocator::new(4);
    let mut expressions = NoteExpressions::new(4);
    let a = voices.note_on(voice(60, 0, 7)).slot;
    expressions.start(a, 0);
    let b = voices.note_on(voice(64, 0, 8)).slot;
    expressions.start(b, 0);
    let event = Event {
        time: 0,
        kind: EventKind::Expression {
            key: None,
            channel: None,
            note_id: 8,
            expression: NoteExpression::Tuning,
            value: -2.0,
        },
    };
    assert!(expressions.handle(&event, &voices));
    assert_eq!(expressions.get(a).tuning, 0.0);
    assert_eq!(expressions.get(b).tuning, -2.0);
    let pan = Event {
        time: 0,
        kind: EventKind::Expression {
            key: Some(60),
            channel: Some(0),
            note_id: -1,
            expression: NoteExpression::Pan,
            value: 1.0,
        },
    };
    expressions.handle(&pan, &voices);
    assert_eq!(expressions.get(a).pan, 1.0);
}

#[test]
fn mpe_member_channels_move_their_own_voice_and_seed_new_ones() {
    let mut voices = VoiceAllocator::new(4);
    let mut expressions = NoteExpressions::new(4).with_mpe(Mpe::default());
    // The controller sends the channel's bend before the note.
    let bend = Event {
        time: 0,
        kind: EventKind::PitchBend {
            channel: 2,
            value: 0.5,
        },
    };
    assert!(expressions.handle(&bend, &voices));
    let a = voices.note_on(voice(60, 2, -1)).slot;
    expressions.start(a, 2);
    assert_eq!(expressions.get(a).tuning, 24.0);
    let b = voices.note_on(voice(62, 3, -1)).slot;
    expressions.start(b, 3);
    let brightness = Event {
        time: 0,
        kind: EventKind::Control {
            channel: 3,
            controller: 74,
            value: 0.9,
        },
    };
    assert!(expressions.handle(&brightness, &voices));
    assert_eq!(expressions.get(b).brightness, 0.9);
    assert_eq!(expressions.get(a).brightness, 0.5);
    // The master channel's bend moves every note in the zone, by the master range (2).
    let master = Event {
        time: 0,
        kind: EventKind::PitchBend {
            channel: 0,
            value: 1.0,
        },
    };
    assert!(expressions.handle(&master, &voices));
    assert_eq!(expressions.get(a).tuning, 26.0);
    assert_eq!(expressions.get(b).tuning, 2.0);
    // Master pressure reaches every note in the zone.
    let pressure = Event {
        time: 0,
        kind: EventKind::Pressure {
            channel: 0,
            key: None,
            value: 0.7,
        },
    };
    assert!(expressions.handle(&pressure, &voices));
    assert_eq!(
        (expressions.get(a).pressure, expressions.get(b).pressure),
        (0.7, 0.7)
    );
}

fn cc(channel: u8, controller: u8, value: u8) -> Event {
    Event {
        time: 0,
        kind: EventKind::Control {
            channel,
            controller,
            value: value as f32 / 127.0,
        },
    }
}

/// RPN `0/lsb` set to `data` and `cents` (CC 101, 100, 6, then 38) on `channel`.
fn rpn(
    expressions: &mut NoteExpressions,
    voices: &VoiceAllocator,
    channel: u8,
    lsb: u8,
    data: u8,
    cents: u8,
) {
    for event in [
        cc(channel, 101, 0),
        cc(channel, 100, lsb),
        cc(channel, 6, data),
        cc(channel, 38, cents),
    ] {
        expressions.handle(&event, voices);
    }
}

#[test]
fn the_upper_zone_and_configuration_messages_work() {
    let mut voices = VoiceAllocator::new(8);
    let mut expressions = NoteExpressions::new(8).with_mpe(Mpe::default());
    // MCM: lower zone 7 members (channels 2-8), upper zone 7 members (channels 9-15
    // in MIDI terms, indices 8..=14), as a split controller sends.
    rpn(&mut expressions, &voices, 0, 6, 7, 0);
    rpn(&mut expressions, &voices, 15, 6, 7, 0);
    let mpe = expressions.mpe().unwrap();
    assert_eq!((mpe.lower.members, mpe.upper.members), (7, 7));
    // Channel index 10 is an upper-zone member: its bend uses the upper zone's range.
    let note = voices.note_on(voice(60, 10, -1)).slot;
    expressions.start(note, 10);
    assert!(expressions.handle(
        &Event {
            time: 0,
            kind: EventKind::PitchBend {
                channel: 10,
                value: 0.25
            }
        },
        &voices
    ));
    assert_eq!(expressions.get(note).tuning, 12.0);
    // RPN 0 on a member channel sets the zone's member range (24 semitones, 50 cents).
    rpn(&mut expressions, &voices, 10, 0, 24, 50);
    assert_eq!(expressions.mpe().unwrap().upper.bend_range, 24.5);
    assert_eq!(expressions.get(note).tuning, 0.25 * 24.5);
    // The upper master (index 15) moves upper-zone notes, not lower ones.
    let lower_note = voices.note_on(voice(64, 2, -1)).slot;
    expressions.start(lower_note, 2);
    assert!(expressions.handle(
        &Event {
            time: 0,
            kind: EventKind::PitchBend {
                channel: 15,
                value: 1.0
            }
        },
        &voices
    ));
    assert_eq!(expressions.get(note).tuning, 0.25 * 24.5 + 2.0);
    assert_eq!(expressions.get(lower_note).tuning, 0.0);
    // A full lower zone (15) leaves no room for an upper one.
    rpn(&mut expressions, &voices, 0, 6, 15, 0);
    assert_eq!(expressions.mpe().unwrap().upper.members, 0);
    // A reset (transport stop, preset load) keeps the controller's configuration;
    // reset_zones goes back to the zones it was built with.
    let configured = expressions.mpe();
    expressions.reset();
    assert_eq!(expressions.mpe(), configured);
    expressions.reset_zones();
    assert_eq!(expressions.mpe(), Some(Mpe::default()));
}

#[test]
fn data_entry_lsb_refines_the_msb_and_never_outlives_it() {
    let voices = VoiceAllocator::new(2);
    let mut expressions = NoteExpressions::new(2).with_mpe(Mpe::default());
    rpn(&mut expressions, &voices, 1, 0, 12, 50);
    assert_eq!(expressions.mpe().unwrap().lower.bend_range, 12.5);
    // A later MSB alone means whole semitones: the old 50 cents don't carry over.
    assert!(expressions.handle(&cc(1, 6, 24), &voices));
    assert_eq!(expressions.mpe().unwrap().lower.bend_range, 24.0);
    // An LSB with no MSB since the parameter was selected does nothing.
    expressions.handle(&cc(1, 101, 0), &voices);
    expressions.handle(&cc(1, 100, 0), &voices);
    assert!(!expressions.handle(&cc(1, 38, 10), &voices));
    assert_eq!(expressions.mpe().unwrap().lower.bend_range, 24.0);
}

#[test]
fn nrpn_data_doesnt_land_on_the_last_rpn() {
    let voices = VoiceAllocator::new(2);
    let mut expressions = NoteExpressions::new(2).with_mpe(Mpe::default());
    rpn(&mut expressions, &voices, 1, 0, 12, 0);
    for event in [cc(1, 99, 1), cc(1, 98, 2), cc(1, 6, 96)] {
        assert!(
            !expressions.handle(&event, &voices),
            "NRPNs are the plugin's"
        );
    }
    assert_eq!(expressions.mpe().unwrap().lower.bend_range, 12.0);
}

#[test]
fn midi2_registered_controllers_configure_zones_and_ranges() {
    let voices = VoiceAllocator::new(2);
    let mut expressions = NoteExpressions::new(2).with_mpe(Mpe::default());
    let packet = |channel: u32, index: u32, value: u32| {
        crate::events::from_midi2(&nova_plugin_api::Midi2Event {
            time: 0,
            port_index: 0,
            data: [0x4020_0000 | (channel << 16) | index, value, 0, 0],
        })
        .unwrap()
    };
    // MCM: 5 members in the lower zone.
    assert!(expressions.handle(&packet(0, 6, 5 << 25), &voices));
    assert_eq!(expressions.mpe().unwrap().lower.members, 5);
    // RPN 0 on a member: 36 semitones and 25 cents in one message.
    assert!(expressions.handle(&packet(1, 0, (36 << 25) | (25 << 18)), &voices));
    assert_eq!(expressions.mpe().unwrap().lower.bend_range, 36.25);
}

#[test]
fn turning_a_zone_off_leaves_the_other_alone() {
    let voices = VoiceAllocator::new(2);
    let mut expressions = NoteExpressions::new(2).with_mpe(Mpe::default());
    rpn(&mut expressions, &voices, 15, 6, 14, 0);
    rpn(&mut expressions, &voices, 0, 6, 0, 0);
    let mpe = expressions.mpe().unwrap();
    assert_eq!((mpe.lower.members, mpe.upper.members), (0, 14));
}

#[test]
fn configuring_one_zone_leaves_the_other_zones_notes_alone() {
    let mut voices = VoiceAllocator::new(4);
    let mut expressions = NoteExpressions::new(4).with_mpe(Mpe::default());
    rpn(&mut expressions, &voices, 0, 6, 7, 0);
    let bend = Event {
        time: 0,
        kind: EventKind::PitchBend {
            channel: 2,
            value: 0.5,
        },
    };
    assert!(expressions.handle(&bend, &voices));
    let note = voices.note_on(voice(60, 2, -1)).slot;
    expressions.start(note, 2);
    assert_eq!(expressions.get(note).tuning, 24.0);
    // An upper zone of 7 (channels 8-14) doesn't touch channel 2.
    rpn(&mut expressions, &voices, 15, 6, 7, 0);
    assert_eq!(expressions.get(note).tuning, 24.0);
    // An upper zone of 14 takes channel 2 back from the lower zone: reset.
    rpn(&mut expressions, &voices, 15, 6, 14, 0);
    assert_eq!(expressions.get(note).tuning, 0.0);
}

#[test]
fn master_pressure_and_brightness_reach_notes_on_the_master_channel() {
    let mut voices = VoiceAllocator::new(2);
    let mut expressions = NoteExpressions::new(2).with_mpe(Mpe::default());
    let pressure = Event {
        time: 0,
        kind: EventKind::Pressure {
            channel: 0,
            key: None,
            value: 0.6,
        },
    };
    assert!(expressions.handle(&pressure, &voices));
    let note = voices.note_on(voice(60, 0, -1)).slot;
    expressions.start(note, 0);
    assert_eq!(
        expressions.get(note).pressure,
        0.6,
        "seeded from the master channel"
    );
    assert!(expressions.handle(&cc(0, 74, 127), &voices));
    assert_eq!(expressions.get(note).brightness, 1.0, "and moved by it");
}

#[test]
fn non_mpe_parameter_numbers_reach_the_plugin() {
    let voices = VoiceAllocator::new(2);
    let mut expressions = NoteExpressions::new(2).with_mpe(Mpe::default());
    // NRPN 1/2: selections and data are the plugin's.
    for event in [cc(1, 99, 1), cc(1, 98, 2), cc(1, 6, 64)] {
        assert!(!expressions.handle(&event, &voices));
    }
    // RPN 0 data on a member is MPE's (the bend range).
    assert!(!expressions.handle(&cc(1, 101, 0), &voices));
    assert!(!expressions.handle(&cc(1, 100, 0), &voices));
    assert!(expressions.handle(&cc(1, 6, 24), &voices));
    // RPN 1 (fine tuning) isn't.
    assert!(!expressions.handle(&cc(1, 100, 1), &voices));
    assert!(!expressions.handle(&cc(1, 6, 64), &voices));
}

#[test]
fn notes_on_the_master_channel_follow_the_master_bend() {
    let mut voices = VoiceAllocator::new(2);
    let mut expressions = NoteExpressions::new(2).with_mpe(Mpe::default());
    let bend = Event {
        time: 0,
        kind: EventKind::PitchBend {
            channel: 0,
            value: 0.5,
        },
    };
    assert!(expressions.handle(&bend, &voices));
    let note = voices.note_on(voice(60, 0, -1)).slot;
    expressions.start(note, 0);
    assert_eq!(expressions.get(note).tuning, 1.0);
    let full = Event {
        time: 0,
        kind: EventKind::PitchBend {
            channel: 0,
            value: 1.0,
        },
    };
    assert!(expressions.handle(&full, &voices));
    assert_eq!(expressions.get(note).tuning, 2.0);
}

#[test]
fn without_mpe_channel_bend_is_left_to_the_plugin() {
    let voices = VoiceAllocator::new(2);
    let mut expressions = NoteExpressions::new(2);
    let bend = Event {
        time: 0,
        kind: EventKind::PitchBend {
            channel: 2,
            value: 0.5,
        },
    };
    assert!(!expressions.handle(&bend, &voices));
}

#[test]
fn legacy_mode_gives_every_channel_its_own_bend_and_no_master() {
    let mut voices = VoiceAllocator::new(4);
    let legacy = LegacyMpe {
        first_channel: 0,
        last_channel: 7,
        bend_range: 12.0,
    };
    let mut expressions = NoteExpressions::new(4).with_mpe(Mpe::legacy(legacy));
    let a = voices.note_on(voice(60, 0, -1)).slot;
    expressions.start(a, 0);
    let b = voices.note_on(voice(64, 1, -1)).slot;
    expressions.start(b, 1);
    // Channel 1 (index 0) is an ordinary channel here, not a master.
    let bend = Event {
        time: 0,
        kind: EventKind::PitchBend {
            channel: 0,
            value: 0.5,
        },
    };
    assert!(expressions.handle(&bend, &voices));
    assert_eq!(expressions.get(a).tuning, 6.0);
    assert_eq!(expressions.get(b).tuning, 0.0);
    // Pressure on a channel reaches only its notes.
    let pressure = Event {
        time: 0,
        kind: EventKind::Pressure {
            channel: 1,
            key: None,
            value: 0.4,
        },
    };
    assert!(expressions.handle(&pressure, &voices));
    assert_eq!(
        (expressions.get(a).pressure, expressions.get(b).pressure),
        (0.0, 0.4)
    );
    // Outside the range: left to the plugin.
    let outside = Event {
        time: 0,
        kind: EventKind::PitchBend {
            channel: 9,
            value: 1.0,
        },
    };
    assert!(!expressions.handle(&outside, &voices));
    // An MPE Configuration Message doesn't turn zones on; RPN 0 sets the bend range.
    rpn(&mut expressions, &voices, 0, 6, 8, 0);
    assert_eq!(expressions.mpe().unwrap().legacy, Some(legacy));
    rpn(&mut expressions, &voices, 0, 0, 24, 0);
    assert_eq!(expressions.mpe().unwrap().legacy.unwrap().bend_range, 24.0);
    assert_eq!(expressions.get(a).tuning, 12.0, "retuned by the new range");
    assert_eq!(
        expressions.mpe().unwrap().master_of(3),
        None,
        "no master pedals"
    );
}

#[test]
fn tracking_modes_pick_which_note_on_a_shared_channel_moves() {
    let bend = |value| Event {
        time: 0,
        kind: EventKind::PitchBend { channel: 2, value },
    };
    let pressure = |value| Event {
        time: 0,
        kind: EventKind::Pressure {
            channel: 2,
            key: None,
            value,
        },
    };
    for (mode, moved) in [
        (Tracking::AllNotes, [true, true, true]),
        (Tracking::LastNote, [false, false, true]),
        (Tracking::LowestNote, [false, true, false]),
        (Tracking::HighestNote, [true, false, false]),
    ] {
        let mut voices = VoiceAllocator::new(4);
        let mut expressions = NoteExpressions::new(4).with_mpe(Mpe::default());
        expressions.set_tracking(TrackingModes {
            pitch_bend: mode,
            pressure: mode,
            timbre: mode,
        });
        // Three notes on one member channel: 67, then 55, then 60 (played last).
        let slots: Vec<usize> = [67, 55, 60]
            .iter()
            .map(|&key| {
                let slot = voices.note_on(voice(key, 2, -1)).slot;
                expressions.start(slot, 2);
                slot
            })
            .collect();
        expressions.handle(&bend(0.5), &voices);
        expressions.handle(&pressure(0.8), &voices);
        for (slot, moved) in slots.iter().zip(moved) {
            let expression = expressions.get(*slot);
            assert_eq!(
                expression.tuning == 24.0,
                moved,
                "{mode:?} bend, slot {slot}"
            );
            assert_eq!(expression.pressure == 0.8, moved, "{mode:?} pressure");
        }
        // A master bend still moves every note, each by its own member bend.
        expressions.handle(
            &Event {
                time: 0,
                kind: EventKind::PitchBend {
                    channel: 0,
                    value: 1.0,
                },
            },
            &voices,
        );
        for (slot, moved) in slots.iter().zip(moved) {
            let expected = if moved { 26.0 } else { 2.0 };
            assert_eq!(expressions.get(*slot).tuning, expected, "{mode:?} master");
        }
    }
}

#[test]
fn tracking_prefers_held_notes_over_releasing_ones() {
    let mut voices = VoiceAllocator::new(4);
    let mut expressions = NoteExpressions::new(4).with_mpe(Mpe::default());
    expressions.set_tracking(TrackingModes {
        pitch_bend: Tracking::LastNote,
        ..TrackingModes::default()
    });
    let held = voices.note_on(voice(60, 3, -1)).slot;
    expressions.start(held, 3);
    let released = voices.note_on(voice(62, 3, -1)).slot;
    expressions.start(released, 3);
    voices.release(released);
    expressions.handle(
        &Event {
            time: 0,
            kind: EventKind::PitchBend {
                channel: 3,
                value: 0.25,
            },
        },
        &voices,
    );
    assert_eq!(expressions.get(held).tuning, 12.0);
    assert_eq!(expressions.get(released).tuning, 0.0);
}

#[test]
fn reset_all_controllers_neutralises_a_channel_or_a_zone() {
    let mut voices = VoiceAllocator::new(4);
    let mut expressions = NoteExpressions::new(4).with_mpe(Mpe::default());
    let a = voices.note_on(voice(60, 1, -1)).slot;
    expressions.start(a, 1);
    let b = voices.note_on(voice(62, 2, -1)).slot;
    expressions.start(b, 2);
    for event in [
        Event {
            time: 0,
            kind: EventKind::PitchBend {
                channel: 1,
                value: 0.5,
            },
        },
        Event {
            time: 0,
            kind: EventKind::PitchBend {
                channel: 2,
                value: 0.5,
            },
        },
        Event {
            time: 0,
            kind: EventKind::Pressure {
                channel: 2,
                key: None,
                value: 0.5,
            },
        },
        cc(2, 74, 127),
    ] {
        expressions.handle(&event, &voices);
    }
    // On a member channel: only its notes. The plugin sees CC 121 too.
    assert!(!expressions.handle(&cc(2, 121, 0), &voices));
    let reset = expressions.get(b);
    assert_eq!(
        (reset.tuning, reset.pressure, reset.brightness),
        (0.0, 0.0, 0.5)
    );
    assert_eq!(expressions.get(a).tuning, 24.0);
    // On the master: the whole zone, and new notes start neutral.
    assert!(!expressions.handle(&cc(0, 121, 0), &voices));
    assert_eq!(expressions.get(a).tuning, 0.0);
    let c = voices.note_on(voice(64, 1, -1)).slot;
    expressions.start(c, 1);
    assert_eq!(expressions.get(c).tuning, 0.0);
    // Without MPE, polyphonic pressure on that channel resets.
    let mut plain = NoteExpressions::new(4);
    let mut voices = VoiceAllocator::new(4);
    let d = voices.note_on(voice(60, 5, -1)).slot;
    plain.start(d, 5);
    plain.handle(
        &Event {
            time: 0,
            kind: EventKind::Pressure {
                channel: 5,
                key: Some(60),
                value: 0.9,
            },
        },
        &voices,
    );
    assert!(!plain.handle(&cc(5, 121, 0), &voices));
    assert_eq!(plain.get(d).pressure, 0.0);
}

#[test]
fn changes_are_reported_once_and_new_voices_are_not_changes() {
    let mut voices = VoiceAllocator::new(4);
    let mut expressions = NoteExpressions::new(4).with_mpe(Mpe::default());
    assert!(expressions.take_zone_change(), "the zones were set");
    assert!(!expressions.take_zone_change());
    let a = voices.note_on(voice(60, 1, -1)).slot;
    expressions.start(a, 1);
    let b = voices.note_on(voice(62, 2, -1)).slot;
    expressions.start(b, 2);
    let mut changed: Vec<(usize, f32)> = Vec::with_capacity(8);
    expressions.take_changes(|slot, expression| changed.push((slot, expression.tuning)));
    assert!(changed.is_empty(), "starting a voice isn't a change");
    expressions.handle(
        &Event {
            time: 0,
            kind: EventKind::PitchBend {
                channel: 2,
                value: 0.5,
            },
        },
        &voices,
    );
    nova_alloc_check::assert_no_alloc(|| {
        expressions.take_changes(|slot, expression| changed.push((slot, expression.tuning)))
    });
    assert_eq!(changed, [(b, 24.0)]);
    changed.clear();
    expressions.take_changes(|slot, expression| changed.push((slot, expression.tuning)));
    assert!(changed.is_empty(), "reported once");
    rpn(&mut expressions, &voices, 0, 6, 4, 0);
    assert!(expressions.take_zone_change(), "a configuration message");
}
