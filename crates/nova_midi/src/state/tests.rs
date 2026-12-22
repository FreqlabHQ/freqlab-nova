use super::*;

fn everything(data_control: u8) -> ReportSelection {
    ReportSelection {
        data_control,
        system: 0x7f,
        channel_controllers: 0x7f,
        notes: 0x7f,
    }
}

fn collect(
    state: &MidiState,
    selection: ReportSelection,
    protocol: Protocol,
    channel: Option<u8>,
) -> Vec<Reported> {
    let selection = MidiState::supported(selection, protocol, channel);
    let mut out = Vec::new();
    state.report(selection, protocol, channel, |message| out.push(message));
    out
}

fn midi1(messages: &[[u8; 3]]) -> Vec<Reported> {
    messages
        .iter()
        .map(|bytes| Reported::Midi1(*bytes))
        .collect()
}

#[test]
fn a_midi1_report_follows_the_spec_order_with_only_non_default_values() {
    let mut state = MidiState::new(0);
    for piece in 0..8u8 {
        state.feed_midi1([0xf1, (piece << 4) | piece, 0]);
    }
    for bytes in [
        [0xf2, 0x10, 0x02], // song position 0x110
        [0xf3, 9, 0],       // song select
        [0xb0, 7, 90],      // volume, away from its default of 100
        [0xb0, 10, 64],     // pan at its default: not reported
        [0xb1, 74, 33],
        [0xb0, 101, 0], // RPN 0 (bend range) = 12 semitones
        [0xb0, 100, 0],
        [0xb0, 6, 12],
        [0xb0, 38, 0],
        [0xb0, 99, 2], // NRPN 300 = 1000
        [0xb0, 98, 44],
        [0xb0, 6, 7],
        [0xb0, 38, 104],
        [0xb0, 0, 1], // bank 1/2, program 5
        [0xb0, 32, 2],
        [0xc0, 5, 0],
        [0xd0, 40, 0],
        [0xe0, 0x10, 0x50],
        [0x90, 60, 100],
        [0x90, 64, 80],
        [0x90, 67, 70],
        [0x80, 67, 0], // released: not reported
        [0xa0, 60, 50],
    ] {
        state.feed_midi1(bytes);
    }
    assert_eq!(
        state.time_code(),
        Some([0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77])
    );
    assert_eq!(state.program(0), Some((5, Some((1, 2)))));
    assert_eq!(
        state.parameter(0, true, 0, 0),
        Some(scale_up(12 << 7, 14, 32))
    );
    assert_eq!(state.note_velocity(0, 64), Some(scale_up(80, 7, 16) as u16));
    assert_eq!(state.note_velocity(0, 67), None);

    let report = collect(
        &state,
        everything(report::NON_DEFAULT),
        Protocol::Midi1,
        None,
    );
    let mut expected = midi1(&[
        [0xf1, 0x00, 0],
        [0xf1, 0x11, 0],
        [0xf1, 0x22, 0],
        [0xf1, 0x33, 0],
        [0xf1, 0x44, 0],
        [0xf1, 0x55, 0],
        [0xf1, 0x66, 0],
        [0xf1, 0x77, 0],
        [0xf2, 0x10, 0x02],
        [0xf3, 9, 0],
        // Channel 1: bend, controllers, RPNs then NRPNs (the null function after each
        // list), bank and program, pressure, notes, poly pressure.
        [0xe0, 0x10, 0x50],
        [0xb0, 7, 90],
        [0xb0, 101, 0],
        [0xb0, 100, 0],
        [0xb0, 6, 12],
        [0xb0, 38, 0],
        [0xb0, 101, 127],
        [0xb0, 100, 127],
        [0xb0, 99, 2],
        [0xb0, 98, 44],
        [0xb0, 6, 7],
        [0xb0, 38, 104],
        [0xb0, 101, 127],
        [0xb0, 100, 127],
        [0xb0, 0, 1],
        [0xb0, 32, 2],
        [0xc0, 5, 0],
        [0xd0, 40, 0],
        [0x90, 60, 100],
        [0x90, 64, 80],
        [0xa0, 60, 50],
        // Channel 2.
        [0xb1, 74, 33],
    ]);
    // Every note on reported, switched off before the end.
    expected.extend(midi1(&[[0x80, 60, 0], [0x80, 64, 0]]));
    assert_eq!(report, expected);

    // A channel request: that channel only, no system messages.
    let report = collect(
        &state,
        everything(report::NON_DEFAULT),
        Protocol::Midi1,
        Some(1),
    );
    assert_eq!(report, midi1(&[[0xb1, 74, 33]]));
    // No data: nothing, but the reply still names what would be sent.
    assert!(collect(&state, everything(report::NO_DATA), Protocol::Midi1, None).is_empty());
}

