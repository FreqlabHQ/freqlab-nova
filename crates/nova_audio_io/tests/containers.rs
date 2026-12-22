//! Every sample format through WAV (RIFF and RF64), AIFF and CAF; every metadata chunk
//! through `write_wav_with`/`WavWriter`/`write_aiff`/`write_caf` and `read_metadata`;
//! files from ffmpeg read, and files Nova writes read by macOS afconvert when it's there.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

use nova_audio_io::{
    AudioFile, AudioStream, BroadcastWav, Cue, ErrorKind, Instrument, LoopInfo, LoopKind, Metadata,
    SampleLoop, WavContainer, WavFormat, WavWriter, load, read_metadata, write_aiff, write_caf,
    write_wav, write_wav_as, write_wav_with,
};

mod common;

use common::{fixture, scratch};

fn music(channels: usize, frames: usize) -> AudioFile {
    AudioFile {
        channels: (0..channels)
            .map(|c| {
                (0..frames)
                    .map(|n| (n as f32 * 0.013 * (c + 1) as f32).sin() * 0.9)
                    .collect()
            })
            .collect(),
        sample_rate: 48_000,
    }
}

/// Each integer format's rounding step; floats are exact for `f32` input.
const FORMATS: [(WavFormat, f32); 6] = [
    (WavFormat::Pcm8, 1.0 / 128.0),
    (WavFormat::Pcm16 { dither: false }, 1.0 / 32_768.0),
    (WavFormat::Pcm24, 1.0 / 8_388_608.0),
    (WavFormat::Pcm32, 1.0 / 2_147_483_648.0),
    (WavFormat::Float32, 0.0),
    (WavFormat::Float64, 0.0),
];

fn assert_close(loaded: &AudioFile, file: &AudioFile, step: f32, what: &str) {
    assert_eq!(loaded.sample_rate, file.sample_rate, "{what}");
    assert_eq!(loaded.channels.len(), file.channels.len(), "{what}");
    assert_eq!(loaded.frames(), file.frames(), "{what}");
    for (a, b) in loaded
        .channels
        .iter()
        .flatten()
        .zip(file.channels.iter().flatten())
    {
        assert!((a - b).abs() <= step * 0.5 + 1e-7, "{what}: {a} vs {b}");
    }
}

#[test]
fn every_sample_format_round_trips_through_wav_rf64_aiff_and_caf() {
    let file = music(3, 1_001);
    for (format, step) in FORMATS {
        for container in [WavContainer::Auto, WavContainer::Rf64] {
            let path = scratch(&format!("formats-{format:?}-{container:?}.wav"));
            write_wav_as(&path, &file, format, &Metadata::default(), container).unwrap();
            let what = format!("{format:?} {container:?}");
            assert_close(&load(&path).unwrap(), &file, step, &what);
            let magic = std::fs::read(&path).unwrap()[..4].to_vec();
            let rf64 = container == WavContainer::Rf64;
            assert_eq!(&magic, if rf64 { b"RF64" } else { b"RIFF" }, "{what}");
            let stream = AudioStream::open(&path).unwrap();
            assert_eq!(
                stream.bits_per_sample(),
                Some(8 * format_bytes(format)),
                "{what}"
            );
            // A forced-RF64 recording is byte for byte the whole-file RF64.
            if rf64 {
                let blocks = scratch(&format!("formats-{format:?}-blocks.wav"));
                let mut writer = WavWriter::create_with(
                    &blocks,
                    3,
                    48_000,
                    format,
                    &Metadata::default(),
                    WavContainer::Rf64,
                )
                .unwrap();
                for start in (0..1_001).step_by(200) {
                    let end = (start + 200).min(1_001);
                    let block: Vec<&[f32]> = file.channels.iter().map(|c| &c[start..end]).collect();
                    writer.write(&block).unwrap();
                }
                writer.finish().unwrap();
                assert_eq!(
                    std::fs::read(&blocks).unwrap(),
                    std::fs::read(&path).unwrap()
                );
            }
        }
        let aiff = scratch(&format!("formats-{format:?}.aiff"));
        write_aiff(&aiff, &file, format, &Metadata::default()).unwrap();
        assert_close(
            &load(&aiff).unwrap(),
            &file,
            step,
            &format!("AIFF {format:?}"),
        );
        let caf = scratch(&format!("formats-{format:?}.caf"));
        let written = write_caf(&caf, &file, format, &Metadata::default());
        if format == WavFormat::Pcm8 {
            let error = written.unwrap_err();
            assert!(matches!(error.kind(), ErrorKind::Unsupported(_)), "{error}");
            continue;
        }
        written.unwrap();
        assert_close(
            &load(&caf).unwrap(),
            &file,
            step,
            &format!("CAF {format:?}"),
        );
    }
}

