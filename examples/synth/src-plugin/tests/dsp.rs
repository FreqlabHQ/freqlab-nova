//! Nova Synth tests: notes in, audio and note-end events out, run offline.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]

use nova::plugin::offline::{OfflineRunner, TimedEvent};
use nova::plugin::testing::peak;
use nova::prelude::{Event, EventKind};
use nova_synth::{NovaSynth, nova_generated::PLUGIN};

const SR: f64 = 48_000.0;

fn runner(params: &[(&str, f64)]) -> OfflineRunner<NovaSynth> {
    let mut runner = OfflineRunner::<NovaSynth>::new(&PLUGIN, SR, 256, 2);
    for (key, value) in params {
        assert!(runner.set_param(key, *value), "unknown param {key}");
    }
    // Let the level and cutoff smoothers settle on the test values.
    let _ = runner.render(&silence(4_800), &[], false);
    runner
}

fn silence(len: usize) -> Vec<Vec<f32>> {
    vec![vec![0.0; len]; 2]
}

fn on(sample: u64, key: u8) -> TimedEvent {
    TimedEvent::Note {
        sample,
        event: Event {
            time: 0,
            kind: EventKind::NoteOn {
                key,
                channel: 0,
                velocity: 1.0,
                note_id: -1,
                port: 0,
            },
        },
    }
}

fn off(sample: u64, key: u8) -> TimedEvent {
    TimedEvent::Note {
        sample,
        event: Event {
            time: 0,
            kind: EventKind::NoteOff {
                key: Some(key),
                channel: Some(0),
                velocity: 0.0,
                note_id: -1,
                port: 0,
            },
        },
    }
}

/// Frequency from rising zero crossings.
fn frequency(samples: &[f32]) -> f32 {
    let crossings: Vec<usize> = (1..samples.len())
        .filter(|&i| samples[i - 1] < 0.0 && samples[i] >= 0.0)
        .collect();
    let span = (crossings.last().unwrap() - crossings[0]) as f32;
    (crossings.len() - 1) as f32 * SR as f32 / span
}

const CLEAN: [(&str, f64); 4] = [
    ("wave", 0.0),
    ("cutoff", 18_000.0),
    ("resonance", 0.0),
    ("attack", 1.0),
];

#[test]
fn a4_plays_at_440_hz_and_is_silent_before_the_note() {
    let mut runner = runner(&CLEAN);
    let (output, _) = runner.render(&silence(24_000), &[on(4_800, 69)], false);
    assert!(
        peak(&output[0][..4_800]) < 1e-6,
        "silent before the note-on"
    );
    let held = &output[0][9_600..24_000];
    assert!(peak(held) > 0.05, "audible while held");
    let hz = frequency(held);
    assert!((hz - 440.0).abs() < 0.5, "measured {hz} Hz");
    assert_eq!(output[0], output[1], "mono voice on both channels");
}

#[test]
fn release_fades_out() {
    let params = [CLEAN.as_slice(), &[("release", 50.0)]].concat();
    let mut runner = runner(&params);
    let (output, _) = runner.render(&silence(48_000), &[on(0, 60), off(9_600, 60)], false);
    assert!(peak(&output[0][4_800..9_600]) > 0.05);
    // 50 ms release: well under the silence threshold 200 ms later.
    assert!(peak(&output[0][9_600 + 9_600..]) < 1e-3, "release finished");
}

/// Renders the same note block by block and checks a NoteEnd arrives.
fn runner_reported_during_render(params: &[(&str, f64)]) -> bool {
    let mut runner = runner(params);
    let mut block = silence(256);
    let note = Event {
        time: 0,
        kind: EventKind::NoteOn {
            key: 60,
            channel: 0,
            velocity: 1.0,
            note_id: 42,
            port: 0,
        },
    };
    runner.process_block(&mut block, &[note]);
    // Released by note ID alone (a CLAP host may send a wildcard key).
    let release = Event {
        time: 0,
        kind: EventKind::NoteOff {
            key: None,
            channel: Some(0),
            velocity: 0.0,
            note_id: 42,
            port: 0,
        },
    };
    let mut block = silence(256);
    runner.process_block(&mut block, &[release]);
    for _ in 0..200 {
        let mut block = silence(256);
        runner.process_block(&mut block, &[]);
        if let Some(end) = runner.sent_note_ends().iter().find(|end| end.key == 60) {
            assert_eq!(end.note_id, 42, "the host's note ID comes back");
            return true;
        }
    }
    false
}