#[test]
fn what_a_report_can_hold_depends_on_the_protocol_and_address() {
    let asked = everything(report::FULL);
    let midi1 = MidiState::supported(asked, Protocol::Midi1, None);
    assert_eq!(
        (midi1.system, midi1.channel_controllers, midi1.notes),
        (0x07, 0x3f, report::NOTES | report::POLY_PRESSURE),
        "no per-note bend in MIDI 1.0, no per-note controllers kept"
    );
    let midi2 = MidiState::supported(asked, Protocol::Midi2, Some(3));
    assert_eq!(
        midi2.system, 0,
        "system messages only for the function block"
    );
    assert_eq!(
        midi2.notes,
        report::NOTES | report::POLY_PRESSURE | report::PER_NOTE_PITCH_BEND
    );
    // Never more than was asked for.
    let some = ReportSelection {
        data_control: 1,
        system: report::SONG_SELECT,
        channel_controllers: report::PROGRAM_CHANGE,
        notes: 0,
    };
    assert_eq!(MidiState::supported(some, Protocol::Midi2, None), some);
}

#[test]
fn a_midi2_report_keeps_full_resolution() {
    let mut state = MidiState::new(2);
    let group = 0x0200_0000;
    // Note on, channel 3, key 60, velocity 0x1234, attribute type 3 (pitch 7.9) 0x5678.
    state.feed_ump(&[0x4093_3c03 | group, 0x1234_5678]);
    // Per-note bend on key 60, registered controller 0/0, assignable 1/2.
    state.feed_ump(&[0x4063_3c00 | group, 0x9000_0000]);
    state.feed_ump(&[0x4023_0000 | group, 0x1800_0000]);
    state.feed_ump(&[0x4033_0102 | group, 77]);
    // Relative assignable: +3, then -100 clamps at 0.
    state.feed_ump(&[0x4053_0102 | group, 3]);
    assert_eq!(state.parameter(3, false, 1, 2), Some(80));
    state.feed_ump(&[0x4053_0102 | group, (-100_i32) as u32]);
    assert_eq!(state.parameter(3, false, 1, 2), Some(0));
    state.feed_ump(&[0x4033_0102 | group, 77]);
    // Program 9 with bank 4/5, controller 74, pressure, bend.
    state.feed_ump(&[0x40c3_0001 | group, 0x0900_0405]);
    state.feed_ump(&[0x40b3_4a00 | group, 0xdead_beef]);
    state.feed_ump(&[0x40d3_0000 | group, 0x4000_0000]);
    state.feed_ump(&[0x40e3_0000 | group, 0x7000_0000]);
    // Another group's packet is someone else's.
    state.feed_ump(&[0x40b3_0700, 0]);
    // Utility and data packets leave no state.
    state.feed_ump(&[0x0010_0000]);
    state.feed_ump(&[0x3001_0100, 0]);

    let ump = |word0: u32, word1: u32| Reported::Ump([word0 | group, word1]);
    let report = collect(
        &state,
        everything(report::NON_DEFAULT),
        Protocol::Midi2,
        Some(3),
    );
    assert_eq!(
        report,
        vec![
            ump(0x40e3_0000, 0x7000_0000),
            ump(0x40b3_4a00, 0xdead_beef),
            ump(0x4023_0000, 0x1800_0000),
            ump(0x4033_0102, 77),
            ump(0x40c3_0001, 0x0900_0405),
            ump(0x40d3_0000, 0x4000_0000),
            ump(0x4093_3c03, 0x1234_5678),
            ump(0x4063_3c00, 0x9000_0000),
            ump(0x4083_3c00, 0),
        ]
    );
    // Per-note management with S set resets the note's per-note controllers.
    state.feed_ump(&[0x40f3_3c01 | group, 0]);
    assert_eq!(state.note_pitch_bend(3, 60), 0x8000_0000);
}

