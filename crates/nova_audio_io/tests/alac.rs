//! `write_alac`: Apple Lossless in CAF comes back bit for bit through Nova's reader
//! (symphonia's ALAC decoder) and through Core Audio (afconvert, where it exists), at
//! every depth and channel count, smaller than PCM.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

use std::process::Command;

use nova_audio_io::{
    AlacDepth, AudioFile, Metadata, load, read_metadata, write_alac, write_alac_with,
};

mod common;

use common::{assert_bit_exact, ffmpeg_decodes_it, quantize, scratch, test_signal, wav_i32};

const DEPTHS: [AlacDepth; 4] = [
    AlacDepth::Bits16 { dither: false },
    AlacDepth::Bits20,
    AlacDepth::Bits24,
    AlacDepth::Bits32,
];

fn bits(depth: AlacDepth) -> u32 {
    match depth {
        AlacDepth::Bits16 { .. } => 16,
        AlacDepth::Bits20 => 20,
        AlacDepth::Bits24 => 24,
        AlacDepth::Bits32 => 32,
    }
}

#[test]
fn alac_round_trips_bit_for_bit_at_every_depth_and_channel_count() {
    for channels in [1, 2, 3, 6, 8] {
        let file = test_signal(channels, 7 * 4_096 + 1_234);
        for depth in DEPTHS {
            let path = scratch(&format!("round-trip-{channels}-{}.caf", bits(depth)));
            write_alac(&path, &file, depth).unwrap();
            let back = load(&path).unwrap();
            assert_eq!(back.sample_rate, 48_000);
            assert_bit_exact(
                &back,
                &file,
                bits(depth),
                &format!("{channels} ch, {depth:?}"),
            );
        }
    }
}

#[test]
fn short_files_and_frames_shorter_than_the_predictor_round_trip() {
    for frames in [1, 2, 5, 8, 9, 4_096, 4_097] {
        let file = test_signal(2, frames);
        for depth in DEPTHS {
            let path = scratch(&format!("short-{frames}-{}.caf", bits(depth)));
            write_alac(&path, &file, depth).unwrap();
            assert_bit_exact(
                &load(&path).unwrap(),
                &file,
                bits(depth),
                &format!("{frames} frames"),
            );
        }
    }
}

#[test]
fn alac_is_smaller_than_pcm_and_dithers_when_asked() {
    let file = test_signal(2, 10 * 4_096);
    let path = scratch("size.caf");
    let mut music = file.clone();
    for channel in &mut music.channels {
        for (n, s) in channel.iter_mut().enumerate() {
            let t = n as f32 / 48_000.0;
            *s = 0.5 * (t * 220.0 * std::f32::consts::TAU).sin();
        }
    }
    for depth in [AlacDepth::Bits16 { dither: false }, AlacDepth::Bits24] {
        write_alac(&path, &music, depth).unwrap();
        let size = std::fs::metadata(&path).unwrap().len();
        let pcm = (music.frames() * 2 * bits(depth) as usize / 8) as u64;
        assert!(size < pcm / 2, "{depth:?}: {size} bytes vs {pcm} of PCM");
    }

    // Dither changes the low bits and still decodes.
    write_alac(&path, &file, AlacDepth::Bits16 { dither: true }).unwrap();
    let back = load(&path).unwrap();
    assert_eq!(back.frames(), file.frames());
    let differs = file.channels[0]
        .iter()
        .zip(&back.channels[0])
        .any(|(&x, &y)| (f64::from(quantize(x, 16)) / 32_768.0) as f32 != y);
    assert!(differs);
}

#[test]
fn alac_files_carry_metadata_and_refuse_what_alac_cannot_hold() {
    let file = test_signal(2, 5_000);
    let path = scratch("tags.caf");
    let mut metadata = Metadata::default();
    metadata.info.push(("INAM".into(), "Nova ALAC".into()));
    write_alac_with(&path, &file, AlacDepth::Bits24, &metadata).unwrap();
    let read = read_metadata(&path).unwrap();
    assert!(
        read.info
            .iter()
            .any(|(id, v)| id == "INAM" && v == "Nova ALAC")
    );
    assert_bit_exact(&load(&path).unwrap(), &file, 24, "tagged");

    let nine = test_signal(9, 100);
    assert!(
        write_alac(
            scratch("nine.caf"),
            &nine,
            AlacDepth::Bits16 { dither: false }
        )
        .is_err()
    );
    let none = AudioFile {
        channels: vec![],
        sample_rate: 48_000,
    };
    assert!(write_alac(scratch("none.caf"), &none, AlacDepth::Bits24).is_err());
    let odd_rate = AudioFile {
        channels: vec![vec![0.0; 10]],
        sample_rate: 0,
    };
    assert!(write_alac(scratch("rate.caf"), &odd_rate, AlacDepth::Bits24).is_err());
}

#[test]
fn core_audio_decodes_novas_alac_bit_for_bit() {
    for channels in [1, 2, 6] {
        let file = test_signal(channels, 7 * 4_096 + 99);
        for depth in DEPTHS {
            let bits = bits(depth);
            let caf = scratch(&format!("core-audio-{channels}-{bits}.caf"));
            let wav = caf.with_extension("wav");
            write_alac(&caf, &file, depth).unwrap();
            let Ok(output) = Command::new("afconvert")
                .args(["-f", "WAVE", "-d", "LEI32"])
                .arg(&caf)
                .arg(&wav)
                .output()
            else {
                eprintln!("no afconvert: skipped");
                return;
            };
            assert!(
                output.status.success(),
                "afconvert refused {}: {}",
                caf.display(),
                String::from_utf8_lossy(&output.stderr)
            );
            let samples = wav_i32(&wav);
            assert_eq!(
                samples.len(),
                file.frames() * channels,
                "{channels} ch, {bits} bits"
            );
            // Core Audio hands the channels over in the file's declared layout: L R for
            // stereo, ALAC's C L R Ls Rs LFE for 5.1 (the CAF's `chan` tag says so), so
            // column p holds Nova's (WAV-order) channel `order[p]`.
            let order: &[usize] = match channels {
                6 => &[2, 0, 1, 4, 5, 3],
                _ => &[0, 1],
            };
            for (i, &got) in samples.iter().enumerate() {
                let (n, c) = (i / channels, order[i % channels]);
                let expected = quantize(file.channels[c][n], bits) << (32 - bits);
                assert_eq!(
                    got, expected,
                    "{channels} ch, {bits} bits: channel {c}, frame {n}"
                );
            }
            ffmpeg_decodes_it(&caf, &file, bits);
        }
    }
}