#[test]
fn note_end_carries_the_note_id_after_release() {
    let params = [CLEAN.as_slice(), &[("release", 20.0)]].concat();
    assert!(runner_reported_during_render(&params));
}

#[test]
fn voice_limit_steals_and_reports_the_stolen_note() {
    let mut runner = runner(&[("voices", 2.0)]);
    let notes = [60, 64, 67].map(|key| Event {
        time: 0,
        kind: EventKind::NoteOn {
            key,
            channel: 0,
            velocity: 1.0,
            note_id: key as i32,
            port: 0,
        },
    });
    let mut block = silence(256);
    runner.process_block(&mut block, &notes);
    let ended: Vec<i32> = runner
        .sent_note_ends()
        .iter()
        .map(|end| end.note_id)
        .collect();
    assert_eq!(ended, vec![60], "the oldest note is stolen for the third");
}

#[test]
fn chords_sum_without_clipping_at_default_level() {
    let mut runner = runner(&[("voices", 16.0), ("wave", 1.0)]);
    let events: Vec<TimedEvent> = (48..64).map(|key| on(0, key)).collect();
    let (output, _) = runner.render(&silence(24_000), &events, false);
    let level = peak(&output[0]);
    assert!(level > 0.1 && level < 1.0, "16-note chord peak {level}");
    assert!(output[0].iter().all(|s| s.is_finite()));
}

#[test]
fn choke_silences_immediately() {
    let mut runner = runner(&CLEAN);
    let choke = TimedEvent::Note {
        sample: 9_600,
        event: Event {
            time: 0,
            kind: EventKind::Choke {
                key: None,
                channel: None,
                note_id: -1,
            },
        },
    };
    let (output, _) = runner.render(&silence(19_200), &[on(0, 60), choke], false);
    assert!(peak(&output[0][4_800..9_600]) > 0.05);
    assert_eq!(peak(&output[0][9_600..]), 0.0);
}

#[test]
fn resonance_stays_stable_across_the_cutoff_range() {
    let mut runner = runner(&[("resonance", 0.95), ("wave", 1.0), ("cutoff", 40.0)]);
    let sweep: Vec<TimedEvent> = (0..40)
        .map(|step| TimedEvent::Param {
            sample: step * 1_200,
            key: "cutoff".into(),
            value: 40.0 * 1.19_f64.powi(step as i32),
        })
        .chain([on(0, 36), on(0, 84)])
        .collect();
    let (output, _) = runner.render(&silence(48_000), &sweep, false);
    assert!(
        output[0].iter().all(|s| s.is_finite() && s.abs() < 4.0),
        "peak {}",
        peak(&output[0])
    );
}

#[test]
fn records_the_notes_signal() {
    let mut runner = runner(&CLEAN);
    let (_, recording) = runner.render(
        &silence(24_000),
        &[on(0, 60), on(0, 67), off(12_000, 60)],
        true,
    );
    let recording = recording.expect("recording");
    assert!(
        recording.signals.iter().any(|signal| signal.key == "notes"),
        "notes signal declared"
    );
    // 60 Hz of audio time over 0.5 s.
    assert!(
        recording.frames.len() >= 25,
        "{} frames",
        recording.frames.len()
    );
    let json = serde_json::to_value(&recording).unwrap();
    assert_eq!(json["plugin"], "com.freqlab.nova-synth");
}

#[test]
fn all_notes_off_releases_but_choke_cuts() {
    let params = [CLEAN.as_slice(), &[("release", 200.0)]].concat();
    let all_off = TimedEvent::Note {
        sample: 9_600,
        event: Event {
            time: 0,
            kind: EventKind::AllNotesOff { channel: None },
        },
    };
    let mut runner = runner(&params);
    let (released, _) = runner.render(&silence(19_200), &[on(0, 60), on(0, 64), all_off], false);
    // 50 ms after all-notes-off the 200 ms release is still sounding.
    assert!(
        peak(&released[0][12_000..12_480]) > 0.01,
        "release tail kept"
    );
    assert!(peak(&released[0][9_600 + 19_200 / 2..]) < peak(&released[0][9_600..9_700]));
}

