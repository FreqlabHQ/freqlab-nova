//! `AudioStream` reads the same audio as `load` whatever the chunk size, seeks to exact
//! frames (reopening only the files that need it), reads ranges, finds levels and
//! reports tags; `SubsectionReader` reads part of a file as a file of its own.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests); what they use depends on the target"
)]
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
    AudioFile, AudioStream, Metadata, SubsectionReader, WavFormat, load, write_wav, write_wav_with,
};

mod common;

use common::{fixture, scratch};

/// Left: silence, then a 0.5 sine from frame 3000. Right: silence, then 0.9 from 6000.
fn levels_file() -> AudioFile {
    let left = (0..10_000)
        .map(|n| {
            if n < 3_000 {
                0.0
            } else {
                0.5 * (n as f32 * 0.05).sin()
            }
        })
        .collect();
    let right = (0..10_000)
        .map(|n| if n < 6_000 { 0.0 } else { 0.9 })
        .collect();
    AudioFile {
        channels: vec![left, right],
        sample_rate: 48_000,
    }
}

/// Reads a whole stream in chunks of `chunk` frames.
fn read_all(stream: &mut AudioStream, chunk: usize) -> Vec<Vec<f32>> {
    let mut all = vec![Vec::new(); stream.channel_count()];
    let mut buffers = vec![vec![0.0; chunk]; stream.channel_count()];
    loop {
        let frames = stream.read(&mut buffers).unwrap();
        for (target, buffer) in all.iter_mut().zip(&buffers) {
            target.extend_from_slice(&buffer[..frames]);
        }
        if frames < chunk {
            assert!(stream.is_finished());
            assert!(
                buffers
                    .iter()
                    .all(|b| b[frames..].iter().all(|x| *x == 0.0))
            );
            return all;
        }
    }
}

#[test]
fn streaming_in_chunks_equals_load() {
    for name in ["tone.wav", "tone.aiff", "tone.flac", "tone.mp3", "tone.ogg"] {
        let whole = load(fixture(name)).unwrap();
        for chunk in [1, 333, 4_096, 20_000] {
            let mut stream = AudioStream::open(fixture(name)).unwrap();
            assert_eq!(stream.channel_count(), 2);
            assert_eq!(stream.sample_rate(), 44_100);
            let streamed = read_all(&mut stream, chunk);
            assert_eq!(streamed, whole.channels, "{name} in chunks of {chunk}");
            assert_eq!(stream.position(), whole.frames() as u64);
            let mut buffers = vec![vec![1.0; 16]; 2];
            assert_eq!(stream.read(&mut buffers).unwrap(), 0);
            assert!(buffers.iter().flatten().all(|x| *x == 0.0));
        }
    }
    let stream = AudioStream::open(fixture("tone.wav")).unwrap();
    assert_eq!(stream.frames(), Some(11_025));
}

#[test]
fn streams_seek_to_exact_frames() {
    for name in ["tone.wav", "tone.aiff", "tone.flac"] {
        let whole = load(fixture(name)).unwrap();
        let mut stream = AudioStream::open(fixture(name)).unwrap();
        for target in [5_000_u64, 17, 10_999, 0, 4_097] {
            stream.seek(target).unwrap();
            assert_eq!(stream.position(), target);
            let rest = read_all(&mut stream, 700);
            for (streamed, original) in rest.iter().zip(&whole.channels) {
                assert_eq!(
                    streamed[..],
                    original[target as usize..],
                    "{name} at {target}"
                );
            }
        }
        // Backwards from the middle (without reaching the end first).
        stream.seek(6_000).unwrap();
        let mut some = vec![vec![0.0; 100]; 2];
        assert_eq!(stream.read(&mut some).unwrap(), 100);
        assert_eq!(some[1][..], whole.channels[1][6_000..6_100]);
        stream.seek(33).unwrap();
        let rest = read_all(&mut stream, 4_096);
        assert_eq!(rest[0][..], whole.channels[0][33..], "{name} back to 33");
        stream.seek(1_000_000).unwrap();
        let mut buffers = vec![vec![0.0; 16]; 2];
        assert_eq!(stream.read(&mut buffers).unwrap(), 0);
        stream.seek(0).unwrap();
        assert_eq!(stream.read(&mut buffers).unwrap(), 16);
    }
}

