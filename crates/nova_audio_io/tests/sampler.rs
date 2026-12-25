//! `Sampler` plays sounds loaded from files at the notes' pitches, honours the files'
//! root keys, loops and key/velocity ranges, layers and steals voices, releases, and
//! never allocates on the audio thread.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

use nova_audio_io::{
    AudioFile, Instrument, LoopKind, Metadata, SampleLoop, Sampler, SamplerSound, WavFormat,
    write_wav_with,
};

mod common;

use common::scratch;

#[global_allocator]
static ALLOC: nova_alloc_check::CheckingAllocator = nova_alloc_check::CheckingAllocator;

const RATE: u32 = 48_000;

/// A 480 Hz sine (100 samples a cycle at 48 kHz), `frames` long, at `level`.
fn sine(frames: usize, level: f32) -> AudioFile {
    AudioFile {
        channels: vec![
            (0..frames)
                .map(|n| (std::f32::consts::TAU * n as f32 / 100.0).sin() * level)
                .collect(),
        ],
        sample_rate: RATE,
    }
}

/// Frequency from upward zero crossings.
fn pitch(samples: &[f32]) -> f64 {
    let crossings = samples
        .windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
        .count();
    crossings as f64 * f64::from(RATE) / samples.len() as f64
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |peak, x| peak.max(x.abs()))
}

/// Renders `blocks` blocks of 256 stereo frames, without allocating.
fn render(sampler: &mut Sampler, blocks: usize) -> Vec<f32> {
    let mut left = Vec::with_capacity(blocks * 256);
    for _ in 0..blocks {
        let mut block = [[0.0_f32; 256]; 2];
        nova_alloc_check::assert_no_alloc(|| sampler.render_adding(&mut block));
        assert_eq!(block[0], block[1], "a mono sound fills both channels");
        left.extend_from_slice(&block[0]);
    }
    left
}

#[test]
fn a_file_backed_sampler_plays_across_the_keyboard_without_allocating() {
    // Root key 69, looped over whole cycles, answering keys 60..=80 at full gain.
    let path = scratch("sine.wav");
    let metadata = Metadata {
        root_key: Some(69),
        loops: vec![SampleLoop {
            start: 1_000,
            end: 2_000,
            kind: LoopKind::Forward,
            play_count: 0,
        }],
        instrument: Some(Instrument {
            low_note: 60,
            high_note: 80,
            ..Instrument::default()
        }),
        ..Metadata::default()
    };
    write_wav_with(&path, &sine(4_800, 0.5), WavFormat::Float32, &metadata).unwrap();
    let sound = SamplerSound::from_file(&path)
        .unwrap()
        .with_envelope(0.0, 0.0, 1.0, 10.0);
    assert!(sound.applies_to(60, 100) && !sound.applies_to(59, 100));
    let mut sampler = Sampler::new(vec![sound], 4, f64::from(RATE));

    // The root key plays at the recorded pitch; six semitones up at √2 times it.
    for (note, expected) in [(69, 480.0), (75, 480.0 * 2f64.sqrt())] {
        nova_alloc_check::assert_no_alloc(|| sampler.note_on(note, 127));
        let out = render(&mut sampler, 40);
        let measured = pitch(&out[1_000..]);
        assert!(
            (measured - expected).abs() < 10.0,
            "note {note}: {measured} Hz"
        );
        nova_alloc_check::assert_no_alloc(|| sampler.note_off(note));
        render(&mut sampler, 10);
        assert_eq!(sampler.active_voices(), 0);
    }
    nova_alloc_check::assert_no_alloc(|| sampler.note_on(80, 127));
    let out = render(&mut sampler, 20);
    let up = pitch(&out[1_000..]);
    let expected = 480.0 * 2f64.powf(11.0 / 12.0);
    assert!((up - expected).abs() < 15.0, "{up} Hz vs {expected}");
    sampler.all_notes_off();
    render(&mut sampler, 10);

    // The loop holds the note far past the sample's 0.1 s; velocity scales it.
    sampler.note_on(69, 64);
    let held = render(&mut sampler, 100); // ~0.53 s
    let tail = &held[held.len() - 2_000..];
    assert!(
        (peak(tail) - 0.5 * 64.0 / 127.0).abs() < 0.01,
        "{}",
        peak(tail)
    );
    // Pitch bend moves sounding voices.
    nova_alloc_check::assert_no_alloc(|| sampler.set_pitch_bend(12.0));
    let bent = render(&mut sampler, 20);
    assert!((pitch(&bent[500..]) - 960.0).abs() < 15.0);
    sampler.set_pitch_bend(0.0);
    sampler.note_off(69);
    let released = render(&mut sampler, 10);
    assert!(peak(&released[released.len() - 256..]) < 1e-3);
    assert_eq!(sampler.active_voices(), 0);

    // Keys outside the range are silent.
    sampler.note_on(59, 127);
    assert_eq!(sampler.active_voices(), 0);
}