fn format_bytes(format: WavFormat) -> u32 {
    match format {
        WavFormat::Pcm8 => 1,
        WavFormat::Pcm16 { .. } => 2,
        WavFormat::Pcm24 => 3,
        WavFormat::Pcm32 | WavFormat::Float32 => 4,
        WavFormat::Float64 => 8,
    }
}

fn full_metadata() -> Metadata {
    let mut umid = [0u8; 64];
    for (index, byte) in umid.iter_mut().enumerate() {
        *byte = index as u8 + 1;
    }
    Metadata {
        root_key: Some(62),
        fine_tune_cents: -20.0,
        loops: vec![
            SampleLoop {
                start: 100,
                end: 900,
                kind: LoopKind::Forward,
                play_count: 0,
            },
            SampleLoop {
                start: 200,
                end: 300,
                kind: LoopKind::Backward,
                play_count: 2,
            },
        ],
        cues: vec![
            Cue {
                position: 10,
                label: Some("Hit".into()),
                note: Some("The transient".into()),
                length: 0,
            },
            Cue {
                position: 400,
                label: Some("Verse".into()),
                note: None,
                length: 250,
            },
        ],
        instrument: Some(Instrument {
            gain_db: -6,
            low_note: 55,
            high_note: 70,
            low_velocity: 20,
            high_velocity: 100,
        }),
        loop_info: Some(LoopInfo {
            one_shot: false,
            root_note: Some(62),
            beats: 8,
            numerator: 4,
            denominator: 4,
            tempo: 120.5,
            stretch: true,
            disk_based: false,
        }),
        info: vec![
            ("INAM".into(), "Tone".into()),
            ("IART".into(), "Nova".into()),
            ("ICMT".into(), "A test file".into()),
            ("ICOP".into(), "(c) nobody".into()),
            ("ISFT".into(), "nova_audio_io".into()),
        ],
        broadcast: Some(BroadcastWav {
            description: "Broadcast description".into(),
            originator: "Nova".into(),
            originator_reference: "NOVA0001".into(),
            origination_date: "2026-11-17".into(),
            origination_time: "12:34:56".into(),
            time_reference: 5_000_000_000,
            version: 2,
            umid: Some(umid),
            loudness_value: Some(-23.0),
            loudness_range: Some(7.5),
            max_true_peak: Some(-1.25),
            max_momentary_loudness: None,
            max_short_term_loudness: Some(-18.0),
            coding_history: "A=PCM,F=48000,W=24,M=stereo,T=nova\r\n".into(),
        }),
        ixml: Some("<?xml version=\"1.0\"?><BWFXML><PROJECT>Nova</PROJECT></BWFXML>".into()),
        axml: Some("<ebuCoreMain><isrc>XX0000000001</isrc></ebuCoreMain>".into()),
        channel_mask: Some(0b11_0000_0011), // FL FR SL SR (5.1 side would add more)
    }
}

#[test]
fn every_wav_metadata_chunk_round_trips() {
    let metadata = full_metadata();
    let file = music(4, 1_000);
    for container in [WavContainer::Auto, WavContainer::Rf64] {
        let path = scratch(&format!("meta-{container:?}.wav"));
        write_wav_as(&path, &file, WavFormat::Pcm24, &metadata, container).unwrap();
        assert_eq!(read_metadata(&path).unwrap(), metadata, "{container:?}");
        assert_close(&load(&path).unwrap(), &file, 1.0 / 8_388_608.0, "audio");
    }
    // The same through the incremental writer.
    let path = scratch("meta-writer.wav");
    let mut writer = WavWriter::create_with(
        &path,
        4,
        48_000,
        WavFormat::Float32,
        &metadata,
        WavContainer::Auto,
    )
    .unwrap();
    writer.write(&file.channels).unwrap();
    writer.finish().unwrap();
    assert_eq!(read_metadata(&path).unwrap(), metadata);
    assert_eq!(load(&path).unwrap(), file);
    // Without an instrument, smpl alone can't hold negative tuning.
    let plain = Metadata {
        instrument: None,
        ..metadata
    };
    write_wav_with(&path, &file, WavFormat::Float32, &plain).unwrap();
    let read = read_metadata(&path).unwrap();
    assert_eq!(read.fine_tune_cents, 0.0);
    assert_eq!(read.instrument, None);
}