/// Uncompressed files seek back in the reader they have, at the end of the file too:
/// with the file gone from its folder there is nothing to open again. The others reopen,
/// and still land where they were asked.
#[cfg(unix)]
#[test]
fn backward_seeks_reopen_only_the_files_that_need_it() {
    for (name, in_place) in [
        ("tone.wav", true),
        ("tone-rf64.wav", true),
        ("tone.aiff", true),
        ("tone.caf", true),
        ("tone.flac", false),
        ("tone-alac.caf", false),
        ("tone-alac.m4a", false),
    ] {
        let whole = load(fixture(name)).unwrap();
        let copy = scratch(&format!("seek-back-{name}"));
        std::fs::copy(fixture(name), &copy).unwrap();
        let mut stream = AudioStream::open(&copy).unwrap();
        let mut some = vec![vec![0.0; 500]; whole.channels.len()];
        // From the end of the file, then from the middle of it.
        for target in [1_234, 17, 6_000, 33] {
            if target < 2_000 {
                read_all(&mut stream, 4_096);
                assert!(stream.is_finished(), "{name}");
            }
            stream.seek(target as u64).unwrap();
            assert_eq!(stream.read(&mut some).unwrap(), 500, "{name}");
            assert_eq!(
                some[0][..],
                whole.channels[0][target..target + 500],
                "{name} at {target}"
            );
        }

        std::fs::remove_file(&copy).unwrap();
        assert_eq!(stream.seek(40).is_ok(), in_place, "{name}");
        if in_place {
            assert_eq!(stream.read(&mut some).unwrap(), 500, "{name}");
            assert_eq!(some[0][..], whole.channels[0][40..540], "{name}");
        }
    }
}

#[test]
fn stream_channel_mapping_and_errors() {
    let whole = load(fixture("tone.wav")).unwrap();
    let mut stream = AudioStream::open(fixture("tone.wav")).unwrap();
    // Three buffers for a stereo file: the third is silent. One buffer: left only.
    let mut three = vec![vec![1.0; 100]; 3];
    assert_eq!(stream.read(&mut three).unwrap(), 100);
    assert_eq!(three[0][..], whole.channels[0][..100]);
    assert_eq!(three[1][..], whole.channels[1][..100]);
    assert!(three[2].iter().all(|x| *x == 0.0));
    let mut one = [vec![0.0; 50]];
    assert_eq!(stream.read(&mut one).unwrap(), 50);
    assert_eq!(one[0][..], whole.channels[0][100..150]);
    // No buffers or empty buffers read nothing.
    let mut none: [Vec<f32>; 0] = [];
    assert_eq!(stream.read(&mut none).unwrap(), 0);
    assert_eq!(stream.position(), 150);

    fn is_send<T: Send>(_: &T) {}
    is_send(&stream);

    assert!(AudioStream::open(fixture("missing.wav")).is_err());
    let garbage = scratch("garbage.wav");
    std::fs::write(&garbage, b"RIFF\xff\xff\xff\xffWAVEfmt junk").unwrap();
    assert!(AudioStream::open(&garbage).is_err());
    let _ = std::fs::remove_file(&garbage);
}