#[test]
fn reports_its_release_as_the_tail() {
    use nova::prelude::{Dsp, Tail};
    let runner = runner(&[("release", 500.0)]);
    let Tail::Samples(samples) = runner.dsp().tail() else {
        panic!("finite tail")
    };
    // Twice the release (to about -80 dB) plus the steal fade.
    assert!((48_000..=48_400).contains(&samples), "{samples}");
}

#[test]
fn loading_a_state_stops_the_old_voices() {
    let mut runner = runner(&CLEAN);
    let (_, _) = runner.render(&silence(4_800), &[on(0, 60)], false);
    runner.load_state(&[("cutoff", 900.0)]);
    let (output, _) = runner.render(&silence(4_800), &[], false);
    assert_eq!(
        peak(&output[0]),
        0.0,
        "the old preset's note doesn't carry over"
    );
}

#[test]
fn process_does_not_allocate() {
    let mut runner = runner(&[("voices", 16.0)]);
    let notes: Vec<Event> = (40..60)
        .map(|key| Event {
            time: (key as u32 - 40) * 10,
            kind: EventKind::NoteOn {
                key,
                channel: 0,
                velocity: 0.8,
                note_id: -1,
                port: 0,
            },
        })
        .collect();
    let mut block = silence(256);
    check_no_alloc(|| runner.process_block(&mut block, &notes));
}

#[cfg(debug_assertions)]
fn check_no_alloc(f: impl FnOnce()) {
    nova::plugin::testing::assert_no_alloc(f);
}

#[cfg(not(debug_assertions))]
fn check_no_alloc(f: impl FnOnce()) {
    f();
}

#[test]
fn panic_message_stops_every_voice_and_voice_counts_reach_the_editor() {
    use nova::prelude::{Message, message_tag};
    let mut runner = runner(&CLEAN);
    let (_, _) = runner.render(&silence(4_800), &[on(0, 60), on(0, 64)], false);
    let counts: Vec<f32> = runner
        .take_editor_messages()
        .into_iter()
        .filter(|m| m.tag == message_tag("voices"))
        .map(|m| m.values[0])
        .collect();
    assert_eq!(counts.last(), Some(&2.0), "{counts:?}");
    runner.send_message(Message::new(message_tag("panic"), &[]));
    let (output, _) = runner.render(&silence(2_400), &[], false);
    assert_eq!(peak(&output[0]), 0.0, "panic silenced the voices");
}

#[test]
fn a_stolen_voice_fades_instead_of_clicking() {
    // One voice: the second note steals it while the first is at full level.
    let params = [CLEAN.as_slice(), &[("voices", 1.0)]].concat();
    let jump = |output: &[f32], from: usize, to: usize| {
        output[from..to]
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0_f32, f32::max)
    };
    let mut runner = runner(&params);
    let (output, _) = runner.render(&silence(9_600), &[on(0, 60), on(4_800, 72)], false);
    let steady = jump(&output[0], 2_400, 4_700);
    let at_steal = jump(&output[0], 4_790, 4_960);
    // The new note is an octave up with a 1 ms attack, so its steps are a few times the
    // old one's; cutting the old note dead would step by its whole level (~0.075).
    assert!(
        at_steal < steady * 5.0,
        "steal step {at_steal} vs steady {steady}"
    );
}

#[test]
fn resonance_is_heard_while_the_cutoff_stays_put() {
    // Two runs of one held note, cutoff steady in both; one raises the resonance after
    // the note has started.
    let render = |resonance: f64| {
        let mut runner = runner(&[("wave", 1.0), ("cutoff", 800.0), ("resonance", 0.0)]);
        let _ = runner.render(&silence(4_800), &[on(0, 45)], false);
        runner.set_param("resonance", resonance);
        runner.render(&silence(9_600), &[], false).0.remove(0)
    };
    let (flat, resonant) = (render(0.0), render(0.9));
    let difference = flat
        .iter()
        .zip(&resonant)
        .fold(0.0_f32, |most, (a, b)| most.max((a - b).abs()));
    assert!(
        difference > 0.01,
        "raising the resonance changed nothing ({difference})"
    );
}