#[test]
fn reads_the_metadata_ffmpeg_writes() {
    let metadata = read_metadata(fixture("tone-rf64.wav")).unwrap();
    let bext = metadata.broadcast.as_ref().expect("bext");
    assert_eq!(bext.description, "ffmpeg bext");
    assert_eq!(bext.originator, "ffmpeg");
    assert_eq!(bext.origination_date, "2026-11-17");
    assert_eq!(bext.origination_time, "12:34:56");
    assert_eq!(bext.time_reference, 88_200);
    assert_eq!(bext.version, 1);
    assert_eq!(bext.umid.unwrap()[..4], [0x06, 0x0a, 0x2b, 0x34]);
    assert_eq!(bext.coding_history, "A=PCM,F=44100");
    assert_eq!(metadata.info("INAM"), Some("Tone"));
    assert_eq!(metadata.info("IART"), Some("Nova"));
    assert!(metadata.info("ISFT").unwrap().starts_with("Lavf"));
}

#[test]
fn aiff_metadata_round_trips() {
    let full = full_metadata();
    let metadata = Metadata {
        // AIFF has no backward loops, play counts or regions.
        loops: vec![
            full.loops[0],
            SampleLoop {
                kind: LoopKind::PingPong,
                play_count: 0,
                ..full.loops[1]
            },
        ],
        cues: vec![
            full.cues[0].clone(),
            Cue {
                length: 0,
                ..full.cues[1].clone()
            },
        ],
        loop_info: Some(LoopInfo {
            tempo: 0.0,
            stretch: false,
            ..full.loop_info.unwrap()
        }),
        info: vec![
            ("INAM".into(), "Tone".into()),
            ("IART".into(), "Nova".into()),
            ("ICOP".into(), "(c) nobody".into()),
            ("ICMT".into(), "A test file".into()),
        ],
        ..Metadata {
            root_key: full.root_key,
            fine_tune_cents: full.fine_tune_cents,
            instrument: full.instrument,
            ..Metadata::default()
        }
    };
    let path = scratch("meta.aiff");
    write_aiff(
        &path,
        &music(2, 1_000),
        WavFormat::Pcm16 { dither: false },
        &metadata,
    )
    .unwrap();
    assert_eq!(read_metadata(&path).unwrap(), metadata);
    assert_eq!(load(&path).unwrap().frames(), 1_000);
}

#[test]
fn caf_tags_and_speaker_mask_round_trip() {
    let metadata = Metadata {
        info: vec![
            ("INAM".into(), "Tone".into()),
            ("ICMT".into(), "A test file".into()),
            ("tempo".into(), "120".into()),
        ],
        channel_mask: Some(0b1011), // FL FR LFE
        ..Metadata::default()
    };
    let path = scratch("meta.caf");
    let file = music(3, 500);
    write_caf(&path, &file, WavFormat::Float32, &metadata).unwrap();
    assert_eq!(read_metadata(&path).unwrap(), metadata);
    assert_eq!(load(&path).unwrap(), file);
}

#[test]
fn caf_markers_regions_loops_and_instrument_round_trip() {
    let metadata = full_metadata();
    let path = scratch("markers.caf");
    write_caf(&path, &music(2, 1_000), WavFormat::Pcm24, &metadata).unwrap();
    let back = read_metadata(&path).unwrap();
    // CAF keeps positions, labels, region lengths, two loops (no direction or count:
    // they read as forward, forever), the root key, tuning and the instrument; cue notes
    // have no place.
    let expected_cues: Vec<Cue> = metadata
        .cues
        .iter()
        .map(|cue| Cue {
            note: None,
            ..cue.clone()
        })
        .collect();
    assert_eq!(back.cues, expected_cues);
    assert_eq!(
        back.loops,
        metadata
            .loops
            .iter()
            .map(|l| SampleLoop {
                kind: LoopKind::Forward,
                play_count: 0,
                ..*l
            })
            .collect::<Vec<_>>()
    );
    assert_eq!(back.root_key, Some(62));
    assert!((back.fine_tune_cents - -20.0).abs() < 1e-3);
    assert_eq!(back.instrument, metadata.instrument);
    assert_eq!(back.info, metadata.info);
    assert_eq!(load(&path).unwrap().frames(), 1_000);
}

