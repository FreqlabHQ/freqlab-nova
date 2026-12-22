//! Nova Arp offline: notes in, arpeggiated notes out.

use nova::plugin::offline::OfflineRunner;
use nova::prelude::{Event, EventKind, Transport};
use nova_arp::{Arp, Pattern, nova_generated::PLUGIN};

const SR: f64 = 48_000.0;
const BLOCK: usize = 512;
/// 1/16 at 120 BPM.
const STEP: usize = 6_000;

fn on(time: u32, key: u8) -> Event {
    Event {
        time,
        kind: EventKind::NoteOn {
            key,
            channel: 0,
            velocity: 0.9,
            note_id: -1,
            port: 0,
        },
    }
}

fn runner(params: &[(&str, f64)]) -> OfflineRunner<Arp> {
    let mut runner = OfflineRunner::<Arp>::new(&PLUGIN, SR, BLOCK, 2);
    for (key, value) in params {
        assert!(runner.set_param(key, *value), "{key}");
    }
    runner
}

/// Runs `blocks` blocks, `first` delivered in the first; returns `(absolute sample, key)` of
/// every note-on and the number of note-offs.
fn play(
    runner: &mut OfflineRunner<Arp>,
    first: &[Event],
    blocks: usize,
) -> (Vec<(usize, u8)>, usize) {
    let mut ons = Vec::new();
    let mut offs = 0;
    for block in 0..blocks {
        let mut audio = vec![vec![0.0; BLOCK]; 2];
        runner.process_block(&mut audio, if block == 0 { first } else { &[] });
        for event in runner.sent_notes() {
            match event.kind {
                EventKind::NoteOn { key, .. } => {
                    ons.push((block * BLOCK + event.time as usize, key))
                }
                EventKind::NoteOff { .. } => offs += 1,
                _ => {}
            }
        }
    }
    (ons, offs)
}

fn keys(ons: &[(usize, u8)]) -> Vec<u8> {
    ons.iter().map(|(_, key)| *key).collect()
}

#[test]
fn is_a_note_effect_with_midi_in_and_out() {
    assert_eq!(PLUGIN.kind, nova::plugin::PluginKind::NoteEffect);
    assert!(PLUGIN.midi_input && PLUGIN.midi_output);
}

#[test]
fn up_mode_steps_through_the_held_chord_at_the_rate() {
    let mut runner = runner(&[]);
    let (ons, offs) = play(&mut runner, &[on(0, 64), on(0, 60), on(0, 67)], 80);
    assert_eq!(&keys(&ons)[..6], &[60, 64, 67, 60, 64, 67]);
    // One step per 1/16 at the tempo parameter's 120 BPM.
    assert_eq!(ons[1].0 - ons[0].0, STEP);
    assert!(offs >= ons.len() - 1, "every note is released");
}

#[test]
fn down_up_down_and_octaves() {
    let chord = [on(0, 60), on(0, 64), on(0, 67)];
    let (ons, _) = play(&mut runner(&[("mode", 1.0)]), &chord, 40);
    assert_eq!(&keys(&ons)[..3], &[67, 64, 60]);
    let (ons, _) = play(&mut runner(&[("mode", 2.0)]), &chord, 60);
    assert_eq!(&keys(&ons)[..6], &[60, 64, 67, 64, 60, 64]);
    let (ons, _) = play(&mut runner(&[("octaves", 2.0)]), &chord, 60);
    assert_eq!(&keys(&ons)[..6], &[60, 64, 67, 72, 76, 79]);
}

#[test]
fn pattern_mode_follows_the_plugin_data() {
    let mut runner = runner(&[("mode", 3.0)]);
    let data = serde_json::json!({ "pattern": [0, 12, null, 7] });
    runner.set_data(data.as_object().unwrap());
    let (ons, _) = play(&mut runner, &[on(0, 48)], 60);
    // The rest skips a step: 48, 60, (rest), 55, 48, 60...
    assert_eq!(&keys(&ons)[..5], &[48, 60, 55, 48, 60]);
    assert_eq!(ons[2].0 - ons[1].0, 2 * STEP, "the rest keeps its time");
    assert_eq!(
        Pattern::from_data(data.as_object().unwrap()).unwrap().len,
        4
    );
}