#[test]
fn midi1_input_reports_as_midi2_and_system_messages_as_type_1() {
    let mut state = MidiState::new(0);
    state.feed_midi1([0xb5, 7, 127]);
    state.feed_midi1([0xf3, 4, 0]);
    let selection = ReportSelection {
        data_control: report::NON_DEFAULT,
        system: report::SONG_SELECT,
        channel_controllers: report::CONTROL_CHANGE,
        notes: 0,
    };
    assert_eq!(
        collect(&state, selection, Protocol::Midi2, None),
        vec![
            Reported::Ump([0x10f3_0400, 0]),
            Reported::Ump([0x40b5_0700, u32::MAX]),
        ]
    );
}

#[test]
fn a_full_report_lists_everything_and_resets_clear_state() {
    let mut state = MidiState::new(0);
    state.feed_midi1([0x90, 60, 100]);
    let report = collect(&state, everything(report::FULL), Protocol::Midi1, Some(0));
    // Bend, 112 controllers (0–119 without bank select, data entry and (N)RPN select),
    // program, pressure, 128 note states, 128 poly pressures, then one note off.
    assert_eq!(report.len(), 1 + 112 + 1 + 1 + 128 + 128 + 1);
    assert_eq!(report[0], Reported::Midi1([0xe0, 0, 64]), "centred bend");
    assert!(
        report.contains(&Reported::Midi1([0xb0, 7, 100])),
        "default volume"
    );
    assert!(report.contains(&Reported::Midi1([0x90, 60, 100])));
    assert!(
        report.contains(&Reported::Midi1([0x80, 61, 0])),
        "inactive notes as offs"
    );
    // Full system report: all eight quarter frames even before any arrived.
    let selection = ReportSelection {
        data_control: report::FULL,
        system: report::MTC_QUARTER_FRAME,
        ..ReportSelection::default()
    };
    assert_eq!(collect(&state, selection, Protocol::Midi1, None).len(), 8);

    // All Notes Off, Reset All Controllers, then reset.
    state.feed_midi1([0xb0, 1, 99]);
    state.feed_midi1([0xb0, 7, 20]);
    state.feed_midi1([0xb0, 123, 0]);
    assert_eq!(state.note_velocity(0, 60), None);
    state.feed_midi1([0xb0, 101, 0]);
    state.feed_midi1([0xb0, 100, 5]);
    state.feed_midi1([0xb0, 121, 0]);
    assert_eq!(state.controller(0, 1), 0, "modulation reset");
    assert_eq!(state.controller(0, 7), scale_up(20, 7, 32), "volume kept");
    // The reset deselected RPN 5: data entry after it sets nothing.
    state.feed_midi1([0xb0, 6, 64]);
    assert_eq!(state.parameter(0, true, 0, 5), None);
    state.reset();
    assert_eq!(state.controller(0, 7), scale_up(100, 7, 32));
    assert_eq!(state.program(0), None);
}

#[test]
fn feeding_and_reporting_dont_allocate() {
    let mut state = MidiState::new(0);
    nova_alloc_check::assert_no_alloc(|| {
        state.feed_midi1([0x90, 60, 100]);
        state.feed_ump(&[0x40b0_0100, 7]);
        let mut count = 0;
        state.report(everything(report::FULL), Protocol::Midi2, None, |_| {
            count += 1
        });
        assert!(count > 0);
        state.reset();
    });
    assert_eq!(state.note_velocity(0, 60), None);
    assert_eq!(state.controller(0, 1), 0);
}

#[test]
fn a_reset_forgets_everything_but_the_group() {
    let mut state = MidiState::new(3);
    state.feed_ump(&[0x2390_3c64]);
    for bytes in [
        [0xb0, 101, 0],
        [0xb0, 100, 0],
        [0xb0, 6, 12],
        [0xf1, 0x13, 0],
        [0xf2, 1, 2],
        [0xf3, 9, 0],
    ] {
        state.feed_midi1(bytes);
    }
    assert_eq!(
        state.parameter(0, true, 0, 0),
        Some(scale_up(12 << 7, 14, 32))
    );
    state.reset();
    assert_eq!(state.parameter(0, true, 0, 0), None);
    assert_eq!((state.song_position(), state.song()), (None, None));
    // A data entry after the reset has no parameter selected to land on.
    state.feed_midi1([0xb0, 6, 5]);
    assert_eq!(state.parameter(0, true, 0, 0), None);
    // Still group 3.
    state.feed_ump(&[0x2390_3c64]);
    assert!(state.note_velocity(0, 60).is_some());
    state.feed_ump(&[0x2490_3e64]);
    assert_eq!(state.note_velocity(0, 62), None);
}