/// A CAF written by Core Audio's `AudioFile` API (kAudioFilePropertyMarkerList and
/// RegionList; how it was made is in tests/fixtures/README.md).
#[test]
fn reads_the_markers_core_audio_writes() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/markers-core-audio.caf");
    let metadata = read_metadata(&path).unwrap();
    assert_eq!(
        metadata.cues,
        vec![
            Cue {
                position: 10,
                label: Some("Hit".into()),
                note: None,
                length: 0
            },
            Cue {
                position: 400,
                label: Some("Verse".into()),
                note: None,
                length: 250
            },
        ]
    );
    assert_eq!(
        metadata.loops,
        vec![SampleLoop {
            start: 100,
            end: 900,
            kind: LoopKind::Forward,
            play_count: 0
        }]
    );
    assert_eq!(load(&path).unwrap().frames(), 2_000);
}

#[test]
fn damaged_caf_marker_chunks_are_ignored_not_panics() {
    let path = scratch("damaged-markers.caf");
    write_caf(
        &path,
        &music(1, 100),
        WavFormat::Pcm16 { dither: false },
        &full_metadata(),
    )
    .unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let header = bytes.len() - 200;
    for end in 0..header {
        let _ = nova_audio_io::metadata::parse(&bytes[..end]);
    }
    for at in 8..header {
        for value in [0x00, 0xff, 0x7f, 0x80] {
            let mut bad = bytes.clone();
            bad[at] = value;
            let metadata = nova_audio_io::metadata::parse(&bad);
            assert!(metadata.cues.len() <= 4096 && metadata.loops.len() <= 2);
        }
    }
}

/// Converts `path` to a 32-bit float WAV with afconvert (Core Audio's own reader), or
/// `None` where there is no afconvert.
fn afconvert(path: &Path) -> Option<AudioFile> {
    let out = path.with_extension("afconvert.wav");
    let status = Command::new("afconvert")
        .args(["-f", "WAVE", "-d", "LEF32"])
        .arg(path)
        .arg(&out)
        .output()
        .ok()?;
    assert!(
        status.status.success(),
        "afconvert refused {}: {}",
        path.display(),
        String::from_utf8_lossy(&status.stderr)
    );
    Some(load(&out).unwrap())
}

#[test]
fn core_audio_reads_the_files_nova_writes() {
    let file = music(2, 2_000);
    let mut paths = Vec::new();
    for (format, _) in FORMATS {
        if format != WavFormat::Pcm8 {
            let caf = scratch(&format!("apple-{format:?}.caf"));
            write_caf(&caf, &file, format, &full_metadata()).unwrap();
            paths.push((caf, format));
        }
        let aiff = scratch(&format!("apple-{format:?}.aiff"));
        write_aiff(&aiff, &file, format, &Metadata::default()).unwrap();
        let wav = scratch(&format!("apple-{format:?}.wav"));
        write_wav_with(&wav, &file, format, &full_metadata()).unwrap();
        paths.extend([(aiff, format), (wav, format)]);
    }
    let rf64 = scratch("apple-rf64.wav");
    write_wav_as(
        &rf64,
        &file,
        WavFormat::Pcm24,
        &full_metadata(),
        WavContainer::Rf64,
    )
    .unwrap();
    paths.push((rf64, WavFormat::Pcm24));
    for (path, format) in paths {
        let Some(converted) = afconvert(&path) else {
            eprintln!("no afconvert: skipped");
            return;
        };
        let step = FORMATS.iter().find(|(f, _)| *f == format).unwrap().1;
        let mut expected = file.clone();
        expected.channels.truncate(converted.channels.len());
        assert_close(&converted, &expected, step, &path.display().to_string());
    }
}

fn test_file(channels: usize, frames: usize) -> AudioFile {
    AudioFile {
        channels: (0..channels)
            .map(|c| {
                let mut channel: Vec<f32> = (0..frames)
                    .map(|n| (n as f32 * 0.01 * (c + 1) as f32).sin() * 0.8)
                    .collect();
                channel[0] = 1.0;
                channel[1] = -1.0;
                channel
            })
            .collect(),
        sample_rate: 44_100,
    }
}

