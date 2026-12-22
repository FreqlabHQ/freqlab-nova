//! The lossy writers (Ogg Vorbis, Ogg Opus, MP3) and the Opus reader: files round-trip
//! through Nova's own readers with their length, pitch and tags, ffmpeg reads them when
//! it is installed, and damaged Opus files are errors, not panics. MP3 tests need
//! `--features mp3-encoder`.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
#![cfg(all(feature = "opus", feature = "vorbis-encoder"))]
// Channel-by-channel comparisons read best as index loops.
#![expect(
    clippy::needless_range_loop,
    reason = "the loops index several channels by the same frame"
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use nova_audio_io::{AudioFile, AudioStream, ErrorKind, FileFormat, Metadata, Quality};

mod common;

use common::scratch;

/// A sine per channel, `hz × (channel + 1)`.
fn tones(channels: usize, frames: usize, rate: u32, hz: f32) -> AudioFile {
    AudioFile {
        channels: (0..channels)
            .map(|c| {
                (0..frames)
                    .map(|n| {
                        (std::f32::consts::TAU * hz * (c + 1) as f32 * n as f32 / rate as f32).sin()
                            * 0.5
                    })
                    .collect()
            })
            .collect(),
        sample_rate: rate,
    }
}

/// Frequency from upward zero crossings over the middle of the signal.
fn pitch(samples: &[f32], rate: u32) -> f64 {
    let middle = &samples[samples.len() / 4..samples.len() * 3 / 4];
    let crossings = middle
        .windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
        .count();
    crossings as f64 * rate as f64 / middle.len() as f64
}

/// The worst difference over the middle half, after the best alignment within ±`slack`.
fn aligned_error(a: &[f32], b: &[f32], slack: usize) -> f32 {
    let len = a.len().min(b.len());
    let (from, to) = (len / 4, len * 3 / 4);
    (0..=2 * slack)
        .map(|shift| {
            (from..to)
                .map(|n| {
                    let m = (n + shift).saturating_sub(slack).min(len - 1);
                    (a[n] - b[m]).abs()
                })
                .fold(0.0, f32::max)
        })
        .fold(f32::INFINITY, f32::min)
}

fn tags() -> Metadata {
    Metadata {
        info: vec![
            ("INAM".to_string(), "Nova tone".to_string()),
            ("IART".to_string(), "Nova".to_string()),
            ("BPM".to_string(), "120".to_string()),
        ],
        ..Metadata::default()
    }
}

/// Frames ffmpeg decodes from `path`, or `None` without ffmpeg.
fn ffmpeg_frames(path: &Path, rate: u32) -> Option<usize> {
    // Named after the whole file name: tests run side by side, and `blocks.opus`,
    // `blocks.ogg` and `blocks.mp3` would otherwise share one output.
    let mut out = path.as_os_str().to_owned();
    out.push(".ffmpeg.f32");
    let out = PathBuf::from(out);
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(path)
        .args(["-ac", "1", "-ar", &rate.to_string(), "-f", "f32le"])
        .arg(&out)
        .status()
        .ok()?;
    assert!(status.success(), "ffmpeg failed on {}", path.display());
    Some(std::fs::metadata(&out).ok()?.len() as usize / 4)
}

#[test]
fn quality_options_are_offered_for_lossy_formats_only() {
    assert!(FileFormat::Wav.quality_options().is_empty());
    assert!(FileFormat::Mp4.quality_options().is_empty());
    assert!(!FileFormat::Opus.quality_options().is_empty());
    assert!(FileFormat::OggVorbis.can_write());
    assert!(
        FileFormat::OggVorbis
            .quality_options()
            .iter()
            .any(|(label, quality)| label == "VBR q5" && *quality == Quality::Vbr(0.5))
    );
    assert_eq!(FileFormat::Mp3.can_write(), cfg!(feature = "mp3-encoder"));
    assert_eq!(
        FileFormat::Mp3.quality_options().is_empty(),
        !cfg!(feature = "mp3-encoder")
    );
    assert_eq!(Quality::default(), Quality::Vbr(0.6));
}