#[test]
fn program_change_picks_the_mode() {
    let mut runner = runner(&[]);
    let change = Event {
        time: 0,
        kind: EventKind::ProgramChange {
            channel: 0,
            program: 1,
        },
    };
    let (ons, _) = play(&mut runner, &[change, on(0, 60), on(0, 64)], 30);
    assert_eq!(&keys(&ons)[..2], &[64, 60], "program 1 = Down");
}

#[test]
fn follows_the_host_tempo_and_passes_controllers_and_sysex_through() {
    let mut synced = runner(&[]);
    synced.set_transport(Some(Transport {
        playing: true,
        tempo: Some(60.0),
        position_beats: Some(0.0),
        ..Default::default()
    }));
    let (ons, _) = play(&mut synced, &[on(0, 60), on(0, 62)], 60);
    assert_eq!(ons[1].0 - ons[0].0, 2 * STEP, "60 BPM: twice as long");

    let mut runner = runner(&[]);
    runner.queue_sysex(3, &[0xf0, 0x7d, 0x01, 0xf7]);
    let mut audio = vec![vec![0.0; BLOCK]; 2];
    runner.process_block(
        &mut audio,
        &[Event {
            time: 5,
            kind: EventKind::Control {
                channel: 0,
                controller: 1,
                value: 0.5,
            },
        }],
    );
    assert!(
        runner
            .sent_notes()
            .iter()
            .any(|e| matches!(e.kind, EventKind::Control { controller: 1, .. }))
    );
    let sysex: Vec<(u32, Vec<u8>)> = runner.sent_sysex().map(|(t, d)| (t, d.to_vec())).collect();
    assert_eq!(sysex, vec![(3, vec![0xf0, 0x7d, 0x01, 0xf7])]);
}

#[test]
fn releasing_everything_stops_the_arpeggio() {
    let mut runner = runner(&[]);
    let off = Event {
        time: 100,
        kind: EventKind::NoteOff {
            key: Some(60),
            channel: Some(0),
            velocity: 0.0,
            note_id: -1,
            port: 0,
        },
    };
    let (ons, offs) = play(&mut runner, &[on(0, 60), off], 40);
    assert_eq!(ons.len(), 1, "one step played");
    assert_eq!(offs, 1);
}

#[test]
fn long_sysex_passes_through_whole() {
    let mut runner = runner(&[]);
    let mut message = vec![0x11_u8; 2_000];
    message[0] = 0xf0;
    *message.last_mut().unwrap() = 0xf7;
    assert!(runner.queue_sysex(7, &message));
    assert!(runner.queue_sysex(9, &[0xf0, 0x7d, 0xf7]));
    runner.process_block(&mut vec![vec![0.0; BLOCK]; 2], &[]);
    let sent: Vec<(u32, Vec<u8>)> = runner
        .sent_sysex()
        .map(|(time, data)| (time, data.to_vec()))
        .collect();
    assert_eq!(sent, [(7, message), (9, vec![0xf0, 0x7d, 0xf7])]);
}

#[test]
fn a_state_load_releases_the_sounding_note() {
    let mut runner = runner(&[]);
    // One block: the first step's note is on and its gate has not run out.
    let (ons, offs) = play(&mut runner, &[on(0, 60)], 1);
    assert_eq!((keys(&ons), offs), (vec![60], 0));

    runner.load_state(&[("mode", 1.0)]);
    runner.process_block(&mut vec![vec![0.0; BLOCK]; 2], &[]);
    let released: Vec<(u32, Option<u8>)> = runner
        .sent_notes()
        .iter()
        .filter_map(|event| match event.kind {
            EventKind::NoteOff { key, .. } => Some((event.time, key)),
            _ => None,
        })
        .collect();
    assert_eq!(
        released,
        [(0, Some(60))],
        "one note-off, at the block's start"
    );

    let (ons, offs) = play(&mut runner, &[], 20);
    assert_eq!((ons.len(), offs), (0, 0), "nothing held, nothing more sent");
}
