//! `write_flac`: Nova's FLAC encoder comes back bit for bit through Nova's reader
//! (symphonia), FFmpeg and Core Audio (afconvert), and passes the reference decoder's test
//! (`flac -t`, libFLAC) where those exist. That holds at every depth (32-bit only through
//! the decoders that read FLAC 1.4's), channel count, level and block size, for any sample
//! values, and the file is smaller than PCM.

#![expect(
    clippy::unwrap_used,
    clippy::print_stderr,
    reason = "test helpers fail by panicking and report by printing, as the tests calling \
              them do (clippy.toml exempts only the tests)"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

use std::path::Path;
use std::process::Command;

use symphonia::core::checksum::Md5;
use symphonia::core::io::Monitor;

use nova_audio_io::{
    AudioFile, AudioStream, FlacDepth, FlacOptions, Metadata, WavFormat, load, read_metadata,
    write_flac, write_flac_with, write_wav,
};

mod common;

use common::{Rng, assert_bit_exact, quantize, scratch, test_signal, wav_i32};

const DEPTHS: [FlacDepth; 5] = [
    FlacDepth::Bits8,
    FlacDepth::Bits16 { dither: false },
    FlacDepth::Bits20,
    FlacDepth::Bits24,
    FlacDepth::Bits32,
];

fn bits(depth: FlacDepth) -> u32 {
    match depth {
        FlacDepth::Bits8 => 8,
        FlacDepth::Bits16 { .. } => 16,
        FlacDepth::Bits20 => 20,
        FlacDepth::Bits24 => 24,
        FlacDepth::Bits32 => 32,
    }
}

#[test]
fn flac_round_trips_bit_for_bit_at_every_depth_and_channel_count() {
    for channels in 1..=8 {
        let file = test_signal(channels, 7 * 4_096 + 1_234);
        for depth in DEPTHS {
            let bits = bits(depth);
            let path = scratch(&format!("round-trip-{channels}-{bits}.flac"));
            write_flac(&path, &file, depth).unwrap();
            let back = load(&path).unwrap();
            assert_eq!(back.sample_rate, 48_000);
            assert_bit_exact(&back, &file, bits, &format!("{channels} ch, {bits} bits"));
        }
    }
}

#[test]
fn short_and_odd_lengths_round_trip() {
    for frames in [
        1,
        2,
        3,
        5,
        15,
        16,
        17,
        33,
        4_095,
        4_096,
        4_097,
        3 * 4_096 + 1,
    ] {
        let file = test_signal(2, frames);
        for depth in DEPTHS {
            let path = scratch(&format!("short-{frames}-{}.flac", bits(depth)));
            write_flac(&path, &file, depth).unwrap();
            let back = load(&path).unwrap();
            assert_bit_exact(&back, &file, bits(depth), &format!("{frames} frames"));
        }
    }
}

#[test]
fn every_level_block_size_and_rate_round_trips() {
    let mut file = test_signal(2, 5 * 4_608 + 999);
    for level in 0..=9 {
        for block_size in [16, 192, 1_152, 4_096, 4_608, 65_535] {
            let options = FlacOptions { level, block_size };
            let path = scratch(&format!("level-{level}-{block_size}.flac"));
            write_flac_with(
                &path,
                &file,
                FlacDepth::Bits24,
                &Metadata::default(),
                options,
            )
            .unwrap();
            let what = format!("level {level}, blocks of {block_size}");
            assert_bit_exact(&load(&path).unwrap(), &file, 24, &what);
            libflac_tests_it(&path, 24);
        }
    }
    // Rates the frame header codes in every way, and one only STREAMINFO holds.
    for rate in [
        8_000, 11_000, 11_025, 44_100, 96_000, 100_001, 352_800, 655_350,
    ] {
        file.sample_rate = rate;
        let path = scratch(&format!("rate-{rate}.flac"));
        write_flac(&path, &file, FlacDepth::Bits16 { dither: false }).unwrap();
        let back = load(&path).unwrap();
        assert_eq!(back.sample_rate, rate);
        assert_bit_exact(&back, &file, 16, &format!("{rate} Hz"));
        ffmpeg_decodes_it(&path, &file, 16);
        libflac_tests_it(&path, 16);
    }
}