#[test]
fn ogg_vorbis_round_trips_with_its_comments() {
    let file = tones(2, 44_100, 44_100, 441.0);
    for (name, quality) in [
        ("q.ogg", Quality::Vbr(0.5)),
        ("abr.ogg", Quality::Bitrate(128)),
        ("nan.ogg", Quality::Vbr(f32::NAN)),
    ] {
        let path = scratch(name);
        nova_audio_io::write_ogg_vorbis(&path, &file, quality, &tags()).unwrap();
        assert_eq!(
            nova_audio_io::detect_format(&path).unwrap(),
            Some(FileFormat::OggVorbis)
        );
        let back = nova_audio_io::load(&path).unwrap();
        assert_eq!((back.sample_rate, back.channels.len()), (44_100, 2));
        assert_eq!(back.frames(), 44_100, "{name}");
        for c in 0..2 {
            let hz = pitch(&back.channels[c], 44_100);
            assert!(
                (hz - 441.0 * (c + 1) as f64).abs() < 3.0,
                "{name} {c}: {hz}"
            );
            let error = aligned_error(&back.channels[c], &file.channels[c], 0);
            assert!(error < 0.05, "{name} {c}: {error}");
        }
        let metadata = nova_audio_io::read_metadata(&path).unwrap();
        assert_eq!(metadata.info("INAM"), Some("Nova tone"));
        assert_eq!(metadata.info("IART"), Some("Nova"));
        assert_eq!(metadata.info("BPM"), Some("120"));
        let stream = AudioStream::open(&path).unwrap();
        assert!(
            stream
                .tags()
                .contains(&("INAM".to_string(), "Nova tone".to_string()))
        );
        // ffmpeg starts at the same sample but stops up to a short block (128 frames
        // here) before the last page's granule position, which is the length (its own
        // ffprobe reports 44100).
        if let Some(frames) = ffmpeg_frames(&path, 44_100) {
            assert!(
                frames <= 44_100 && frames + 256 >= 44_100,
                "ffmpeg's length of {name}: {frames}"
            );
        }
    }
    // Rates Vorbis doesn't take, and NaN samples (silence, not an error).
    let mut odd = tones(1, 1_000, 4_000, 100.0);
    assert!(
        nova_audio_io::write_ogg_vorbis(
            scratch("4k.ogg"),
            &odd,
            Quality::default(),
            &Metadata::default()
        )
        .is_err()
    );
    odd.sample_rate = 48_000;
    odd.channels[0][10] = f32::NAN;
    nova_audio_io::write_ogg_vorbis(
        scratch("nan-sample.ogg"),
        &odd,
        Quality::default(),
        &Metadata::default(),
    )
    .unwrap();
}

