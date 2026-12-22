//! `MappedReader` reads what the decoder reads from every uncompressed format, and
//! refuses damaged headers without panicking.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
// Channel-by-channel comparisons read best as index loops.
#![expect(
    clippy::needless_range_loop,
    reason = "the loops index several channels by the same frame"
)]

use nova_audio_io::{
    AudioFile, MappedReader, Metadata, WavContainer, WavFormat, write_aiff, write_wav, write_wav_as,
};

mod common;

use common::scratch;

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
fn memory_mapped_reads_match_the_decoder_for_every_format() {
    let file = music(3, 3_001);
    let mut paths = Vec::new();
    for format in [
        WavFormat::Pcm8,
        WavFormat::Pcm16 { dither: false },
        WavFormat::Pcm24,
        WavFormat::Pcm32,
        WavFormat::Float32,
        WavFormat::Float64,
    ] {
        let wav = scratch(&format!("mapped-{format:?}.wav"));
        write_wav(&wav, &file, format).unwrap();
        let rf64 = scratch(&format!("mapped-{format:?}.rf64.wav"));
        write_wav_as(
            &rf64,
            &file,
            format,
            &Metadata::default(),
            WavContainer::Rf64,
        )
        .unwrap();
        let aiff = scratch(&format!("mapped-{format:?}.aiff"));
        write_aiff(&aiff, &file, format, &Metadata::default()).unwrap();
        paths.extend([wav, rf64, aiff]);
    }
    for path in &paths {
        let decoded = nova_audio_io::load(path).unwrap();
        let mapped = MappedReader::open(path).unwrap();
        assert_eq!(
            (
                mapped.channel_count(),
                mapped.sample_rate(),
                mapped.frames()
            ),
            (3, 48_000, 3_001),
            "{}",
            path.display()
        );
        let mut out = vec![vec![0.0_f32; 3_001]; 4];
        assert_eq!(mapped.read(0, &mut out), 3_001);
        for c in 0..3 {
            for n in 0..3_001 {
                assert!(
                    (out[c][n] - decoded.channels[c][n]).abs() < 1e-6,
                    "{} channel {c} frame {n}",
                    path.display()
                );
            }
        }
        assert!(out[3].iter().all(|&x| x == 0.0));
        assert_eq!(mapped.sample(1, 1_234), decoded.channels[1][1_234]);
        assert_eq!(mapped.sample(9, 0), 0.0);
        assert_eq!(mapped.sample(0, 99_999), 0.0);
        let mut tail = vec![vec![1.0_f32; 10]; 3];
        assert_eq!(mapped.read(2_995, &mut tail), 6);
        assert!(tail[0][6..].iter().all(|&x| x == 0.0));
        assert_eq!(mapped.read(10_000, &mut tail), 0);
        let levels = mapped.read_max_levels(0, 3_001);
        let (low, high) = nova_dsp::buffer::min_max(&decoded.channels[2]);
        assert!((levels[2].0 - low).abs() < 1e-6 && (levels[2].1 - high).abs() < 1e-6);
        mapped.touch(0, 3_001);
    }
    // Several threads read one map at once.
    let mapped = MappedReader::open(&paths[4]).unwrap();
    std::thread::scope(|scope| {
        for t in 0..4u64 {
            let mapped = &mapped;
            scope.spawn(move || {
                let mut block = vec![vec![0.0_f32; 64]; 3];
                for start in (t * 100..3_000).step_by(256) {
                    mapped.read(start, &mut block);
                    assert_eq!(block[0][0], mapped.sample(0, start));
                }
            });
        }
    });
    // Compressed files are refused.
    assert!(
        MappedReader::open(env!("CARGO_MANIFEST_DIR").to_string() + "/tests/fixtures/tone.flac")
            .is_err()
    );
}

#[test]
fn damaged_headers_never_panic_the_memory_mapped_reader() {
    let file = music(2, 200);
    let wav = scratch("damaged.wav");
    write_wav(&wav, &file, WavFormat::Pcm24).unwrap();
    let aiff = scratch("damaged.aiff");
    write_aiff(&aiff, &file, WavFormat::Float32, &Metadata::default()).unwrap();
    for path in [wav, aiff] {
        let bytes = std::fs::read(&path).unwrap();
        let broken = scratch("broken.bin");
        let header = bytes.len().min(200);
        for end in 0..header {
            std::fs::write(&broken, &bytes[..end]).unwrap();
            if let Ok(mapped) = MappedReader::open(&broken) {
                let mut out = vec![vec![0.0_f32; 300]; 2];
                mapped.read(0, &mut out);
            }
        }
        for at in 0..header {
            for value in [0x00, 0xff, 0x7f] {
                let mut bad = bytes.clone();
                bad[at] = value;
                std::fs::write(&broken, &bad).unwrap();
                if let Ok(mapped) = MappedReader::open(&broken) {
                    let mut out = vec![vec![0.0_f32; 300]; 2];
                    mapped.read(0, &mut out);
                    mapped.read(u64::MAX - 5, &mut out);
                    let _ = mapped.read_max_levels(0, u64::MAX);
                    mapped.touch(0, u64::MAX);
                    assert!(out.iter().flatten().all(|x| x.is_finite()));
                }
            }
        }
    }
    let empty = scratch("empty.wav");
    std::fs::write(&empty, b"").unwrap();
    assert!(MappedReader::open(&empty).is_err());
}