/// Seeded random sample data (uniform over the whole range, random walks, alternating
/// extremes, sparse spikes, low bits zeroed) at every depth, channel count, level and
/// some block sizes: every file must decode to exactly what went in.
#[test]
fn random_sample_data_round_trips_bit_for_bit() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for round in 0..60 {
        let depth = DEPTHS[round % DEPTHS.len()];
        let bits = bits(depth);
        let channels = 1 + rng.below(8) as usize;
        let frames = 1 + rng.below(12_000) as usize;
        let options = FlacOptions {
            level: rng.below(9) as u8,
            block_size: [16, 100, 1_152, 4_096, 4_608][rng.below(5) as usize],
        };
        let half = 1_i64 << (bits - 1);
        let to_float = |v: i64| (v.clamp(-half, half - 1) as f64 / half as f64) as f32;
        let file = AudioFile {
            channels: (0..channels)
                .map(|_| {
                    let shape = rng.below(5);
                    let wasted = rng.below(bits as u64 - 1) as u32;
                    let mut walk = 0i64;
                    (0..frames)
                        .map(|n| {
                            let value = match shape {
                                0 => rng.below(2 * half as u64) as i64 - half,
                                1 => {
                                    walk = (walk + rng.below(2049) as i64 - 1024)
                                        .clamp(-half, half - 1);
                                    walk
                                }
                                2 if n % 2 == 0 => half - 1,
                                2 => -half,
                                3 if rng.below(50) == 0 => rng.below(2 * half as u64) as i64 - half,
                                3 => 0,
                                _ => (rng.below(2 * half as u64) as i64 - half) >> wasted << wasted,
                            };
                            to_float(value)
                        })
                        .collect()
                })
                .collect(),
            sample_rate: 44_100,
        };
        let path = scratch(&format!("random-{round}.flac"));
        write_flac_with(&path, &file, depth, &Metadata::default(), options).unwrap();
        let what =
            format!("round {round}: {channels} ch, {frames} frames, {bits} bits, {options:?}");
        assert_bit_exact(&load(&path).unwrap(), &file, bits, &what);
    }
}

#[test]
fn flac_is_smaller_than_pcm_and_dithers_when_asked() {
    let file = test_signal(2, 30_001);
    let flac = scratch("size.flac");
    let wav = scratch("size.wav");
    write_flac(&flac, &file, FlacDepth::Bits24).unwrap();
    write_wav(&wav, &file, WavFormat::Pcm24).unwrap();
    let (flac_size, wav_size) = (
        std::fs::metadata(&flac).unwrap().len(),
        std::fs::metadata(&wav).unwrap().len(),
    );
    assert!(
        flac_size < wav_size * 3 / 4,
        "flac {flac_size} bytes, wav {wav_size}"
    );

    // Dither changes the low bits and still decodes.
    write_flac(&flac, &file, FlacDepth::Bits16 { dither: true }).unwrap();
    let back = load(&flac).unwrap();
    assert_eq!(back.frames(), file.frames());
    let differs = file.channels[0]
        .iter()
        .zip(&back.channels[0])
        .any(|(&x, &y)| (f64::from(quantize(x, 16)) / 32_768.0) as f32 != y);
    assert!(differs);
}

#[test]
fn flac_carries_tags_refuses_what_it_cannot_hold_and_clips() {
    let file = test_signal(2, 5_000);
    let path = scratch("tags.flac");
    let mut metadata = Metadata::default();
    metadata.info.push(("INAM".into(), "Nova FLAC".into()));
    metadata.info.push(("IART".into(), "Nova".into()));
    write_flac_with(
        &path,
        &file,
        FlacDepth::Bits24,
        &metadata,
        FlacOptions::default(),
    )
    .unwrap();
    let read = read_metadata(&path).unwrap();
    assert_eq!(read.info("INAM"), Some("Nova FLAC"));
    assert_eq!(read.info("IART"), Some("Nova"));
    assert_bit_exact(&load(&path).unwrap(), &file, 24, "tagged");

    assert!(
        write_flac(
            scratch("nine.flac"),
            &test_signal(9, 100),
            FlacDepth::Bits24
        )
        .is_err()
    );
    assert!(
        write_flac(
            scratch("none.flac"),
            &test_signal(0, 100),
            FlacDepth::Bits24
        )
        .is_err()
    );
    let tiny_blocks = FlacOptions {
        level: 5,
        block_size: 15,
    };
    assert!(
        write_flac_with(
            scratch("blocks.flac"),
            &file,
            FlacDepth::Bits24,
            &Metadata::default(),
            tiny_blocks
        )
        .is_err()
    );
    let loud = AudioFile {
        channels: vec![vec![2.0, -2.0, f32::NAN, 0.5]],
        sample_rate: 44_100,
    };
    let path = scratch("loud.flac");
    write_flac(&path, &loud, FlacDepth::Bits16 { dither: false }).unwrap();
    let back = load(&path).unwrap();
    assert_eq!(back.channels[0], vec![32_767.0 / 32_768.0, -1.0, 0.0, 0.5]);
}