#[test]
fn opus_round_trips_exactly_as_long_with_its_comments() {
    for (name, channels, rate, frames) in [
        ("stereo.opus", 2, 48_000, 48_000),
        ("mono-44k.opus", 1, 44_100, 22_050),
        ("odd-length.opus", 2, 48_000, 12_345),
        ("surround.opus", 6, 48_000, 9_600),
        ("16k.opus", 1, 16_000, 8_000),
    ] {
        let file = tones(channels, frames, rate, 300.0);
        let path = scratch(name);
        nova_audio_io::write_opus(
            &path,
            &file,
            Quality::Bitrate(64 * channels as u32),
            &tags(),
        )
        .unwrap();
        assert_eq!(
            nova_audio_io::detect_format(&path).unwrap(),
            Some(FileFormat::Opus)
        );
        let back = nova_audio_io::load(&path).unwrap();
        // Opus decodes at 48 kHz: the same duration, every frame of it.
        let expected = (frames as u64 * 48_000).div_ceil(u64::from(rate)) as usize;
        assert_eq!(back.sample_rate, 48_000);
        assert_eq!(back.channels.len(), channels);
        assert!(
            back.frames().abs_diff(expected) <= 1,
            "{name}: {} vs {expected}",
            back.frames()
        );
        // Zero crossings over half the file resolve 2 × 48000 / frames Hz.
        let resolution = 2.0 * 48_000.0 / back.frames() as f64 + 1.0;
        for c in 0..channels.min(2) {
            let hz = pitch(&back.channels[c], 48_000);
            assert!(
                (hz - 300.0 * (c + 1) as f64).abs() < resolution,
                "{name} {c}: {hz}"
            );
        }
        if rate == 48_000 {
            // Pre-skip honoured: lined up with the input, not delayed.
            let error = aligned_error(&back.channels[0], &file.channels[0], 0);
            assert!(error < 0.1, "{name}: {error}");
        }
        let metadata = nova_audio_io::read_metadata(&path).unwrap();
        assert_eq!(metadata.info("INAM"), Some("Nova tone"), "{name}");
        assert_eq!(metadata.info("BPM"), Some("120"));
        let mut stream = AudioStream::open(&path).unwrap();
        assert_eq!(stream.codec(), "opus");
        assert_eq!(stream.frames(), Some(back.frames() as u64), "{name}");
        assert!(
            stream
                .tags()
                .contains(&("IART".to_string(), "Nova".to_string()))
        );
        // Seeking (forwards, then back, which rewinds) lands on the same samples.
        let mut part = vec![vec![0.0_f32; 500]; channels];
        for start in [4_000_u64, 1_000] {
            stream.read_range(start, &mut part).unwrap();
            for c in 0..channels {
                assert_eq!(
                    part[c][..],
                    back.channels[c][start as usize..start as usize + 500],
                    "{name} at {start}"
                );
            }
        }
        if let Some(decoded) = ffmpeg_frames(&path, 48_000) {
            assert!(
                decoded.abs_diff(expected) <= 1,
                "ffmpeg's length of {name}: {decoded}"
            );
        }
    }
    let quiet = tones(2, 4_800, 48_000, 300.0);
    nova_audio_io::write_opus(
        scratch("vbr.opus"),
        &quiet,
        Quality::Vbr(0.2),
        &Metadata::default(),
    )
    .unwrap();
    // Nine channels don't fit an Opus file.
    assert!(
        nova_audio_io::write_opus(
            scratch("nine.opus"),
            &tones(9, 100, 48_000, 300.0),
            Quality::default(),
            &Metadata::default()
        )
        .is_err()
    );
    // Streaming and the thread-backed reader take Opus too.
    let path = scratch("stereo.opus");
    let mut reader = nova_audio_io::StreamingReader::open(&path, 8_192).unwrap();
    assert_eq!(reader.sample_rate(), 48_000);
    let _ = reader.read(&mut [vec![0.0_f32; 64], vec![0.0; 64]]);
}

