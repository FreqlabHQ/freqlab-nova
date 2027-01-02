use super::*;

fn note(time: u32, note_id: i32, channel: i16, key: i16, velocity: f64) -> HostNote {
    HostNote {
        time,
        note_id,
        port_index: 0,
        channel,
        key,
        velocity,
    }
}

fn expression(
    expression: NoteExpression,
    note_id: i32,
    channel: i16,
    key: i16,
    value: f64,
) -> OutputEvent<'static> {
    OutputEvent::NoteExpression(NoteExpressionEvent {
        time: 5,
        expression,
        note_id,
        port_index: 0,
        channel,
        key,
        value,
    })
}

fn convert(out: &mut NoteOut, event: OutputEvent<'_>) -> Vec<(u16, u32, NoteMessage)> {
    let mut messages = Vec::new();
    out.convert(&event, |port, time, message| {
        messages.push((port, time, message))
    });
    messages
}

fn midi1(bytes: [u8; 3]) -> NoteMessage {
    NoteMessage::Midi1(bytes)
}

#[test]
fn notes_go_out_as_notes_and_a_voices_end_closes_only_a_note_still_on() {
    let mut out = NoteOut::new(NoteOutput::default());
    assert_eq!(
        convert(&mut out, OutputEvent::NoteOn(note(1, 7, 0, 60, 1.0))),
        vec![(0, 1, midi1([0x90, 60, 127]))]
    );
    // The voice ends while the key is held: its note off is sent.
    assert_eq!(
        convert(&mut out, OutputEvent::NoteEnd(note(2, 7, -1, -1, 0.0))),
        vec![(0, 2, midi1([0x80, 60, 0]))]
    );
    // Released first: the end sends nothing, and can't cut a new note on the key.
    convert(&mut out, OutputEvent::NoteOn(note(3, 8, 0, 62, 1.0)));
    assert_eq!(
        convert(&mut out, OutputEvent::NoteOff(note(4, 8, 0, 62, 0.5))),
        vec![(0, 4, midi1([0x80, 62, 64]))]
    );
    convert(&mut out, OutputEvent::NoteOn(note(5, 9, 0, 62, 1.0)));
    assert!(convert(&mut out, OutputEvent::NoteEnd(note(6, 8, 0, 62, 0.0))).is_empty());
}

#[test]
fn a_choke_ends_its_note_and_a_channel_choke_silences_the_channel() {
    let mut out = NoteOut::new(NoteOutput::default());
    convert(&mut out, OutputEvent::NoteOn(note(0, -1, 2, 64, 1.0)));
    assert_eq!(
        convert(&mut out, OutputEvent::NoteChoke(note(1, -1, 2, 64, 0.0))),
        vec![(0, 1, midi1([0x82, 64, 0]))]
    );
    // Nothing held there any more.
    assert!(convert(&mut out, OutputEvent::NoteChoke(note(2, -1, 2, 64, 0.0))).is_empty());
    assert_eq!(
        convert(&mut out, OutputEvent::NoteChoke(note(3, -1, 5, -1, 0.0))),
        vec![(0, 3, midi1([0xb5, 120, 0]))]
    );
    assert_eq!(
        convert(&mut out, OutputEvent::NoteChoke(note(4, -1, -1, -1, 0.0))).len(),
        16
    );
}

