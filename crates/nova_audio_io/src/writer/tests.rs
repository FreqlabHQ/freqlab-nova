use super::*;
use crate::ErrorKind;
use crate::output::testing::FullDisk;

const BLOCK: [f32; 4096] = [0.5; 4096];

/// The frames of `disk`'s file, which must all be the blocks' sample.
fn frames_on(disk: &FullDisk, extension: &str) -> u64 {
    let file = crate::load_from_memory(disk.bytes(), Some(extension)).unwrap();
    assert!(file.channels[0].iter().all(|&sample| sample == 0.5));
    file.frames() as u64
}

/// One cue, which a WAV writes after the audio.
fn cue(label: &str) -> Metadata {
    Metadata {
        cues: vec![crate::Cue {
            label: Some(label.to_string()),
            ..crate::Cue::default()
        }],
        ..Metadata::default()
    }
}

fn wav_on(disk: &FullDisk, metadata: &Metadata) -> WavWriter {
    WavWriter::start(
        Output::new(Box::new(disk.clone())),
        Path::new("full.wav"),
        1,
        48_000,
        WavFormat::Float32,
        metadata,
        WavContainer::Auto,
    )
    .unwrap()
}

#[test]
fn a_wav_on_a_full_disk_keeps_the_blocks_that_fitted() {
    let disk = FullDisk::with_room_for(300_000);
    let mut writer = wav_on(&disk, &cue("Take"));
    let mut accepted = 0;
    while writer.write(&[BLOCK]).is_ok() {
        accepted += 1;
    }
    // The failed write cut the file back to whole blocks, and the count with it.
    let kept = writer.frames();
    assert!(
        kept > 0 && kept <= accepted * 4096 && kept.is_multiple_of(4096),
        "{kept}"
    );
    assert_eq!(writer.finish().unwrap(), kept);
    assert_eq!(frames_on(&disk, "wav"), kept);
    // The cue follows the audio in the room the cut freed.
    let read = crate::metadata::parse(&disk.bytes());
    assert_eq!(read.cues[0].label.as_deref(), Some("Take"));
}

#[test]
fn a_file_that_cannot_be_cut_back_still_gets_a_header_for_its_whole_blocks() {
    let disk = FullDisk::with_room_for(300_000).that_cannot_truncate();
    let mut wav = wav_on(&disk, &Metadata::default());
    let mut accepted = 0;
    while wav.write(&[BLOCK]).is_ok() {
        accepted += 1;
    }
    let kept = wav.frames();
    assert!(
        kept <= accepted * 4096 && kept.is_multiple_of(4096),
        "{kept}"
    );
    assert_eq!(wav.finish().unwrap(), kept);
    assert_eq!(frames_on(&disk, "wav"), kept);

    let disk = FullDisk::with_room_for(300_000).that_cannot_truncate();
    let mut caf = PcmWriter::start(
        Output::new(Box::new(disk)),
        Path::new("full"),
        1,
        48_000,
        WavFormat::Float32,
        Container::Caf(Box::default()),
    )
    .unwrap();
    let mut accepted = 0;
    while caf.write(&[&BLOCK]).is_ok() {
        accepted += 1;
    }
    let kept = caf.pcm.frames;
    assert!(kept <= accepted * 4096, "{kept}");
    assert_eq!(caf.finish().unwrap(), kept);
}

#[test]
fn a_wav_whose_trailing_chunks_do_not_fit_ends_with_its_audio() {
    // Room for the header and four blocks; the long label after them doesn't fit.
    let disk = FullDisk::with_room_for(4 * 4096 * 4 + 1_000);
    let mut writer = wav_on(&disk, &cue(&"c".repeat(60_000)));
    for _ in 0..4 {
        writer.write(&[BLOCK]).unwrap();
    }
    let error = writer.finish().expect_err("the label didn't fit");
    let ErrorKind::Io(io) = error.kind() else {
        panic!("{error}");
    };
    assert_eq!(io.kind(), std::io::ErrorKind::StorageFull);
    assert_eq!(error.file(), Some("full.wav"));
    assert_eq!(frames_on(&disk, "wav"), 4 * 4096);
    assert_eq!(crate::metadata::parse(&disk.bytes()).cues, []);
}

