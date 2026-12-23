//! Lossy files decode to exactly their source's length, lined up with it: the encoder's
//! delay (priming) and padding are cut, so sample starts and loop points don't move.
//! MP3 records them in its LAME tag, AAC in an MP4 edit list (FFmpeg) or an `iTunSMPB`
//! tag (Core Audio). The fixtures are 0.25 s of tone.wav (11,025 frames) encoded by
//! FFmpeg and afconvert (tests/fixtures/README.md).

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

use nova_audio_io::{AudioFile, AudioStream, load};

mod common;

use common::fixture;

const FRAMES: usize = 11_025;

/// The RMS of `decoded - source` with `decoded` shifted by `lag` frames, over the middle
/// of the file (codecs smear the first and last few milliseconds).
fn error_at_lag(decoded: &[f32], source: &[f32], lag: isize) -> f32 {
    let range = 2_500..8_500;
    let sum: f32 = range
        .clone()
        .map(|n| {
            let shifted = decoded[(n as isize + lag) as usize];
            (shifted - source[n]).powi(2)
        })
        .sum();
    (sum / range.len() as f32).sqrt()
}

fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// Decoding through `load` and through `AudioStream` gives the source's length, aligned.
fn assert_gapless(name: &str, source: &AudioFile) {
    let file = load(fixture(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_eq!(file.frames(), FRAMES, "{name}");
    for (channel, (decoded, original)) in file.channels.iter().zip(&source.channels).enumerate() {
        // Lined up: the error is small against the signal with no shift, and far larger
        // half a cycle of either tone away (a 440 Hz cycle is 100 frames, 660 Hz 67). The
        // tones repeat, so this pins the alignment within a cycle only; the frame count
        // and the start check below rule out shifts by whole cycles.
        let aligned = error_at_lag(decoded, original, 0);
        let signal = rms(&original[2_500..8_500]);
        assert!(
            aligned < 0.1 * signal,
            "{name} {channel}: error {aligned} vs {signal}"
        );
        for lag in [-50, -33, 33, 50] {
            assert!(
                error_at_lag(decoded, original, lag) > 5.0 * aligned,
                "{name} {channel}: as close at {lag}"
            );
        }
        // No leading silence: the tone starts at frame 0 in the source, and a decode that
        // kept the priming would start with 1,024 to 2,112 frames of near-silence.
        let start = decoded[..64]
            .iter()
            .fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(
            start > 0.02,
            "{name} {channel}: peak {start} in the first 64 frames"
        );
    }

    let mut stream = AudioStream::open(fixture(name)).unwrap();
    assert_eq!(stream.frames(), Some(FRAMES as u64), "{name}");
    let mut streamed = vec![Vec::new(); 2];
    let mut block = vec![vec![0.0_f32; 1_000]; 2];
    loop {
        let read = stream.read(&mut block).unwrap();
        for (all, part) in streamed.iter_mut().zip(&block) {
            all.extend_from_slice(&part[..read]);
        }
        if read < 1_000 {
            break;
        }
    }
    assert_eq!(streamed, file.channels, "{name}: streamed");

    // A seek lands on the same timeline: the frames left run to the same end.
    stream.seek(5_000).unwrap();
    assert_eq!(stream.position(), 5_000);
    let mut rest = vec![vec![0.0_f32; FRAMES]; 2];
    assert_eq!(stream.read(&mut rest).unwrap(), FRAMES - 5_000, "{name}");
}

#[test]
fn mp3_decodes_without_encoder_delay_or_padding() {
    let source = load(fixture("tone.wav")).unwrap();
    assert_gapless("tone.mp3", &source);
}

#[test]
fn m4a_decodes_without_encoder_priming_or_padding() {
    let source = load(fixture("tone.wav")).unwrap();
    // Core Audio's AAC (2112 priming frames, `iTunSMPB`) and FFmpeg's (1024, edit list).
    assert_gapless("tone.m4a", &source);
    assert_gapless("tone-ffmpeg.m4a", &source);
    // Apple Lossless has no priming; its `iTunSMPB` gives the same length.
    assert_eq!(load(fixture("tone-alac.m4a")).unwrap(), source);
}