#[test]
fn lossy_files_written_in_blocks_come_back_as_long_as_they_went_in() {
    use nova_audio_io::{AudioWriter, OpusWriter, ThreadedWriter, VorbisWriter};
    let file = tones(2, 30_001, 48_000, 300.0);
    let blocks = |writer: &mut dyn AudioWriter| {
        let mut start = 0;
        for size in [1, 959, 960, 4_000, 24_081] {
            writer
                .write_block(&[
                    &file.channels[0][start..start + size],
                    &file.channels[1][start..start + size],
                ])
                .unwrap();
            start += size;
            writer.flush().unwrap();
        }
    };
    // Opus: exactly as long, lined up, tagged.
    let opus = scratch("blocks.opus");
    let mut writer = OpusWriter::create(&opus, 2, 48_000, Quality::Bitrate(128), &tags()).unwrap();
    blocks(&mut writer);
    assert_eq!(writer.frames(), 30_001);
    assert_eq!(writer.finish().unwrap(), 30_001);
    let back = nova_audio_io::load(&opus).unwrap();
    assert_eq!(back.frames(), 30_001);
    assert!(aligned_error(&back.channels[0], &file.channels[0], 0) < 0.1);
    assert_eq!(
        nova_audio_io::read_metadata(&opus).unwrap().info("INAM"),
        Some("Nova tone")
    );
    if let Some(frames) = ffmpeg_frames(&opus, 48_000) {
        assert!(frames.abs_diff(30_001) <= 1, "ffmpeg: {frames}");
    }
    // Rates Opus doesn't code are refused (write_opus resamples; a stream doesn't).
    assert!(
        OpusWriter::create(
            scratch("44k.opus"),
            1,
            44_100,
            Quality::default(),
            &Metadata::default()
        )
        .is_err()
    );
    // Vorbis.
    let ogg = scratch("blocks.ogg");
    let mut writer = VorbisWriter::create(&ogg, 2, 48_000, Quality::Vbr(0.5), &tags()).unwrap();
    blocks(&mut writer);
    assert_eq!(writer.finish().unwrap(), 30_001);
    let back = nova_audio_io::load(&ogg).unwrap();
    assert_eq!(back.frames(), 30_001);
    assert!(aligned_error(&back.channels[1], &file.channels[1], 0) < 0.05);
    assert_eq!(
        nova_audio_io::read_metadata(&ogg).unwrap().info("IART"),
        Some("Nova")
    );
    // Both record from a thread.
    for (name, writer) in [
        (
            "threaded.opus",
            Box::new(
                OpusWriter::create(
                    scratch("threaded.opus"),
                    1,
                    48_000,
                    Quality::default(),
                    &Metadata::default(),
                )
                .unwrap(),
            ) as Box<dyn AudioWriter>,
        ),
        (
            "threaded.ogg",
            Box::new(
                VorbisWriter::create(
                    scratch("threaded.ogg"),
                    1,
                    48_000,
                    Quality::default(),
                    &Metadata::default(),
                )
                .unwrap(),
            ),
        ),
    ] {
        let mut threaded = ThreadedWriter::from_boxed(writer, 8_192).unwrap();
        let mut done = 0;
        while done < 20_000 {
            done += threaded.push(&[&file.channels[0][done..20_000]]);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(threaded.finish().unwrap(), 20_000);
        assert_eq!(
            nova_audio_io::load(scratch(name)).unwrap().frames(),
            20_000,
            "{name}"
        );
    }
}

#[cfg(feature = "mp3-encoder")]
#[test]
fn mp3_written_in_blocks_is_gapless() {
    use nova_audio_io::{AudioWriter, Mp3Writer};
    let file = tones(2, 44_100, 44_100, 441.0);
    let path = scratch("blocks.mp3");
    let mut writer = Mp3Writer::create(&path, 2, 44_100, Quality::Bitrate(192), &tags()).unwrap();
    let mut start = 0;
    for size in [1, 1_151, 1_152, 10_000, 31_796] {
        writer
            .write(&[
                &file.channels[0][start..start + size],
                &file.channels[1][start..start + size],
            ])
            .unwrap();
        start += size;
        AudioWriter::flush(&mut writer).unwrap();
    }
    assert_eq!(writer.finish().unwrap(), 44_100);
    let stream = AudioStream::open(&path).unwrap();
    assert!(
        stream
            .tags()
            .contains(&("INAM".to_string(), "Nova tone".to_string()))
    );
    let back = nova_audio_io::load(&path).unwrap();
    assert!((pitch(&back.channels[0], 44_100) - 441.0).abs() < 4.0);
    if let Some(frames) = ffmpeg_frames(&path, 44_100) {
        assert!(frames.abs_diff(44_100) <= 1, "ffmpeg: {frames}");
    }
    assert!(
        Mp3Writer::create(
            scratch("96k-blocks.mp3"),
            1,
            96_000,
            Quality::default(),
            &Metadata::default()
        )
        .is_err()
    );
}

#[test]
fn a_lossy_writer_dropped_without_finish_still_completes_its_file() {
    use nova_audio_io::{OpusWriter, VorbisWriter};
    let file = tones(2, 30_001, 48_000, 300.0);
    let blocks = [&file.channels[0][..], &file.channels[1][..]];

    // Opus holds its last packet back for the end trim, which only finishing writes.
    let opus = scratch("dropped.opus");
    let mut writer = OpusWriter::create(&opus, 2, 48_000, Quality::default(), &tags()).unwrap();
    writer.write(&blocks).unwrap();
    drop(writer);
    assert_eq!(nova_audio_io::load(&opus).unwrap().frames(), 30_001);

    let ogg = scratch("dropped.ogg");
    let mut writer = VorbisWriter::create(&ogg, 2, 48_000, Quality::default(), &tags()).unwrap();
    writer.write(&blocks).unwrap();
    drop(writer);
    assert_eq!(nova_audio_io::load(&ogg).unwrap().frames(), 30_001);

    #[cfg(feature = "mp3-encoder")]
    {
        let mp3 = scratch("dropped.mp3");
        let mut writer =
            nova_audio_io::Mp3Writer::create(&mp3, 2, 48_000, Quality::default(), &tags()).unwrap();
        writer.write(&blocks).unwrap();
        drop(writer);
        assert_eq!(nova_audio_io::load(&mp3).unwrap().frames(), 30_001);
    }
}

#[test]
fn a_refused_lossy_writer_leaves_the_existing_file_alone() {
    use nova_audio_io::{OpusWriter, VorbisWriter};
    let kept = b"an earlier recording";
    // 44.1 kHz isn't a rate the Opus block writer codes; 4 kHz is below Vorbis's range.
    let opus = scratch("kept.opus");
    std::fs::write(&opus, kept).unwrap();
    let error = OpusWriter::create(&opus, 2, 44_100, Quality::default(), &tags()).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::Unsupported(reason) if reason.contains("44100 Hz")));
    assert_eq!(std::fs::read(&opus).unwrap(), kept);
    assert!(OpusWriter::create(&opus, 9, 48_000, Quality::default(), &tags()).is_err());
    assert_eq!(std::fs::read(&opus).unwrap(), kept);

    let ogg = scratch("kept.ogg");
    std::fs::write(&ogg, kept).unwrap();
    let error = VorbisWriter::create(&ogg, 2, 4_000, Quality::default(), &tags()).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::Unsupported(reason) if reason.contains("4000 Hz")));
    assert_eq!(std::fs::read(&ogg).unwrap(), kept);
}

