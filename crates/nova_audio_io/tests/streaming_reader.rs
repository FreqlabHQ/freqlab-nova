//! `StreamingReader` delivers a file in order without allocating, seeks, counts
//! underruns, ends cleanly, and loops a range or the whole file.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use nova_audio_io::{AudioFile, StreamingReader, WavFormat, write_wav};

mod common;

use common::scratch;

#[global_allocator]
static ALLOC: nova_alloc_check::CheckingAllocator = nova_alloc_check::CheckingAllocator;

/// Two channels counting frames (left) and their negation (right), exact in float WAV.
fn ramp_file(name: &str, frames: usize) -> PathBuf {
    let path = scratch(name);
    let left: Vec<f32> = (0..frames).map(|n| n as f32 / 65_536.0).collect();
    let right = left.iter().map(|x| -x).collect();
    let file = AudioFile {
        channels: vec![left, right],
        sample_rate: 48_000,
    };
    write_wav(&path, &file, WavFormat::Float32).unwrap();
    path
}

/// Waits (in the test, not the audio thread) until `frames` are buffered or the file ends.
fn wait_for(reader: &StreamingReader, frames: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    // Everything to the end buffered counts too.
    let rest = |reader: &StreamingReader| {
        reader.frames().unwrap().saturating_sub(reader.position()) as usize
    };
    while reader.buffered() < frames.min(rest(reader)) {
        assert!(
            Instant::now() < deadline,
            "the worker never filled the ring"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Waits until `frames` are buffered (a looping reader has no end to wait for instead).
fn wait_for_frames(reader: &StreamingReader, frames: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while reader.buffered() < frames {
        assert!(
            Instant::now() < deadline,
            "the worker never filled the ring"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn streams_in_order_without_allocating_and_ends() {
    let frames = 20_000;
    let path = ramp_file("ramp.wav", frames);
    let mut reader = StreamingReader::open(&path, 4096).unwrap();
    assert_eq!(
        (reader.channel_count(), reader.frames()),
        (2, Some(frames as u64))
    );
    let mut block = vec![vec![0.0_f32; 256]; 3];
    let mut next = 0_usize;
    while !reader.is_finished() {
        wait_for(&reader, 256);
        let read = nova_alloc_check::assert_no_alloc(|| reader.read(&mut block));
        for (n, (left, right)) in block[0][..read].iter().zip(&block[1]).enumerate() {
            let expected = (next + n) as f32 / 65_536.0;
            assert_eq!(*left, expected, "frame {}", next + n);
            assert_eq!(*right, -expected);
        }
        // A third buffer past the file's channels is silent; so is the end.
        assert!(block[2].iter().all(|x| *x == 0.0));
        assert!(block[0][read..].iter().all(|x| *x == 0.0));
        next += read;
    }
    assert_eq!(next, frames);
    assert_eq!(reader.position(), frames as u64);
    assert_eq!(reader.underruns(), 0, "the test waited for every block");
    assert!(reader.error().is_none());
}

#[test]
fn seeks_are_silent_until_refilled_then_exact() {
    let path = ramp_file("seek.wav", 50_000);
    let mut reader = StreamingReader::open(&path, 4096).unwrap();
    let mut block = vec![vec![0.0_f32; 64]; 2];
    wait_for(&reader, 64);
    reader.read(&mut block);

    // Two seeks in a row: only the last counts.
    reader.seek(10_000);
    reader.seek(31_234);
    assert_eq!(reader.position(), 31_234);
    // Until the worker has refilled, reads are silence (and not underruns).
    let early = nova_alloc_check::assert_no_alloc(|| reader.read(&mut block));
    if early == 0 {
        assert!(block[0].iter().all(|x| *x == 0.0));
    }
    wait_for(&reader, 64);
    let start = reader.position();
    let read = reader.read(&mut block);
    assert_eq!(read, 64);
    assert_eq!(start, 31_234 + early as u64);
    assert_eq!(block[0][0], start as f32 / 65_536.0);

    // Past the end: finished, no error.
    reader.seek(60_000);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !reader.is_finished() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(reader.read(&mut block), 0);
    assert!(reader.error().is_none());
    assert_eq!(reader.underruns(), 0);
}

#[test]
fn a_reader_that_is_not_waited_for_counts_underruns() {
    let path = ramp_file("underrun.wav", 400_000);
    let mut reader = StreamingReader::open(&path, 2048).unwrap();
    wait_for(&reader, 2048);
    // Far more than the ring holds, at once: the worker can't keep up.
    let mut big = vec![vec![0.0_f32; 8192]; 2];
    let read = reader.read(&mut big);
    assert!(read <= 2048, "only what was buffered: {read}");
    assert!(reader.underruns() >= 1);
    // What came is still the right audio.
    assert_eq!(big[0][read - 1], (read - 1) as f32 / 65_536.0);
}

#[test]
fn streaming_loops_a_range_or_the_whole_file() {
    let path = scratch("loop.wav");
    let ramp: Vec<f32> = (0..1_000).map(|n| n as f32 / 1_024.0).collect();
    write_wav(
        &path,
        &AudioFile {
            channels: vec![ramp.clone()],
            sample_rate: 48_000,
        },
        WavFormat::Float32,
    )
    .unwrap();
    // A range: 0..300, then 200..300 over and over. The worker starts decoding at
    // `open`, and the whole file is one chunk: the seek makes the loop apply from the
    // first frame.
    let mut reader = StreamingReader::open(&path, 4_096).unwrap();
    reader.set_loop_range(200, Some(300));
    reader.set_looping(true);
    reader.seek(0);
    assert!(reader.is_looping());
    let mut got = Vec::new();
    let mut block = [vec![0.0_f32; 50]];
    while got.len() < 1_000 {
        wait_for_frames(&reader, 50);
        assert_eq!(reader.read(&mut block), 50);
        got.extend_from_slice(&block[0]);
        assert!(!reader.is_finished());
    }
    for (n, &x) in got.iter().enumerate() {
        let expected = if n < 300 { n } else { 200 + (n - 300) % 100 };
        assert_eq!(x, ramp[expected], "frame {n}");
    }
    // The position wraps with it.
    assert!(
        (200..300).contains(&reader.position()),
        "{}",
        reader.position()
    );
    // The whole file, then looping off: it ends at the file's end.
    let mut reader = StreamingReader::open(&path, 4_096).unwrap();
    reader.set_looping(true);
    reader.seek(0);
    let mut got = Vec::new();
    let mut block = [vec![0.0_f32; 100]];
    while got.len() < 2_500 {
        wait_for_frames(&reader, 100);
        reader.read(&mut block);
        got.extend_from_slice(&block[0]);
    }
    for (n, &x) in got.iter().enumerate() {
        assert_eq!(x, ramp[n % 1_000], "frame {n}");
    }
    reader.set_looping(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !reader.is_finished() {
        assert!(Instant::now() < deadline, "never ended");
        reader.read(&mut block);
        std::thread::sleep(Duration::from_millis(1));
    }
    // A loop that can't play (end before start) is no loop.
    let mut reader = StreamingReader::open(&path, 4_096).unwrap();
    reader.set_loop_range(500, Some(100));
    reader.set_looping(true);
    reader.seek(0);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut total = 0;
    while !reader.is_finished() {
        assert!(Instant::now() < deadline, "never ended");
        total += reader.read(&mut block);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(total, 1_000);
}

#[test]
fn a_reader_is_a_source_that_renders_in_blocks_without_allocating() {
    use nova_dsp::AudioBlockMut;
    use nova_dsp::source::{Positionable, Source};

    let path = ramp_file("source.wav", 10_000);
    let mut reader = StreamingReader::open(&path, 4096).unwrap();
    let mut out = vec![vec![1.0_f32; 300]; 3];
    // Before `prepare` there is nothing to render into: silence.
    reader.render(&mut AudioBlockMut::new(&mut out));
    assert!(out.iter().flatten().all(|x| *x == 0.0));

    // Blocks larger than `prepare` asked for are rendered in parts.
    reader.prepare(48_000.0, 128);
    wait_for(&reader, 300);
    nova_alloc_check::assert_no_alloc(|| reader.render(&mut AudioBlockMut::new(&mut out)));
    for n in 0..300 {
        let expected = n as f32 / 65_536.0;
        assert_eq!(out[0][n], expected, "frame {n}");
        assert_eq!(out[1][n], -expected);
        // A third output channel takes the file's first again.
        assert_eq!(out[2][n], expected);
    }
    assert_eq!(Positionable::position(&reader), 300);
    assert_eq!(Positionable::len(&reader), Some(10_000));

    reader.set_position(5_000);
    wait_for(&reader, 300);
    reader.render(&mut AudioBlockMut::new(&mut out));
    assert_eq!(out[0][0], 5_000.0 / 65_536.0);
}