#[test]
fn layers_velocity_ranges_and_voice_stealing() {
    let soft = SamplerSound::new(sine(48_000, 0.25), 69).with_velocities(1, 63);
    let loud = SamplerSound::new(sine(48_000, 1.0), 69).with_velocities(64, 127);
    let octave = SamplerSound::new(sine(48_000, 0.5), 57).with_keys(69, 69);
    let mut sampler = Sampler::new(vec![soft, loud, octave], 2, f64::from(RATE));
    // Velocity 31: the soft layer, plus the octave layer on its key.
    sampler.note_on(69, 127 / 4);
    assert_eq!(sampler.active_voices(), 2);
    sampler.all_notes_off();
    render(&mut sampler, 20);
    // A sample tuned 50 cents sharp plays its root key 50 cents lower to sound in tune.
    let tuned = Metadata {
        root_key: Some(69),
        fine_tune_cents: 50.0,
        ..Metadata::default()
    };
    let mut sharp = Sampler::new(
        vec![SamplerSound::with_metadata(sine(48_000, 0.5), &tuned)],
        1,
        f64::from(RATE),
    );
    sharp.note_on(69, 127);
    let measured = pitch(&render(&mut sharp, 80));
    let expected = 480.0 * 2f64.powf(-0.5 / 12.0);
    assert!(
        (measured - expected).abs() < 4.0,
        "{measured} Hz vs {expected}"
    );
    // A one-shot ends by itself.
    let mut short = Sampler::new(vec![SamplerSound::new(sine(1_000, 0.5), 60)], 1, 48_000.0);
    short.note_on(60, 127);
    render(&mut short, 8);
    assert_eq!(short.active_voices(), 0);
    // With two voices, a third note takes the oldest.
    let mut sampler = Sampler::new(
        vec![SamplerSound::new(sine(48_000, 0.5), 60)],
        2,
        f64::from(RATE),
    );
    for note in [60, 62, 64] {
        nova_alloc_check::assert_no_alloc(|| sampler.note_on(note, 100));
        render(&mut sampler, 1);
    }
    assert_eq!(sampler.active_voices(), 2);
    sampler.note_off(60); // stolen: nothing to release
    assert_eq!(sampler.active_voices(), 2);
    // Velocity 0 is a note-off.
    sampler.note_on(62, 0);
    sampler.note_on(64, 0);
    render(&mut sampler, 20);
    assert_eq!(sampler.active_voices(), 0);
}

#[test]
fn pitch_bend_with_no_sound_loaded_is_harmless() {
    let mut empty = Sampler::new(vec![], 4, f64::from(RATE));
    nova_alloc_check::assert_no_alloc(|| empty.set_pitch_bend(1.0));
    assert_eq!(empty.active_voices(), 0);
}

#[test]
fn a_damaged_instrument_chunk_cannot_make_the_output_non_finite() {
    // The loudest gain a file can claim, and ranges written the wrong way round.
    let damaged = Metadata {
        instrument: Some(Instrument {
            gain_db: i16::MAX,
            low_note: 80,
            high_note: 60,
            low_velocity: 127,
            high_velocity: 1,
        }),
        ..Metadata::default()
    };
    let sound = SamplerSound::with_metadata(sine(4_800, 1.0), &damaged);
    assert!(
        sound.applies_to(70, 64),
        "reversed ranges are read in order"
    );
    let mut sampler = Sampler::new(vec![sound], 2, f64::from(RATE));
    sampler.note_on(70, 127);
    let out = render(&mut sampler, 4);
    assert!(out.iter().all(|sample| sample.is_finite()));
    assert!(peak(&out) > 1.0, "the gain is limited, not dropped");

    let silent = SamplerSound::new(sine(480, 1.0), 60).with_gain(f32::NAN);
    let mut sampler = Sampler::new(vec![silent], 1, f64::from(RATE));
    sampler.note_on(60, 127);
    assert!(render(&mut sampler, 1).iter().all(|x| x.is_finite()));
}