#[test]
fn damaged_opus_files_are_errors_not_panics() {
    let file = tones(2, 4_800, 48_000, 300.0);
    let path = scratch("damage.opus");
    nova_audio_io::write_opus(&path, &file, Quality::default(), &tags()).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    // Every truncation point in the headers, then some in the audio.
    for end in (0..200).chain((200..bytes.len()).step_by(97)) {
        let _ = nova_audio_io::load_from_memory(bytes[..end].to_vec(), Some("opus"));
    }
    // Bytes flipped across the whole file, including the channel count and the
    // comment lengths.
    for at in (0..bytes.len()).step_by(7) {
        let mut bad = bytes.clone();
        bad[at] ^= 0xa5;
        let _ = nova_audio_io::load_from_memory(bad.clone(), None);
        let flipped = scratch("flipped.opus");
        std::fs::write(&flipped, &bad).unwrap();
        let _ = nova_audio_io::read_metadata(&flipped);
        if let Ok(mut stream) = AudioStream::open(&flipped) {
            let _ = stream.read(&mut [vec![0.0_f32; 2_048], vec![0.0; 2_048]]);
            let _ = stream.seek(1_000);
        }
    }
    // A header claiming 255 channels.
    let mut wide = bytes;
    let head = wide.windows(8).position(|w| w == b"OpusHead").unwrap();
    wide[head + 9] = 255;
    assert!(nova_audio_io::load_from_memory(wide, None).is_err());
}

#[cfg(feature = "mp3-encoder")]
#[test]
fn mp3_round_trips_with_its_id3_tags() {
    for (name, channels, rate, quality) in [
        ("cbr.mp3", 2, 44_100, Quality::Bitrate(192)),
        ("vbr.mp3", 1, 48_000, Quality::Vbr(0.8)),
        ("96k.mp3", 1, 96_000, Quality::Bitrate(128)),
        ("mpeg2.mp3", 2, 22_050, Quality::Bitrate(64)),
    ] {
        let file = tones(channels, rate as usize, rate, 441.0);
        let path = scratch(name);
        nova_audio_io::write_mp3(&path, &file, quality, &tags()).unwrap();
        assert_eq!(
            nova_audio_io::detect_format(&path).unwrap(),
            Some(FileFormat::Mp3)
        );
        let back = nova_audio_io::load(&path).unwrap();
        let out_rate = if rate == 96_000 { 44_100 } else { rate };
        assert_eq!(back.sample_rate, out_rate);
        assert_eq!(back.channels.len(), channels);
        for c in 0..channels {
            let hz = pitch(&back.channels[c], out_rate);
            assert!(
                (hz - 441.0 * (c + 1) as f64).abs() < 4.0,
                "{name} {c}: {hz}"
            );
        }
        let stream = AudioStream::open(&path).unwrap();
        assert!(
            stream
                .tags()
                .contains(&("INAM".to_string(), "Nova tone".to_string())),
            "{:?}",
            stream.tags()
        );
        if let Some(frames) = ffmpeg_frames(&path, out_rate) {
            // The LAME tag makes it gapless for ffmpeg.
            assert!(
                frames.abs_diff(out_rate as usize) <= 1,
                "ffmpeg's length of {name}: {frames}"
            );
        }
    }
    assert!(
        nova_audio_io::write_mp3(
            scratch("6ch.mp3"),
            &tones(6, 100, 48_000, 300.0),
            Quality::default(),
            &Metadata::default()
        )
        .is_err()
    );
}