#[test]
fn files_without_a_seek_table_still_seek_to_exact_frames() {
    let file = test_signal(2, 9 * 4_096 + 500);
    let path = scratch("seek.flac");
    write_flac(&path, &file, FlacDepth::Bits24).unwrap();
    let whole = load(&path).unwrap();
    let mut stream = AudioStream::open(&path).unwrap();
    assert_eq!(stream.frames(), Some(file.frames() as u64));
    for target in [30_000_u64, 17, 4_096, 4_095, 0, 36_863] {
        stream.seek(target).unwrap();
        let mut chunk = vec![vec![0.0; 300]; 2];
        let read = stream.read(&mut chunk).unwrap();
        for (streamed, original) in chunk.iter().zip(&whole.channels) {
            let start = target as usize;
            assert_eq!(
                streamed[..read],
                original[start..start + read],
                "at {target}"
            );
        }
    }
}

#[test]
fn ffmpeg_and_core_audio_decode_novas_flac_bit_for_bit() {
    for channels in [1, 2, 6, 8] {
        let file = test_signal(channels, 7 * 4_096 + 99);
        for depth in DEPTHS {
            let bits = bits(depth);
            let flac = scratch(&format!("interop-{channels}-{bits}.flac"));
            write_flac(&flac, &file, depth).unwrap();
            ffmpeg_decodes_it(&flac, &file, bits);
            libflac_tests_it(&flac, bits);
            // Core Audio's FLAC decoder has no 8-bit format (its FLAC format flags cover
            // 16-, 20-, 24- and 32-bit source data), and on macOS 26 it refuses 32-bit FLAC
            // too, FFmpeg's own 32-bit files included. So afconvert gets 16 to 24 bits.
            if (16..32).contains(&bits) {
                core_audio_decodes_it(&flac, &file, bits);
            }
        }
    }
}

/// The reference decoder (`flac`, where it is installed) decodes the file and finds the
/// MD5 in STREAMINFO matches. 32-bit files need FLAC 1.4; older decoders skip them.
fn libflac_tests_it(flac: &Path, bits: u32) {
    let Ok(version) = Command::new("flac").arg("--version").output() else {
        eprintln!("no flac: skipped");
        return;
    };
    let version = String::from_utf8_lossy(&version.stdout);
    let reads_32_bit = version
        .trim()
        .strip_prefix("flac ")
        .and_then(|number| {
            let mut parts = number.split('.').map(|part| part.parse::<u32>().ok());
            Some((parts.next()??, parts.next()??))
        })
        .is_some_and(|(major, minor)| (major, minor) >= (1, 4));
    if bits == 32 && !reads_32_bit {
        return;
    }
    let output = Command::new("flac")
        .args(["--test", "--silent"])
        .arg(flac)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "flac -t refused {}: {}",
        flac.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// FFmpeg's FLAC decoder (where `ffmpeg` is installed) reads the file bit for bit, and
/// the MD5 of its output is the one in STREAMINFO.
fn ffmpeg_decodes_it(flac: &Path, file: &AudioFile, bits: u32) {
    let Some(samples) = common::ffmpeg_decodes_it(flac, file, bits) else {
        return;
    };
    // FLAC's MD5 covers each sample's whole bytes, little-endian.
    let width = bits.div_ceil(8) as usize;
    let mut pcm = Vec::with_capacity(samples.len() * width);
    for &s in &samples {
        pcm.extend_from_slice(&(s >> (32 - bits)).to_le_bytes()[..width]);
    }
    let mut md5 = Md5::default();
    md5.process_buf_bytes(&pcm);
    let header = std::fs::read(flac).unwrap();
    assert_eq!(md5.md5()[..], header[26..42], "{}", flac.display());
}

/// Core Audio (afconvert, macOS) reads the file bit for bit. It hands over channels in
/// FLAC's order, which is WAV's.
fn core_audio_decodes_it(flac: &Path, file: &AudioFile, bits: u32) {
    let wav = flac.with_extension("wav");
    let Ok(output) = Command::new("afconvert")
        .args(["-f", "WAVE", "-d", "LEI32"])
        .arg(flac)
        .arg(&wav)
        .output()
    else {
        eprintln!("no afconvert: skipped");
        return;
    };
    assert!(
        output.status.success(),
        "afconvert refused {}: {}",
        flac.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let channels = file.channels.len();
    let samples = wav_i32(&wav);
    assert_eq!(
        samples.len(),
        file.frames() * channels,
        "{}",
        flac.display()
    );
    for (i, &got) in samples.iter().enumerate() {
        let (n, c) = (i / channels, i % channels);
        let expected = quantize(file.channels[c][n], bits) << (32 - bits);
        assert_eq!(
            got,
            expected,
            "afconvert, {}: channel {c}, frame {n}",
            flac.display()
        );
    }
}
