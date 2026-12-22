//! Every format `load` claims, from real files (tests/fixtures, generated with ffmpeg
//! and macOS afconvert): the rate, the channels, the length and the pitch of each channel
//! come back, and lossless formats return exactly the WAV's samples.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use common::fixture;

/// Frequency from upward zero crossings over the middle of the signal.
fn pitch(samples: &[f32], rate: u32) -> f64 {
    let middle = &samples[samples.len() / 4..samples.len() * 3 / 4];
    let crossings = middle
        .windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
        .count();
    crossings as f64 * rate as f64 / middle.len() as f64
}

#[test]
fn decodes_every_format_from_real_files() {
    let reference = nova_audio_io::load(fixture("tone.wav")).unwrap();
    for (name, lossy, codec) in [
        ("tone.wav", false, "pcm_s16le"),
        ("tone-rf64.wav", false, "pcm_s16le"),
        ("tone.aiff", false, "pcm_s16be"),
        ("tone.flac", false, "flac"),
        ("tone.mp3", true, "mp3"),
        ("tone.ogg", true, "vorbis"),
        ("tone.caf", false, "pcm_s16le"),
        ("tone-alac.caf", false, "alac"),
        ("tone-alac.m4a", false, "alac"),
        ("tone.m4a", true, "aac"),
    ] {
        let file =
            nova_audio_io::load(fixture(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
        if !lossy {
            assert_eq!(file, reference, "{name}");
        }
        let stream = nova_audio_io::AudioStream::open(fixture(name)).unwrap();
        assert_eq!(stream.codec(), codec, "{name}");
        if !lossy {
            assert_eq!(stream.bits_per_sample(), Some(16), "{name}");
        }
        let detected = nova_audio_io::detect_format(fixture(name)).unwrap();
        let extension = name.rsplit('.').next().unwrap();
        let expected = if name == "tone-rf64.wav" {
            Some(nova_audio_io::FileFormat::Rf64)
        } else {
            nova_audio_io::FileFormat::from_extension(extension)
        };
        assert_eq!(detected, expected, "{name}");
        assert_eq!(file.sample_rate, 44_100, "{name}");
        assert_eq!(file.channels.len(), 2, "{name}");
        // 0.25 s; lossy codecs add encoder delay and padding.
        let expected = 11_025;
        let slack = if lossy { 3_000 } else { 0 };
        assert!(
            file.frames().abs_diff(expected) <= slack,
            "{name}: {} frames",
            file.frames()
        );
        let left = pitch(&file.channels[0], file.sample_rate);
        let right = pitch(&file.channels[1], file.sample_rate);
        // Zero crossings are a rough pitch estimate; ffmpeg's experimental Vorbis
        // encoder adds enough noise at this level to move it ~10 Hz.
        let tolerance = if lossy { 20.0 } else { 5.0 };
        assert!(
            (left - 440.0).abs() < tolerance,
            "{name}: left at {left} Hz"
        );
        assert!(
            (right - 660.0).abs() < tolerance,
            "{name}: right at {right} Hz"
        );
        let peak = file.channels[0]
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        // ffmpeg's sine source is 1/8 scale, halved: 0.0625.
        assert!((0.055..0.07).contains(&peak), "{name}: peak {peak}");
    }
}

#[test]
fn resamples_a_real_file() {
    let file = nova_audio_io::load_resampled(fixture("tone.flac"), 48_000).unwrap();
    assert_eq!(file.sample_rate, 48_000);
    assert_eq!(file.frames(), 12_000);
    let left = pitch(&file.channels[0], 48_000);
    assert!((left - 440.0).abs() < 10.0, "{left} Hz");
}

#[test]
fn files_load_from_memory() {
    for name in ["tone.flac", "tone-alac.caf", "tone-rf64.wav"] {
        let bytes = std::fs::read(fixture(name)).unwrap();
        let from_memory = nova_audio_io::load_from_memory(bytes, None).unwrap();
        assert_eq!(
            from_memory,
            nova_audio_io::load(fixture(name)).unwrap(),
            "{name}"
        );
    }
    assert!(nova_audio_io::load_from_memory(b"not audio".to_vec(), Some("wav")).is_err());
}