#[test]
fn streams_read_ranges_find_levels_and_report_tags() {
    let path = scratch("levels.wav");
    let file = levels_file();
    let metadata = Metadata {
        info: vec![("INAM".to_string(), "Levels".to_string())],
        ..Metadata::default()
    };
    write_wav_with(&path, &file, WavFormat::Float32, &metadata).unwrap();
    let mut stream = AudioStream::open(&path).unwrap();
    assert!(
        stream
            .tags()
            .iter()
            .any(|(id, value)| id == "INAM" && value == "Levels"),
        "{:?}",
        stream.tags()
    );
    // Ranges, out of order.
    let mut part = vec![vec![0.0_f32; 100]; 2];
    for start in [7_000_u64, 2_950, 9_950] {
        let got = stream.read_range(start, &mut part).unwrap();
        let expected = (10_000 - start as usize).min(100);
        assert_eq!(got, expected);
        for c in 0..2 {
            assert_eq!(
                part[c][..got],
                file.channels[c][start as usize..start as usize + got]
            );
            assert!(part[c][got..].iter().all(|&x| x == 0.0));
        }
    }
    // Levels: the right channel is 0 then 0.9; the left reaches ±0.5 after 3000.
    let levels = stream.read_max_levels(0, 10_000).unwrap();
    assert_eq!(levels[1], (0.0, 0.9));
    assert!(levels[0].0 < -0.49 && levels[0].1 > 0.49);
    assert_eq!(
        stream.read_max_levels(0, 3_000).unwrap(),
        vec![(0.0, 0.0); 2]
    );
    assert_eq!(
        stream.read_max_levels(20_000, 10).unwrap(),
        vec![(0.0, 0.0); 2]
    );
    // Searches: forwards, backwards, runs, and nothing found.
    assert_eq!(
        stream.search_for_level(0, 10_000, 0.85, 1.0, 10).unwrap(),
        Some(6_000)
    );
    assert_eq!(
        stream
            .search_for_level(0, 10_000, 0.3, 1.0, 1)
            .unwrap()
            .map(|f| f >= 3_000),
        Some(true)
    );
    assert_eq!(
        stream
            .search_for_level(10_000, -10_000, 0.85, 1.0, 5)
            .unwrap(),
        Some(9_999)
    );
    assert_eq!(
        stream
            .search_for_level(6_000, -6_000, 0.85, 1.0, 1)
            .unwrap(),
        None
    );
    assert_eq!(
        stream.search_for_level(0, 5_000, 0.85, 1.0, 1).unwrap(),
        None
    );
    assert_eq!(stream.search_for_level(0, 0, 0.0, 1.0, 1).unwrap(), None);
    assert_eq!(
        stream
            .search_for_level(9_990, 1_000, 0.85, 1.0, 20)
            .unwrap(),
        None
    );
    assert_eq!(
        stream.search_for_level(30, -100, 0.0, 0.0, 1).unwrap(),
        Some(29)
    );
    assert_eq!(
        stream.search_for_level(50_000, 10, 0.0, 1.0, 1).unwrap(),
        None
    );
}

#[test]
fn subsections_read_like_files_of_their_own() {
    let path = scratch("section.wav");
    let file = levels_file();
    write_wav(&path, &file, WavFormat::Float32).unwrap();
    let mut section =
        SubsectionReader::new(AudioStream::open(&path).unwrap(), 5_000, 3_000).unwrap();
    assert_eq!(
        (section.frames(), section.start(), section.channel_count()),
        (3_000, 5_000, 2)
    );
    let mut all = vec![vec![0.0_f32; 4_000]; 2];
    assert_eq!(section.read(&mut all).unwrap(), 3_000);
    assert!(section.is_finished());
    for c in 0..2 {
        assert_eq!(all[c][..3_000], file.channels[c][5_000..8_000]);
        assert!(all[c][3_000..].iter().all(|&x| x == 0.0));
    }
    section.seek(1_500).unwrap();
    let mut part = vec![vec![0.0_f32; 10]; 2];
    section.read(&mut part).unwrap();
    assert_eq!(part[1][..], file.channels[1][6_500..6_510]);
    assert_eq!(section.position(), 1_510);
    // Searches and levels are relative to the section and stay inside it.
    assert_eq!(
        section.search_for_level(0, 3_000, 0.85, 1.0, 1).unwrap(),
        Some(1_000)
    );
    assert_eq!(
        section
            .search_for_level(3_000, -3_000, 0.85, 1.0, 1)
            .unwrap(),
        Some(2_999)
    );
    assert_eq!(
        section.search_for_level(0, 999, 0.85, 1.0, 1).unwrap(),
        None
    );
    assert_eq!(section.read_max_levels(0, 1_000).unwrap()[1], (0.0, 0.0));
    assert_eq!(
        section.read_max_levels(500, 100_000).unwrap()[1],
        (0.0, 0.9)
    );
    // The position survives the searches.
    assert_eq!(section.position(), 1_510);
    section.read(&mut part).unwrap();
    assert_eq!(part[1][..], file.channels[1][6_510..6_520]);
    // A section past the end is cut to the file.
    let tail = SubsectionReader::new(AudioStream::open(&path).unwrap(), 9_000, 5_000).unwrap();
    assert_eq!(tail.frames(), 1_000);
    let beyond = SubsectionReader::new(AudioStream::open(&path).unwrap(), 20_000, 5).unwrap();
    assert_eq!(beyond.frames(), 0);
    let _ = beyond.into_inner();
}
