//! The writers: `write_wav` round-trips through `load`, clips and dithers; `WavWriter`,
//! `AiffWriter`, `CafWriter` and `FlacWriter` write in blocks what the whole-file
//! functions write at once, flush midway and complete their file when dropped; writers
//! copy from streams and sources; `ThreadedWriter` records from an audio thread.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

use std::time::Duration;

use nova_audio_io::{
    AiffWriter, AlacDepth, AudioFile, AudioStream, AudioWriter, CafWriter, FlacDepth, FlacWriter,
    Metadata, ThreadedWriter, WavFormat, WavWriter, load, write_aiff, write_alac, write_caf,
    write_flac, write_wav,
};

mod common;

use common::scratch;

#[global_allocator]
static ALLOC: nova_alloc_check::CheckingAllocator = nova_alloc_check::CheckingAllocator;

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

#[test]
fn wav_round_trips_through_load() {
    for (channels, frames) in [(1, 1_001), (2, 5_000), (6, 777)] {
        for (format, tolerance) in [
            (WavFormat::Pcm16 { dither: false }, 0.5 / 32_768.0),
            (WavFormat::Pcm24, 0.5 / 8_388_608.0),
            (WavFormat::Float32, 0.0),
        ] {
            let file = test_file(channels, frames);
            let path = scratch(&format!("round-{channels}-{format:?}.wav"));
            write_wav(&path, &file, format).unwrap();
            let loaded = load(&path).unwrap();
            assert_eq!(loaded.sample_rate, 44_100);
            assert_eq!(loaded.channels.len(), channels, "{format:?}");
            assert_eq!(loaded.frames(), frames, "{format:?}");
            let error = file
                .channels
                .iter()
                .flatten()
                .zip(loaded.channels.iter().flatten())
                .map(|(a, b)| {
                    // Integer formats top out one LSB below +1.0.
                    let a = if *a == 1.0 && format != WavFormat::Float32 {
                        1.0 - 2.0 * tolerance as f32
                    } else {
                        *a
                    };
                    (a - b).abs()
                })
                .fold(0.0_f32, f32::max);
            assert!(
                error <= tolerance as f32 * 1.001,
                "{channels} {format:?}: {error}"
            );
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[test]
fn wav_clips_and_silences_bad_values_and_refuses_bad_files() {
    let file = AudioFile {
        channels: vec![vec![1.5, -2.0, f32::NAN, 0.25]],
        sample_rate: 48_000,
    };
    let path = scratch("clip.wav");
    write_wav(&path, &file, WavFormat::Pcm24).unwrap();
    let loaded = load(&path).unwrap();
    assert!((loaded.channels[0][0] - 1.0).abs() < 1e-6);
    assert_eq!(loaded.channels[0][1], -1.0);
    assert_eq!(loaded.channels[0][2], 0.0);
    assert_eq!(loaded.channels[0][3], 0.25);
    write_wav(&path, &file, WavFormat::Float32).unwrap();
    assert_eq!(load(&path).unwrap().channels[0][0], 1.5);
    let none = AudioFile {
        channels: vec![],
        sample_rate: 48_000,
    };
    assert!(write_wav(&path, &none, WavFormat::Float32).is_err());
    let bad_rate = AudioFile {
        sample_rate: 10,
        ..file
    };
    assert!(write_wav(&path, &bad_rate, WavFormat::Float32).is_err());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn one_call_writers_replace_a_file_whole_and_leave_it_when_refused() {
    let dir = scratch("whole");
    std::fs::create_dir_all(&dir).unwrap();
    let file = test_file(2, 4_000);
    let none = AudioFile {
        channels: vec![],
        sample_rate: 48_000,
    };
    type Write = fn(&std::path::Path, &AudioFile) -> Result<(), nova_audio_io::AudioIoError>;
    let writers: [(&str, Write); 5] = [
        ("a.wav", |path, file| {
            write_wav(path, file, WavFormat::Pcm24)
        }),
        ("a.aiff", |path, file| {
            write_aiff(path, file, WavFormat::Pcm24, &Metadata::default())
        }),
        ("a.caf", |path, file| {
            write_caf(path, file, WavFormat::Pcm24, &Metadata::default())
        }),
        ("a.flac", |path, file| {
            write_flac(path, file, FlacDepth::Bits24)
        }),
        ("alac.caf", |path, file| {
            write_alac(path, file, AlacDepth::Bits24)
        }),
    ];
    for (name, write) in writers {
        let path = dir.join(name);
        std::fs::write(&path, b"what was there").unwrap();
        assert!(write(&path, &none).is_err(), "{name}");
        assert_eq!(std::fs::read(&path).unwrap(), b"what was there", "{name}");
        write(&path, &file).unwrap();
        assert_eq!(load(&path).unwrap().frames(), 4_000, "{name}");
    }
    let mut left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(
        left,
        ["a.aiff", "a.caf", "a.flac", "a.wav", "alac.caf"],
        "no temporary file stays behind"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn tpdf_dither_keeps_sub_lsb_signals() {
    let lsb = 1.0 / 32_768.0;
    let quiet: Vec<f32> = (0..48_000)
        .map(|n| (n as f32 * std::f32::consts::TAU * 100.0 / 48_000.0).sin() * 0.4 * lsb)
        .collect();
    let file = AudioFile {
        channels: vec![quiet.clone()],
        sample_rate: 48_000,
    };
    let path = scratch("dither.wav");
    write_wav(&path, &file, WavFormat::Pcm16 { dither: false }).unwrap();
    let truncated = load(&path).unwrap();
    // Undithered, a signal under half an LSB rounds away entirely.
    assert!(truncated.channels[0].iter().all(|x| *x == 0.0));
    write_wav(&path, &file, WavFormat::Pcm16 { dither: true }).unwrap();
    let dithered = &load(&path).unwrap().channels[0];
    // Dithered, it survives as signal plus noise: correlated with the original, unbiased,
    // and never more than 1.5 LSB off.
    let correlation: f32 = dithered.iter().zip(&quiet).map(|(a, b)| a * b).sum::<f32>()
        / quiet.iter().map(|x| x * x).sum::<f32>();
    assert!((correlation - 1.0).abs() < 0.2, "gain {correlation}");
    let mean = dithered.iter().sum::<f32>() / dithered.len() as f32;
    assert!(mean.abs() < 0.05 * lsb, "bias {mean}");
    let worst = dithered
        .iter()
        .zip(&quiet)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert!(worst <= 1.5 * lsb + 1e-9);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn dither_reaches_every_integer_depth() {
    // A signal of a third of a 24-bit step: rounded away without dither, kept as noise
    // with it.
    let tiny = 0.33 / 8_388_608.0;
    let quiet = vec![tiny; 4_000];
    for dither in [false, true] {
        let wav = scratch(&format!("dither-{dither}.wav"));
        let mut writer = WavWriter::create(&wav, 1, 48_000, WavFormat::Pcm24).unwrap();
        writer.set_dither(dither);
        writer.write(&[&quiet]).unwrap();
        writer.finish().unwrap();
        let aiff = scratch(&format!("dither-{dither}.aiff"));
        let mut writer =
            AiffWriter::create(&aiff, 1, 48_000, WavFormat::Pcm24, &Metadata::default()).unwrap();
        writer.set_dither(dither);
        writer.write(&[&quiet]).unwrap();
        writer.finish().unwrap();
        let caf = scratch(&format!("dither-{dither}.caf"));
        let mut writer =
            CafWriter::create(&caf, 1, 48_000, WavFormat::Pcm32, &Metadata::default()).unwrap();
        writer.set_dither(dither);
        writer
            .write(&[&vec![0.33 / 2_147_483_648.0; 4_000]])
            .unwrap();
        writer.finish().unwrap();
        for path in [wav, aiff, caf] {
            let back = nova_audio_io::load(&path).unwrap();
            let nonzero = back.channels[0].iter().filter(|&&x| x != 0.0).count();
            if dither {
                // Roughly a third of the samples land on a step; the mean stays near the
                // signal.
                assert!(nonzero > 500, "{}: {nonzero}", path.display());
            } else {
                assert_eq!(nonzero, 0, "{}", path.display());
            }
        }
    }
}

#[test]
fn a_wav_written_in_blocks_matches_one_written_whole() {
    use nova_audio_io::{WavWriter, load};
    let frames = 10_001; // odd, so 16-bit mono needs a pad byte
    let channel: Vec<f32> = (0..frames)
        .map(|n| (n as f32 * 0.003).sin() * 0.7)
        .collect();
    for format in [
        WavFormat::Float32,
        WavFormat::Pcm24,
        WavFormat::Pcm16 { dither: false },
    ] {
        let whole = scratch("whole.wav");
        let file = AudioFile {
            channels: vec![channel.clone()],
            sample_rate: 44_100,
        };
        write_wav(&whole, &file, format).unwrap();
        let blocks = scratch("blocks.wav");
        let mut writer = WavWriter::create(&blocks, 1, 44_100, format).unwrap();
        for block in channel.chunks(333) {
            writer.write(&[block]).unwrap();
        }
        assert_eq!(writer.finish().unwrap(), frames as u64);
        // The same bytes, plus the JUNK chunk that keeps room for RF64's ds64.
        let mut written = std::fs::read(&blocks).unwrap();
        assert_eq!(&written[12..20], b"JUNK\x1c\0\0\0", "{format:?}");
        written.drain(12..48);
        let size = u32::from_le_bytes(written[4..8].try_into().unwrap()) - 36;
        written[4..8].copy_from_slice(&size.to_le_bytes());
        assert_eq!(written, std::fs::read(&whole).unwrap(), "{format:?}");
        assert_eq!(load(&blocks).unwrap().frames(), frames);
    }
    // Missing channels are written as silence.
    let path = scratch("missing.wav");
    let mut writer = WavWriter::create(&path, 2, 48_000, WavFormat::Float32).unwrap();
    writer.write(&[[0.5_f32; 10]]).unwrap();
    writer.finish().unwrap();
    let back = load(&path).unwrap();
    assert_eq!(back.channels[0], vec![0.5; 10]);
    assert_eq!(back.channels[1], vec![0.0; 10]);
    assert!(WavWriter::create(scratch("bad.wav"), 0, 48_000, WavFormat::Float32).is_err());
}

#[test]
fn aiff_and_caf_written_in_blocks_match_whole_files_and_flush_midway() {
    let file = music(2, 5_001);
    let metadata = Metadata {
        info: vec![("INAM".to_string(), "Blocks".to_string())],
        ..Metadata::default()
    };
    for format in [
        WavFormat::Pcm16 { dither: false },
        WavFormat::Pcm24,
        WavFormat::Float32,
    ] {
        let whole = scratch("whole.aiff");
        write_aiff(&whole, &file, format, &metadata).unwrap();
        let blocks = scratch("blocks.aiff");
        let mut writer = AiffWriter::create(&blocks, 2, 48_000, format, &metadata).unwrap();
        writer
            .write(&[&file.channels[0][..1_000], &file.channels[1][..1_000]])
            .unwrap();
        writer.flush().unwrap();
        // Readable now, with what's written so far.
        assert_eq!(nova_audio_io::load(&blocks).unwrap().frames(), 1_000);
        writer
            .write(&[&file.channels[0][1_000..], &file.channels[1][1_000..]])
            .unwrap();
        assert_eq!(writer.finish().unwrap(), 5_001);
        assert_eq!(
            std::fs::read(&whole).unwrap(),
            std::fs::read(&blocks).unwrap(),
            "AIFF {format:?}"
        );

        let whole = scratch("whole.caf");
        write_caf(&whole, &file, format, &metadata).unwrap();
        let blocks = scratch("blocks.caf");
        let mut writer = CafWriter::create(&blocks, 2, 48_000, format, &metadata).unwrap();
        for start in (0..5_001).step_by(777) {
            let end = (start + 777).min(5_001);
            writer
                .write(&[&file.channels[0][start..end], &file.channels[1][start..end]])
                .unwrap();
            if start == 777 {
                writer.flush().unwrap();
                assert_eq!(nova_audio_io::load(&blocks).unwrap().frames(), 1_554);
            }
        }
        assert_eq!(writer.finish().unwrap(), 5_001);
        assert_eq!(
            std::fs::read(&whole).unwrap(),
            std::fs::read(&blocks).unwrap(),
            "CAF {format:?}"
        );
    }
    assert!(
        CafWriter::create(
            scratch("8.caf"),
            1,
            48_000,
            WavFormat::Pcm8,
            &Metadata::default()
        )
        .is_err()
    );
    assert!(
        AiffWriter::create(
            scratch("0.aiff"),
            0,
            48_000,
            WavFormat::Pcm16 { dither: false },
            &Metadata::default()
        )
        .is_err()
    );
    // A WAV flushed midway reads back with the frames so far.
    let path = scratch("flushed.wav");
    let mut writer = WavWriter::create(&path, 2, 48_000, WavFormat::Pcm24).unwrap();
    writer
        .write(&[&file.channels[0][..2_000], &file.channels[1][..2_000]])
        .unwrap();
    writer.flush().unwrap();
    assert_eq!(nova_audio_io::load(&path).unwrap().frames(), 2_000);
    writer
        .write(&[&file.channels[0][2_000..], &file.channels[1][2_000..]])
        .unwrap();
    writer.finish().unwrap();
    assert_eq!(nova_audio_io::load(&path).unwrap().frames(), 5_001);
}

#[test]
fn flac_written_in_blocks_decodes_like_one_written_whole_and_flushes_midway() {
    let file = music(2, 10_001);
    let metadata = Metadata {
        info: vec![("INAM".to_string(), "Blocks".to_string())],
        ..Metadata::default()
    };
    for depth in [FlacDepth::Bits16 { dither: false }, FlacDepth::Bits24] {
        let whole = scratch("whole.flac");
        nova_audio_io::write_flac(&whole, &file, depth).unwrap();
        let blocks = scratch("blocks.flac");
        let mut writer = FlacWriter::create(&blocks, 2, 48_000, depth, &metadata).unwrap();
        let mut start = 0;
        for size in [1, 4_095, 4_096, 333, 1_476] {
            writer
                .write(&[
                    &file.channels[0][start..start + size],
                    &file.channels[1][start..start + size],
                ])
                .unwrap();
            start += size;
            if start == 4_096 {
                // One whole block is encoded: readable now, with that block.
                writer.flush().unwrap();
                assert_eq!(nova_audio_io::load(&blocks).unwrap().frames(), 4_096);
            }
        }
        assert_eq!(writer.finish().unwrap(), 10_001);
        let (a, b) = (
            nova_audio_io::load(&whole).unwrap(),
            nova_audio_io::load(&blocks).unwrap(),
        );
        assert_eq!(a, b, "{depth:?}");
        assert_eq!(
            nova_audio_io::read_metadata(&blocks).unwrap().info("INAM"),
            Some("Blocks")
        );
        let stream = AudioStream::open(&blocks).unwrap();
        assert_eq!(stream.frames(), Some(10_001));
    }
    // Recorded on a thread, dithered 16-bit.
    let recorded = scratch("recorded.flac");
    let writer = FlacWriter::create(
        &recorded,
        1,
        44_100,
        FlacDepth::Bits16 { dither: true },
        &Metadata::default(),
    )
    .unwrap();
    let mut threaded = ThreadedWriter::new(writer, 16_384).unwrap();
    threaded.flush_every(4_096);
    let mut done = 0;
    while done < 10_000 {
        done += threaded.push(&[&file.channels[0][done..10_000]]);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(threaded.finish().unwrap(), 10_000);
    assert_eq!(nova_audio_io::load(&recorded).unwrap().frames(), 10_000);
    assert!(
        FlacWriter::create(
            scratch("9.flac"),
            9,
            48_000,
            FlacDepth::Bits24,
            &Metadata::default()
        )
        .is_err()
    );
}

#[test]
fn a_writer_dropped_without_finish_still_completes_its_file() {
    use nova_audio_io::{AiffWriter, CafWriter, FlacDepth, FlacWriter, Metadata, WavWriter};
    let file = test_file(2, 5_001);
    let blocks = [&file.channels[0][..], &file.channels[1][..]];
    let format = WavFormat::Pcm24;
    let none = Metadata::default();

    let wav = scratch("dropped.wav");
    let mut writer = WavWriter::create(&wav, 2, 48_000, format).unwrap();
    writer.write(&blocks).unwrap();
    drop(writer);
    let aiff = scratch("dropped.aiff");
    let mut writer = AiffWriter::create(&aiff, 2, 48_000, format, &none).unwrap();
    writer.write(&blocks).unwrap();
    drop(writer);
    let caf = scratch("dropped.caf");
    let mut writer = CafWriter::create(&caf, 2, 48_000, format, &none).unwrap();
    writer.write(&blocks).unwrap();
    drop(writer);
    // 5,001 frames leave a short last block, which only finishing encodes.
    let flac = scratch("dropped.flac");
    let mut writer = FlacWriter::create(&flac, 2, 48_000, FlacDepth::Bits24, &none).unwrap();
    writer.write(&blocks).unwrap();
    drop(writer);

    for path in [wav, aiff, caf, flac] {
        let back = load(&path).unwrap();
        assert_eq!(back.frames(), 5_001, "{}", path.display());
        assert!(
            (back.channels[1][5_000] - file.channels[1][5_000]).abs() < 1e-6,
            "{}",
            path.display()
        );
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn writers_copy_from_streams_and_sources_and_record_on_a_thread() {
    let source_path = scratch("copy-source.wav");
    let file = music(2, 10_000);
    write_wav(&source_path, &file, WavFormat::Float32).unwrap();
    // From a stream: all of it, then part of it from a position.
    let copy = scratch("copy.caf");
    let mut writer =
        CafWriter::create(&copy, 2, 48_000, WavFormat::Float32, &Metadata::default()).unwrap();
    let mut stream = AudioStream::open(&source_path).unwrap();
    assert_eq!(writer.write_from_stream(&mut stream, None).unwrap(), 10_000);
    stream.seek(9_000).unwrap();
    assert_eq!(
        writer.write_from_stream(&mut stream, Some(500)).unwrap(),
        500
    );
    writer.finish().unwrap();
    let back = nova_audio_io::load(&copy).unwrap();
    assert_eq!(back.frames(), 10_500);
    assert_eq!(back.channels[1][10_000..], file.channels[1][9_000..9_500]);
    // From a source: a 1 kHz tone.
    let toned = scratch("tone.aiff");
    let mut writer =
        AiffWriter::create(&toned, 1, 48_000, WavFormat::Float32, &Metadata::default()).unwrap();
    let mut tone = nova_dsp::source::ToneSource::new(1_000.0, 0.5);
    writer.write_from_source(&mut tone, 4_800).unwrap();
    writer.finish().unwrap();
    let back = nova_audio_io::load(&toned).unwrap();
    assert_eq!(back.frames(), 4_800);
    let (low, high) = nova_dsp::buffer::min_max(&back.channels[0]);
    assert!(low < -0.49 && high > 0.49);
    // The threaded writer records an AIFF, flushing as it goes.
    let recorded = scratch("recorded.aiff");
    let writer =
        AiffWriter::create(&recorded, 2, 48_000, WavFormat::Pcm24, &Metadata::default()).unwrap();
    let mut threaded = ThreadedWriter::new(writer, 8_192).unwrap();
    threaded.flush_every(1_000);
    for start in (0..10_000).step_by(500) {
        let mut done = 0;
        while done < 500 {
            let from = start + done;
            done += threaded.push(&[
                &file.channels[0][from..start + 500],
                &file.channels[1][from..start + 500],
            ]);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    assert_eq!(threaded.finish().unwrap(), 10_000);
    assert_eq!(nova_audio_io::load(&recorded).unwrap().frames(), 10_000);
    // Writers as trait objects.
    let boxed: Box<dyn AudioWriter> =
        Box::new(WavWriter::create(scratch("boxed.wav"), 1, 48_000, WavFormat::Float32).unwrap());
    assert_eq!(
        (boxed.channel_count(), boxed.sample_rate(), boxed.frames()),
        (1, 48_000, 0)
    );
    assert_eq!(boxed.finish_boxed().unwrap(), 0);
}

#[test]
fn the_threaded_writer_records_from_the_audio_thread() {
    use nova_audio_io::{ThreadedWriter, load};
    let path = scratch("threaded.wav");
    // The recording is three times the ring, so the thread must write while the audio
    // thread pushes. A push that doesn't all fit (a loaded machine can stall the thread)
    // counts the rest as dropped; the test pushes that rest again later.
    let mut writer =
        ThreadedWriter::create_wav(&path, 2, 48_000, WavFormat::Float32, 8192).unwrap();
    let mut expected = 0_usize;
    let mut refused = 0_u64;
    let mut left = [0.0_f32; 128];
    let mut right = [0.0_f32; 128];
    for _ in 0..200 {
        for n in 0..128 {
            left[n] = (expected + n) as f32 / 65_536.0;
            right[n] = -left[n];
        }
        let mut done = 0;
        while done < 128 {
            let pushed =
                nova_alloc_check::assert_no_alloc(|| writer.push(&[&left[done..], &right[done..]]));
            refused += (128 - done - pushed) as u64;
            done += pushed;
            // About real time, so the thread writes while the audio thread pushes.
            std::thread::sleep(Duration::from_micros(200));
        }
        expected += 128;
    }
    assert_eq!(writer.dropped(), refused);
    assert_eq!(writer.finish().unwrap(), expected as u64);
    let back = load(&path).unwrap();
    assert_eq!(back.frames(), expected);
    for n in [0, 1, 4095, 4096, expected - 1] {
        assert_eq!(back.channels[0][n], n as f32 / 65_536.0);
        assert_eq!(back.channels[1][n], -(n as f32 / 65_536.0));
    }

    // A ring too small for a burst keeps what fits and counts the rest.
    let path = scratch("burst.wav");
    let mut writer =
        ThreadedWriter::create_wav(&path, 1, 48_000, WavFormat::Float32, 4096).unwrap();
    let burst = vec![0.25_f32; 20_000];
    let pushed = writer.push(&[&burst[..]]);
    assert!(pushed <= 4096);
    assert_eq!(writer.dropped(), (20_000 - pushed) as u64);
    assert_eq!(writer.finish().unwrap(), pushed as u64);
}