#[test]
fn aiff_and_caf_on_a_full_disk_keep_the_blocks_that_fitted() {
    for (extension, container) in [
        ("aiff", Container::Aiff(Vec::new())),
        ("caf", Container::Caf(Box::default())),
    ] {
        let disk = FullDisk::with_room_for(300_000);
        let mut writer = PcmWriter::start(
            Output::new(Box::new(disk.clone())),
            Path::new("full"),
            1,
            48_000,
            WavFormat::Float32,
            container,
        )
        .unwrap();
        let mut accepted = 0;
        while writer.write(&[&BLOCK]).is_ok() {
            accepted += 1;
        }
        let kept = writer.pcm.frames;
        assert!(kept > 0 && kept <= accepted * 4096, "{extension}: {kept}");
        assert_eq!(writer.finish().unwrap(), kept, "{extension}");
        assert_eq!(frames_on(&disk, extension), kept, "{extension}");
    }
}

#[test]
fn a_threaded_writer_reports_what_a_failed_recording_kept() {
    let disk = FullDisk::with_room_for(300_000);
    let writer = wav_on(&disk, &Metadata::default());
    let mut threaded = ThreadedWriter::start(Box::new(writer), 1 << 20).unwrap();
    for _ in 0..40 {
        assert_eq!(threaded.push(&[BLOCK]), 4096);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !threaded.failed() && std::time::Instant::now() < deadline {
        std::thread::sleep(IDLE);
    }
    assert!(threaded.failed());
    let error = threaded.finish().expect_err("the write failed");
    let kept = frames_on(&disk, "wav");
    assert!(kept > 0);
    let ErrorKind::Incomplete { source, completed } = error.kind() else {
        panic!("{error}");
    };
    assert!(matches!(source.kind(), ErrorKind::Io(_)), "{source}");
    assert_eq!(completed.as_ref().ok(), Some(&kept));
    assert!(
        error
            .to_string()
            .ends_with(&format!("(the file keeps the first {kept} frames)")),
        "{error}"
    );
}

/// A recording that passes 4 GiB is finished as RF64 and reads back. The gap in the
/// middle is skipped with a seek, so the file is sparse (a few kilobytes on disk).
#[cfg(unix)]
#[test]
fn a_recording_past_4_gib_becomes_rf64() {
    let path = std::env::temp_dir().join(format!("nova-rf64-auto-{}.wav", std::process::id()));
    let mut writer = WavWriter::create(&path, 1, 48_000, WavFormat::Float32).unwrap();
    let header = writer.header(0).len() as u64;
    writer.write(&[[0.5_f32; 16]]).unwrap();
    let skipped = (1u64 << 30) + 1_000; // 4 GiB of float frames, and some
    writer.pcm.out.skip(skipped * 4).unwrap();
    writer.pcm.frames += skipped;
    let tail: Vec<f32> = (0..16).map(|n| n as f32 / 16.0).collect();
    writer.write(&[&tail]).unwrap();
    let frames = writer.finish().unwrap();
    assert_eq!(frames, skipped + 32);
    let bytes = {
        use std::io::Read;
        let mut start = vec![0u8; header as usize];
        std::fs::File::open(&path)
            .unwrap()
            .read_exact(&mut start)
            .unwrap();
        start
    };
    assert_eq!(&bytes[..4], b"RF64");
    assert_eq!(&bytes[12..16], b"ds64");
    let mut stream = crate::AudioStream::open(&path).unwrap();
    assert_eq!(stream.frames(), Some(frames));
    let mut start = [0.0_f32; 16];
    stream.read(&mut [&mut start[..]]).unwrap();
    assert_eq!(start, [0.5; 16]);
    stream.seek(frames - 16).unwrap();
    let mut end = [0.0_f32; 16];
    assert_eq!(stream.read(&mut [&mut end[..]]).unwrap(), 16);
    assert_eq!(end.to_vec(), tail);
    assert!(crate::read_metadata(&path).is_ok());
    let _ = std::fs::remove_file(&path);
}