#[test]
fn metadata_round_trips_and_the_audio_still_loads() {
    use nova_audio_io::{
        BroadcastWav, Cue, LoopKind, Metadata, SampleLoop, read_metadata, write_wav_with,
    };
    let file = test_file(2, 4_001);
    let metadata = Metadata {
        root_key: Some(57),
        fine_tune_cents: 25.0,
        loops: vec![
            SampleLoop {
                start: 1_000,
                end: 3_000,
                kind: LoopKind::Forward,
                play_count: 0,
            },
            SampleLoop {
                start: 10,
                end: 20,
                kind: LoopKind::PingPong,
                play_count: 3,
            },
        ],
        cues: vec![
            Cue {
                position: 0,
                label: Some("Attack".into()),
                ..Cue::default()
            },
            Cue {
                position: 2_500,
                ..Cue::default()
            },
        ],
        broadcast: Some(BroadcastWav {
            description: "Nova test".into(),
            originator: "nova_audio_io".into(),
            time_reference: 1 << 33,
            ..BroadcastWav::default()
        }),
        ..Metadata::default()
    };
    for format in [
        WavFormat::Pcm16 { dither: false },
        WavFormat::Pcm24,
        WavFormat::Float32,
    ] {
        let path = scratch(&format!("meta-{format:?}.wav"));
        write_wav_with(&path, &file, format, &metadata).unwrap();
        let read = read_metadata(&path).unwrap();
        assert!((read.fine_tune_cents - 25.0).abs() < 1e-3);
        // 24-bit files are extensible: they carry a speaker mask.
        let mask = (format == WavFormat::Pcm24).then_some(0b11);
        assert_eq!(read.channel_mask, mask);
        assert_eq!(
            Metadata {
                fine_tune_cents: 25.0,
                channel_mask: None,
                ..read
            },
            metadata
        );
        // Players that ignore the chunks still read the audio.
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.frames(), 4_001);
    }
    // A plain WAV has none.
    let path = scratch("plain.wav");
    write_wav(&path, &file, WavFormat::Pcm16 { dither: false }).unwrap();
    assert_eq!(read_metadata(&path).unwrap(), Metadata::default());
}

#[test]
fn aiff_round_trips_with_markers_and_loop() {
    use nova_audio_io::{Cue, LoopKind, Metadata, SampleLoop, read_metadata, write_aiff};
    let file = test_file(2, 3_001);
    let metadata = Metadata {
        root_key: Some(48),
        fine_tune_cents: -12.0,
        loops: vec![SampleLoop {
            start: 500,
            end: 2_500,
            kind: LoopKind::Forward,
            play_count: 0,
        }],
        cues: vec![Cue {
            position: 100,
            label: Some("Hit".into()),
            ..Cue::default()
        }],
        ..Metadata::default()
    };
    for (format, tolerance) in [
        (WavFormat::Pcm16 { dither: false }, 0.5 / 32_768.0),
        (WavFormat::Pcm24, 0.5 / 8_388_608.0),
        (WavFormat::Float32, 0.0),
    ] {
        let path = scratch(&format!("out-{format:?}.aiff"));
        write_aiff(&path, &file, format, &metadata).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!((loaded.sample_rate, loaded.frames()), (44_100, 3_001));
        for (a, b) in loaded
            .channels
            .iter()
            .flatten()
            .zip(file.channels.iter().flatten())
        {
            // Full scale (+1.0) clips to the largest integer, one LSB below.
            let expected = if *b >= 1.0 { 1.0 - 2.0 * tolerance } else { *b };
            assert!(
                (a - expected).abs() <= tolerance + 1e-7,
                "{format:?}: {a} vs {b}"
            );
        }
        let read = read_metadata(&path).unwrap();
        assert_eq!(read.root_key, Some(48));
        assert_eq!(read.fine_tune_cents, -12.0);
        assert_eq!(read.loops, metadata.loops);
        assert_eq!(
            read.cues[0],
            Cue {
                position: 100,
                label: Some("Hit".into()),
                ..Cue::default()
            }
        );
    }
}

#[test]
fn metadata_is_read_without_reading_the_audio() {
    use nova_audio_io::{Cue, Metadata, read_metadata, write_wav_with};
    // ~23 MB of audio, metadata after it: read_metadata must still find it.
    let file = test_file(2, 3_000_000);
    let metadata = Metadata {
        root_key: Some(40),
        cues: vec![Cue {
            position: 2_999_000,
            label: Some("End".into()),
            ..Cue::default()
        }],
        ..Metadata::default()
    };
    let path = scratch("long-meta.wav");
    write_wav_with(&path, &file, WavFormat::Float32, &metadata).unwrap();
    let read = read_metadata(&path).unwrap();
    assert_eq!(read.root_key, Some(40));
    assert_eq!(read.cues, metadata.cues);
    let _ = std::fs::remove_file(&path);
}
