//! MIDI input conversion end to end: release velocity and polyphonic aftertouch from
//! MIDI 1.0, MIDI 2.0 and CLAP notes, and an MPE stream made with `nova_midi::mpe`
//! (zone configuration, bend ranges, member channels from its `ChannelAssigner`) driving
//! `NoteExpressions` voice by voice.

use nova_plugin::__private::nova_plugin_api::{HostNote, InputEvent, Midi2Event, MidiEvent};
use nova_plugin::events::{from_input, from_midi, from_midi2};
use nova_plugin::midi::mpe::{ChannelAssigner, Zone, configure_zone, pitch_bend_range};
use nova_plugin::{Event, EventKind, Mpe, NoteExpressions, VoiceAllocator, VoiceId};

#[expect(
    clippy::expect_used,
    reason = "a test helper: every test passes a channel message"
)]
fn midi(data: [u8; 3]) -> Event {
    from_midi(&MidiEvent {
        time: 0,
        port_index: 0,
        data,
    })
    .expect("a channel message")
}

#[expect(
    clippy::expect_used,
    reason = "a test helper: every test passes a channel-voice packet"
)]
fn ump(word0: u32, word1: u32) -> Event {
    from_midi2(&Midi2Event {
        time: 0,
        port_index: 0,
        data: [word0, word1, 0, 0],
    })
    .expect("a channel-voice packet")
}

#[test]
fn release_velocity_arrives_from_every_source() {
    let EventKind::NoteOff {
        velocity,
        key: Some(60),
        channel: Some(2),
        ..
    } = midi([0x82, 60, 64]).kind
    else {
        panic!("note off");
    };
    assert!((velocity - 64.0 / 127.0).abs() < 1e-6, "{velocity}");
    // MIDI 2.0: 16-bit release velocity.
    let EventKind::NoteOff { velocity, .. } = ump(0x4080_3c00, 0x4000_0000).kind else {
        panic!("note off");
    };
    assert!(
        (velocity - 0x4000 as f32 / 0xffff as f32).abs() < 1e-4,
        "{velocity}"
    );
    // CLAP note off.
    let note = HostNote {
        time: 0,
        note_id: 7,
        port_index: 0,
        channel: 0,
        key: 60,
        velocity: 0.25,
    };
    assert!(matches!(
        from_input(&InputEvent::NoteOff(note)),
        Some(Event { kind: EventKind::NoteOff { velocity, note_id: 7, .. }, .. }) if velocity == 0.25
    ));
}

#[test]
fn poly_aftertouch_is_pressure_on_its_key() {
    assert_eq!(
        midi([0xa3, 61, 127]),
        Event {
            time: 0,
            kind: EventKind::Pressure {
                channel: 3,
                key: Some(61),
                value: 1.0
            }
        }
    );
    assert_eq!(
        ump(0x40a3_3d00, u32::MAX),
        Event {
            time: 0,
            kind: EventKind::Pressure {
                channel: 3,
                key: Some(61),
                value: 1.0
            }
        }
    );
}

/// Plays MIDI 1.0 bytes into an allocator and expressions as a synth would: note ons
/// start voices, everything else goes to the expressions. Returns each note's slot.
fn play(
    voices: &mut VoiceAllocator,
    expressions: &mut NoteExpressions,
    bytes: &[[u8; 3]],
) -> Vec<usize> {
    let mut slots = Vec::new();
    for &data in bytes {
        let event = midi(data);
        match event.kind {
            EventKind::NoteOn { key, channel, .. } => {
                let slot = voices
                    .note_on(VoiceId {
                        key,
                        channel,
                        note_id: -1,
                        port: 0,
                    })
                    .slot;
                expressions.start(slot, channel);
                slots.push(slot);
            }
            _ => {
                expressions.handle(&event, voices);
            }
        }
    }
    slots
}

#[test]
fn an_mpe_stream_from_nova_midi_moves_each_voice_alone() {
    for (zone, members) in [(Zone::Lower, 3), (Zone::Upper, 4)] {
        let mut voices = VoiceAllocator::new(8);
        let mut expressions = NoteExpressions::new(8).with_mpe(Mpe::default());
        let mut assigner = ChannelAssigner::new(zone, members);
        // Configure the zone, then a 24-semitone member bend range on the first member.
        let mut setup: Vec<[u8; 3]> = configure_zone(zone, members).to_vec();
        let first_member = match zone {
            Zone::Lower => 1,
            Zone::Upper => 14,
        };
        setup.extend(pitch_bend_range(first_member, 24, 0));
        play(&mut voices, &mut expressions, &setup);
        let mpe = expressions.mpe().unwrap();
        let configured = match zone {
            Zone::Lower => mpe.lower,
            Zone::Upper => mpe.upper,
        };
        assert_eq!(configured.members, members, "{zone:?}");
        assert_eq!(configured.bend_range, 24.0, "{zone:?}");

        // A chord, each note on the channel the assigner picks.
        let keys = [60u8, 64, 67];
        let channels: Vec<u8> = keys.iter().map(|&key| assigner.note_on(key)).collect();
        let notes: Vec<[u8; 3]> = keys
            .iter()
            .zip(&channels)
            .map(|(&key, &channel)| [0x90 | channel, key, 100])
            .collect();
        let slots = play(&mut voices, &mut expressions, &notes);
        let mut distinct = channels.clone();
        distinct.dedup();
        assert_eq!(distinct.len(), 3, "one channel per note: {channels:?}");

        // Bend the middle note's channel a quarter up (+6 of 24), press the last one.
        let bend: u16 = 8192 + 2048;
        play(
            &mut voices,
            &mut expressions,
            &[
                [0xe0 | channels[1], (bend & 0x7f) as u8, (bend >> 7) as u8],
                [0xd0 | channels[2], 127, 0],
            ],
        );
        assert_eq!(expressions.get(slots[0]).tuning, 0.0, "{zone:?}");
        assert_eq!(expressions.get(slots[1]).tuning, 6.0, "{zone:?}");
        assert_eq!(expressions.get(slots[2]).pressure, 1.0, "{zone:?}");
        assert_eq!(expressions.get(slots[0]).pressure, 0.0, "{zone:?}");

        // The master channel moves the whole zone by the master range (2).
        let master = zone.master();
        play(
            &mut voices,
            &mut expressions,
            &[[0xe0 | master, 0x7f, 0x7f]],
        );
        assert!(
            (expressions.get(slots[0]).tuning - 2.0).abs() < 1e-3,
            "{zone:?}"
        );
        assert!(
            (expressions.get(slots[1]).tuning - 8.0).abs() < 1e-3,
            "{zone:?}"
        );
    }
}