#[test]
fn expressions_go_out_on_the_notes_channel_as_midi_1() {
    let mut out = NoteOut::new(NoteOutput::default());
    convert(&mut out, OutputEvent::NoteOn(note(0, 3, 4, 60, 1.0)));
    let by_id = |kind, value| expression(kind, 3, -1, -1, value);
    let sent = |out: &mut NoteOut, event| {
        convert(out, event)
            .into_iter()
            .map(|(_, _, message)| message)
            .collect::<Vec<_>>()
    };
    // The note's ID finds its channel and key.
    assert_eq!(
        sent(&mut out, by_id(NoteExpression::Pressure, 1.0)),
        vec![midi1([0xa4, 60, 127])]
    );
    // A whole tone up over the default ±2 semitones: full bend.
    assert_eq!(
        sent(&mut out, by_id(NoteExpression::Tuning, 2.0)),
        vec![midi1([0xe4, 0x7f, 0x7f])]
    );
    assert_eq!(
        sent(&mut out, by_id(NoteExpression::Brightness, 1.0)),
        vec![midi1([0xb4, 74, 127])]
    );
    assert_eq!(
        sent(&mut out, by_id(NoteExpression::Volume, 0.0)),
        vec![midi1([0xb4, 7, 0])]
    );
    assert_eq!(
        sent(&mut out, by_id(NoteExpression::Pan, 1.0)),
        vec![midi1([0xb4, 10, 127])]
    );
    assert_eq!(
        sent(&mut out, by_id(NoteExpression::Expression, 1.0)),
        vec![midi1([0xb4, 11, 127])]
    );
    assert_eq!(
        sent(&mut out, by_id(NoteExpression::Vibrato, 1.0)),
        vec![midi1([0xb4, 77, 127])]
    );
    // A note ID that isn't held, with no key: nowhere to send it.
    assert!(
        sent(
            &mut out,
            expression(NoteExpression::Pressure, 99, -1, -1, 1.0)
        )
        .is_empty()
    );
}

#[test]
fn mpe_output_uses_channel_pressure_and_a_wide_bend() {
    let mut out = NoteOut::new(NoteOutput {
        midi2: false,
        mpe: true,
    });
    let sent: Vec<NoteMessage> = [
        expression(NoteExpression::Pressure, -1, 1, 60, 1.0),
        expression(NoteExpression::Tuning, -1, 1, 60, -48.0),
    ]
    .into_iter()
    .flat_map(|event| convert(&mut out, event))
    .map(|(_, _, message)| message)
    .collect();
    assert_eq!(sent, vec![midi1([0xd1, 127, 0]), midi1([0xe1, 0, 0])]);
}

#[test]
fn midi2_carries_full_velocities_and_per_note_expressions() {
    let mut out = NoteOut::new(NoteOutput {
        midi2: true,
        mpe: false,
    });
    let on = convert(&mut out, OutputEvent::NoteOn(note(0, 1, 3, 60, 0.5)));
    assert_eq!(
        on,
        vec![(
            0,
            0,
            ump(midi2::note_on(0, 3, 60, 32_768, midi2::Attribute::None))
        )]
    );
    let sent = |out: &mut NoteOut, event| convert(out, event)[0].2;
    assert_eq!(
        sent(
            &mut out,
            expression(NoteExpression::Brightness, 1, -1, -1, 1.0)
        ),
        ump(midi2::registered_per_note_controller(
            0,
            3,
            60,
            74,
            u32::MAX
        ))
    );
    assert_eq!(
        sent(
            &mut out,
            expression(NoteExpression::Tuning, 1, -1, -1, 24.0)
        ),
        ump(midi2::per_note_pitch_bend(0, 3, 60, midi2::bend_value(0.5)))
    );
    assert_eq!(
        sent(
            &mut out,
            expression(NoteExpression::Pressure, 1, -1, -1, 0.0)
        ),
        ump(midi2::poly_pressure(0, 3, 60, 0))
    );
    // A channel-wide expression stays channel-wide.
    assert_eq!(
        sent(
            &mut out,
            expression(NoteExpression::Expression, -1, 3, -1, 1.0)
        ),
        ump(midi2::control_change(0, 3, 11, u32::MAX))
    );
    assert_eq!(
        sent(&mut out, OutputEvent::NoteChoke(note(9, 1, -1, -1, 0.0))),
        ump(midi2::note_off(0, 3, 60, 0, midi2::Attribute::None))
    );
}

#[test]
fn a_full_table_still_sends_notes() {
    let mut out = NoteOut::new(NoteOutput::default());
    for index in 0..(HELD_NOTES as i32 + 10) {
        let sent = convert(
            &mut out,
            OutputEvent::NoteOn(note(0, index, (index % 16) as i16, 60, 1.0)),
        );
        assert_eq!(sent.len(), 1);
    }
}
