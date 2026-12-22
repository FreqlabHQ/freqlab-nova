//! Damaged and arbitrary bytes through every reader that takes a file from outside: the
//! decoders behind `load_from_memory` (WAV, RF64, AIFF, CAF, M4A, Ogg, FLAC and the other
//! formats symphonia probes), `metadata::parse` (WAV, AIFF and CAF metadata chunks), and
//! `MappedReader`.
//! Each must return an error or a value, never panic, and never ask for more memory than
//! [`MAX_SAMPLES`] of audio (the global allocator here records the largest request).
//! Seeded, so a failure reproduces; `fuzz/` has the cargo-fuzz targets that search the
//! same inputs for longer.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::{Path, PathBuf};

use nova_audio_io::{
    AudioFile, AudioIoError, BroadcastWav, Cue, ErrorKind, Instrument, LoopInfo, LoopKind,
    MAX_SAMPLES, MappedReader, Metadata, SampleLoop, WavContainer, WavFormat, load_from_memory,
    metadata, unguarded, write_aiff, write_caf, write_wav_as,
};

/// The system allocator, recording the largest request made on each thread.
struct Measuring;

thread_local! {
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

fn record(size: usize) {
    // During thread teardown the slot may be gone; nothing to record then.
    let _ = LARGEST.try_with(|largest| largest.set(largest.get().max(size)));
}

// SAFETY: forwards every call to `System` unchanged; recording touches only a const
// thread-local `Cell`, which neither allocates nor unwinds.
unsafe impl GlobalAlloc for Measuring {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        // SAFETY: the caller's contract, passed on unchanged.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record(layout.size());
        // SAFETY: the caller's contract, passed on unchanged.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on unchanged.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record(new_size);
        // SAFETY: the caller's contract, passed on unchanged.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Measuring = Measuring;

/// The most one allocation may take while a damaged file is read: the decoded-audio
/// limit. The aborts `fuzz/` found asked for terabytes.
const MAX_ALLOCATION: usize = MAX_SAMPLES * std::mem::size_of::<f32>();

/// [`load_from_memory`] on `bytes`, checking that no allocation passed
/// [`MAX_ALLOCATION`].
fn load_bounded(bytes: Vec<u8>, extension: Option<&str>) -> Result<AudioFile, AudioIoError> {
    LARGEST.with(|largest| largest.set(0));
    let result = load_from_memory(bytes, extension);
    let largest = LARGEST.with(Cell::get);
    assert!(
        largest <= MAX_ALLOCATION,
        "{extension:?}: allocated {largest} bytes at once"
    );
    result
}

/// Nova's MP4 walk and RF64 reader on `bytes` with no panic guard. `load_from_memory`
/// reports a panic under the probe as a damaged file, which would hide a bug in them.
fn read_own_containers(bytes: &[u8]) {
    unguarded::read_mp4(bytes.to_vec());
    unguarded::read_rf64(bytes.to_vec());
}

/// xorshift64*: small, seeded and good enough to pick bytes and offsets.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound.max(1) as u64) as usize
    }
}

/// One damaged copy of `seed`: flipped bytes, a length field set to an extreme, a cut, a
/// repeated stretch, or random bytes behind the seed's magic.
fn mutate(seed: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut bytes = seed.to_vec();
    match rng.below(5) {
        0 => {
            for _ in 0..1 + rng.below(8) {
                let at = rng.below(bytes.len());
                bytes[at] = rng.next() as u8;
            }
        }
        1 => {
            // Chunk sizes, counts and offsets are 4- and 8-byte fields.
            let extremes = [0u32, 1, 0x7fff_ffff, 0x8000_0000, u32::MAX, 0xffff_fff0];
            let value = extremes[rng.below(extremes.len())];
            let at = rng.below(bytes.len().saturating_sub(4));
            let order = if rng.below(2) == 0 {
                value.to_le_bytes()
            } else {
                value.to_be_bytes()
            };
            for (offset, byte) in order.into_iter().enumerate() {
                if let Some(slot) = bytes.get_mut(at + offset) {
                    *slot = byte;
                }
            }
        }
        2 => bytes.truncate(rng.below(bytes.len())),
        3 => {
            let start = rng.below(bytes.len());
            let end = (start + rng.below(64)).min(bytes.len());
            let at = rng.below(bytes.len());
            let stretch = bytes[start..end].to_vec();
            bytes.splice(at..at, stretch);
        }
        _ => {
            let keep = 12.min(bytes.len());
            bytes.truncate(keep);
            bytes.extend((0..rng.below(512)).map(|_| rng.next() as u8));
        }
    }
    bytes
}

fn scratch(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nova-audio-io-malformed-{test}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn short_tone(channels: usize) -> AudioFile {
    AudioFile {
        channels: (0..channels)
            .map(|channel| {
                (0..64)
                    .map(|frame| ((frame + channel * 7) as f32 * 0.1).sin() * 0.5)
                    .collect()
            })
            .collect(),
        sample_rate: 48_000,
    }
}

/// Every metadata chunk the writers know, so the seeds carry each one for the mutator.
fn every_chunk() -> Metadata {
    Metadata {
        root_key: Some(60),
        fine_tune_cents: 12.0,
        loops: vec![SampleLoop {
            start: 4,
            end: 40,
            kind: LoopKind::Forward,
            play_count: 0,
        }],
        cues: vec![Cue {
            position: 8,
            label: Some("Hit".into()),
            note: Some("Note".into()),
            length: 16,
        }],
        instrument: Some(Instrument {
            gain_db: -3,
            low_note: 40,
            high_note: 80,
            low_velocity: 1,
            high_velocity: 127,
        }),
        loop_info: Some(LoopInfo {
            one_shot: false,
            root_note: Some(60),
            beats: 4,
            numerator: 4,
            denominator: 4,
            tempo: 120.0,
            stretch: false,
            disk_based: false,
        }),
        info: vec![("INAM".into(), "Seed".into())],
        broadcast: Some(BroadcastWav {
            description: "Seed".into(),
            originator: "Nova".into(),
            version: 2,
            coding_history: "A=PCM".into(),
            ..BroadcastWav::default()
        }),
        ixml: Some("<BWFXML/>".into()),
        axml: Some("<ebuCoreMain/>".into()),
        channel_mask: Some(0b11),
    }
}

/// Small valid files of each container and sample format, with every metadata chunk.
fn seeds(dir: &Path) -> Vec<(Vec<u8>, &'static str)> {
    let metadata = every_chunk();
    let mut seeds = Vec::new();
    let formats = [
        WavFormat::Pcm8,
        WavFormat::Pcm16 { dither: false },
        WavFormat::Pcm24,
        WavFormat::Pcm32,
        WavFormat::Float32,
        WavFormat::Float64,
    ];
    for (index, format) in formats.into_iter().enumerate() {
        let file = short_tone(1 + index % 3);
        for container in [WavContainer::Auto, WavContainer::Rf64] {
            let path = dir.join(format!("seed-{index}-{container:?}.wav"));
            write_wav_as(&path, &file, format, &metadata, container).unwrap();
            seeds.push((std::fs::read(&path).unwrap(), "wav"));
        }
        let path = dir.join(format!("seed-{index}.aiff"));
        write_aiff(&path, &file, format, &metadata).unwrap();
        seeds.push((std::fs::read(&path).unwrap(), "aiff"));
        // CAF has no 8-bit writer.
        let path = dir.join(format!("seed-{index}.caf"));
        if write_caf(&path, &file, format, &metadata).is_ok() {
            seeds.push((std::fs::read(&path).unwrap(), "caf"));
        }
    }
    // Files from other writers (ffmpeg, Core Audio), cut short to keep the decodes quick.
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    for (name, extension) in [
        ("markers-core-audio.caf", "caf"),
        ("tone-rf64.wav", "wav"),
        ("tone.aiff", "aiff"),
        ("tone-alac.caf", "caf"),
        ("tone-alac.m4a", "m4a"),
        ("tone.m4a", "m4a"),
        ("tone-ffmpeg.m4a", "m4a"),
        ("tone.ogg", "ogg"),
        ("tone.flac", "flac"),
    ] {
        let mut bytes = std::fs::read(fixtures.join(name)).unwrap();
        bytes.truncate(8 << 10);
        seeds.push((bytes, extension));
    }
    seeds
}

#[test]
fn damaged_audio_files_never_panic_the_readers() {
    let dir = scratch("damaged");
    let seeds = seeds(&dir);
    let mut rng = Rng(0x6e6f_7661_2d61_7564);
    let mapped_path = dir.join("mapped.bin");
    for round in 0..20_000 {
        let (seed, extension) = &seeds[round % seeds.len()];
        let bytes = mutate(seed, &mut rng);
        let _ = metadata::parse(&bytes);
        let _ = load_bounded(bytes.clone(), Some(extension));
        read_own_containers(&bytes);
        // MappedReader reads files only, so one in four goes to disk.
        if round % 4 == 0 {
            std::fs::write(&mapped_path, &bytes).unwrap();
            if let Ok(reader) = MappedReader::open(&mapped_path) {
                let mut out = vec![vec![0.0f32; 32]; reader.channel_count()];
                reader.read(reader.frames().saturating_sub(16), &mut out);
                reader.read_max_levels(0, reader.frames().saturating_add(8));
                let _ = reader.sample(0, reader.frames());
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn arbitrary_bytes_never_panic_the_readers() {
    let mut rng = Rng(0x0062_7974_6573);
    let magics: [&[u8]; 9] = [
        b"RIFF\0\0\0\0WAVE",
        b"RF64\xff\xff\xff\xffWAVE",
        b"FORM\0\0\0\0AIFF",
        b"FORM\0\0\0\0AIFC",
        b"caff\0\x01\0\0",
        b"\0\0\0\x1cftypM4A ",
        b"OggS\0\x02",
        b"fLaC",
        b"",
    ];
    for round in 0..20_000 {
        let mut bytes = magics[round % magics.len()].to_vec();
        bytes.extend((0..rng.below(256)).map(|_| rng.next() as u8));
        let _ = metadata::parse(&bytes);
        read_own_containers(&bytes);
        let _ = load_bounded(bytes, None);
    }
}

#[test]
fn a_caf_rate_below_one_hertz_is_an_error_not_a_panic() {
    // A CAF whose description chunk gives a sample rate below 1 Hz: symphonia 0.5 built a
    // `TimeBase` with a zero denominator from it and panicked (in release builds too);
    // 0.6 reads the rate as 0, which `load` refuses.
    let dir = scratch("zero-rate");
    let path = dir.join("zero-rate.caf");
    write_caf(
        &path,
        &short_tone(1),
        WavFormat::Pcm16 { dither: false },
        &Metadata::default(),
    )
    .unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    // The file header (8 bytes), then the `desc` chunk's type and size (12): its first
    // field is the sample rate, a big-endian f64.
    assert_eq!(&bytes[8..12], b"desc");
    bytes[20..28].copy_from_slice(&0.25f64.to_be_bytes());
    let error = load_from_memory(bytes.clone(), Some("caf")).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::Unsupported(_)), "{error}");
    assert_eq!(
        error.to_string(),
        "memory: missing or unsupported sample rate"
    );
    std::fs::write(&path, &bytes).unwrap();
    assert!(nova_audio_io::load(&path).is_err());
    assert!(nova_audio_io::AudioStream::open(&path).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_acid_tempo_that_is_not_a_number_reads_as_unknown() {
    let dir = scratch("tempo");
    let path = dir.join("tempo.wav");
    for tempo in [f32::NAN, f32::INFINITY, -120.0] {
        let written = Metadata {
            loop_info: Some(LoopInfo {
                tempo,
                beats: 4,
                ..LoopInfo::default()
            }),
            ..Metadata::default()
        };
        write_wav_as(
            &path,
            &short_tone(1),
            WavFormat::Pcm16 { dither: false },
            &written,
            WavContainer::Auto,
        )
        .unwrap();
        let read = nova_audio_io::read_metadata(&path).unwrap();
        let info = read.loop_info.expect("the acid chunk is read");
        assert_eq!((info.tempo, info.beats), (0.0, 4), "tempo {tempo}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_header_asking_for_an_enormous_decode_buffer_is_refused() {
    // symphonia 0.6's decoders size their output buffer from the header before decoding:
    // frames per packet × channels. An AIFF claiming 30,000 channels asked its PCM decoder
    // for 69 MB (found by `damaged_audio_files_never_panic_the_readers` slowing down).
    let dir = scratch("huge-buffer");
    let path = dir.join("tone.aiff");
    write_aiff(
        &path,
        &short_tone(1),
        WavFormat::Pcm16 { dither: false },
        &Metadata::default(),
    )
    .unwrap();
    let mut aiff = std::fs::read(&path).unwrap();
    let comm = find(&aiff, b"COMM") + 8;
    aiff[comm..comm + 2].copy_from_slice(&30_000u16.to_be_bytes());
    let error = load_from_memory(aiff, Some("aiff")).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::Unsupported(_)), "{error}");
    assert_eq!(error.to_string(), "memory: 30000 channels");

    // A WAV claiming 60,000 16-bit channels, with the block align its 16-bit field wraps
    // to: symphonia 0.6.1's WAV reader overflows multiplying them (a panic in debug builds;
    // found again by `fuzz/` audio_load), which comes back as an error.
    let path = dir.join("tone.wav");
    write_wav_as(
        &path,
        &short_tone(1),
        WavFormat::Pcm16 { dither: false },
        &Metadata::default(),
        WavContainer::Auto,
    )
    .unwrap();
    let mut wav = std::fs::read(&path).unwrap();
    let fmt = find(&wav, b"fmt ") + 8;
    wav[fmt + 2..fmt + 4].copy_from_slice(&60_000u16.to_le_bytes());
    wav[fmt + 12..fmt + 14].copy_from_slice(&(60_000u32 * 2).to_le_bytes()[..2]);
    assert!(load_bounded(wav, Some("wav")).is_err());

    // An ALAC CAF whose description says each packet holds 2^30 frames.
    let mut caf = fixture("tone-alac.caf");
    let desc = find(&caf, b"desc") + 12;
    set_be_u32(&mut caf, desc + 20, 1 << 30);
    let error = load_from_memory(caf, Some("caf")).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::Malformed(_)), "{error}");
    assert!(
        error.to_string().starts_with("memory: packets of"),
        "{error}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_declared_length_reserves_no_more_than_the_file_could_hold() {
    // A WAV of 64 frames whose `data` chunk says it holds a gigabyte of 8-bit mono.
    let dir = scratch("declared-length");
    let path = dir.join("tone.wav");
    write_wav_as(
        &path,
        &short_tone(1),
        WavFormat::Pcm8,
        &Metadata::default(),
        WavContainer::Auto,
    )
    .unwrap();
    let mut wav = std::fs::read(&path).unwrap();
    let data = find(&wav, b"data");
    wav.truncate(data + 8 + 64);
    wav[data + 4..data + 8].copy_from_slice(&(1u32 << 30).to_le_bytes());
    wav[4..8].copy_from_slice(&((1u32 << 30) + data as u32).to_le_bytes());
    LARGEST.with(|largest| largest.set(0));
    let loaded = load_from_memory(wav, Some("wav")).unwrap();
    assert_eq!(loaded.frames(), 64);
    let largest = LARGEST.with(Cell::get);
    assert!(largest < 1 << 20, "allocated {largest} bytes at once");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_chunk_claiming_nearly_every_byte_ends_the_metadata_scan() {
    // Found by `fuzz/` (audio_metadata): a CAF chunk whose 64-bit size puts the next chunk
    // near `usize::MAX`, where the scan's bounds check overflowed.
    let caf = b"caff&fFf\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xe2\xff\xff\xff\x01\0\0";
    assert_eq!(metadata::parse(caf), Metadata::default());
    // The same through an RF64 `ds64` data size, in the WAV chunk scan.
    let mut rf64 = b"RF64\xff\xff\xff\xffWAVEds64".to_vec();
    rf64.extend(28u32.to_le_bytes());
    rf64.extend(u64::MAX.to_le_bytes()); // RIFF size
    rf64.extend((u64::MAX - 58).to_le_bytes()); // data size: the next chunk lands at usize::MAX - 1
    rf64.extend(0u64.to_le_bytes()); // sample count
    rf64.extend(0u32.to_le_bytes()); // table length
    rf64.extend(b"data\xff\xff\xff\xff\0\0\0\0");
    let _ = metadata::parse(&rf64);
}

#[test]
fn a_caf_packet_table_claiming_more_than_the_file_holds_stays_bounded() {
    // symphonia 0.5 reserved room for every claimed packet up front; 2^40 of them aborted
    // the process on the failed allocation. Found by `fuzz/` (audio_load).
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tone-alac.caf");
    let good = std::fs::read(&fixture).unwrap();
    assert!(load_bounded(good.clone(), Some("caf")).is_ok());
    let at = good.windows(4).position(|id| id == b"pakt").unwrap();
    let mut bytes = good;
    // The chunk header's 64-bit size, then the packet count.
    bytes[at + 12..at + 20].copy_from_slice(&(1u64 << 40).to_be_bytes());
    assert!(load_bounded(bytes.clone(), Some("caf")).is_err());
    // Behind an ID3 tag (the probe skips it), and from a file.
    let mut tagged = b"ID3\x04\0\0\0\0\0\0".to_vec();
    tagged.extend(&bytes);
    assert!(load_bounded(tagged, Some("caf")).is_err());
    let dir = scratch("packet-table");
    let path = dir.join("claims.caf");
    std::fs::write(&path, &bytes).unwrap();
    assert!(nova_audio_io::load(&path).is_err());
    assert!(nova_audio_io::AudioStream::open(&path).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_flac_picture_claiming_more_than_its_block_stays_bounded() {
    // symphonia 0.5 allocated a picture's claimed length before reading it (found by
    // `fuzz/`); 0.6 reads it within the block. The picture is dropped, the audio kept.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tone.flac");
    let good = std::fs::read(&fixture).unwrap();
    assert!(load_bounded(good.clone(), Some("flac")).is_ok());
    let picture = |data_length: u32| {
        let mut body = vec![0, 0, 0, 3];
        body.extend(9u32.to_be_bytes());
        body.extend(b"image/png");
        body.extend(0u32.to_be_bytes());
        body.extend([0; 16]);
        body.extend(data_length.to_be_bytes());
        body.extend([0x89, b'P']);
        // After STREAMINFO (4 + 34 bytes), which then is no longer the last block.
        let mut bytes = good.clone();
        let last = bytes[4] & 0x80;
        bytes[4] &= 0x7f;
        let mut block = vec![last | 6];
        block.extend(&(body.len() as u32).to_be_bytes()[1..]);
        block.extend(body);
        bytes.splice(42..42, block);
        bytes
    };
    assert!(load_bounded(picture(2), Some("flac")).is_ok());
    let _ = load_bounded(picture(0xfff0_0000), Some("flac"));
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}

/// A CAF chunk header: type and 64-bit size.
fn caf_chunk(id: &[u8; 4], size: u64) -> Vec<u8> {
    let mut chunk = id.to_vec();
    chunk.extend(size.to_be_bytes());
    chunk
}

#[test]
fn caf_chunks_claiming_more_than_the_file_holds_stay_bounded() {
    let good = fixture("tone-alac.caf");
    assert!(load_bounded(good.clone(), Some("caf")).is_ok());

    // After the valid packet table and the audio: a magic cookie claiming a terabyte.
    let mut cookie = good.clone();
    cookie.extend(caf_chunk(b"kuki", 1 << 40));
    let _ = load_bounded(cookie, Some("caf"));

    // A second packet table whose size fits but whose packet count doesn't.
    let mut second = good.clone();
    second.extend(caf_chunk(b"pakt", 24));
    second.extend((1u64 << 40).to_be_bytes());
    second.extend([0; 16]);
    let _ = load_bounded(second, Some("caf"));

    // A size past i64.
    let mut negative = good;
    negative.extend(caf_chunk(b"free", u64::MAX - 1));
    let _ = load_bounded(negative, Some("caf"));
}

#[test]
fn files_with_thousands_of_empty_chunks_still_decode() {
    // Legal, if odd: 1100 empty `free` chunks after a CAF's audio, and 1100 empty PADDING
    // blocks after a FLAC's STREAMINFO.
    let good = fixture("tone-alac.caf");
    let mut bytes = good.clone();
    for _ in 0..1100 {
        bytes.extend(caf_chunk(b"free", 0));
    }
    assert_eq!(
        load_bounded(bytes, Some("caf")).unwrap(),
        load_bounded(good, Some("caf")).unwrap()
    );

    let good = fixture("tone.flac");
    let mut bytes = good.clone();
    // STREAMINFO (4 + 34 bytes) stops being the last block.
    let last = bytes[4] & 0x80;
    bytes[4] &= 0x7f;
    let mut padding = Vec::new();
    for index in 0..1100 {
        padding.push(if index == 1099 { last | 1 } else { 1 });
        padding.extend([0, 0, 0]);
    }
    bytes.splice(42..42, padding);
    assert_eq!(
        load_bounded(bytes, Some("flac")).unwrap(),
        load_bounded(good, Some("flac")).unwrap()
    );
}

/// Where `id` first appears in `bytes` (an atom type, a chunk id).
fn find(bytes: &[u8], id: &[u8]) -> usize {
    bytes
        .windows(id.len())
        .position(|window| window == id)
        .unwrap()
}

fn set_be_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

#[test]
fn m4a_sample_tables_claiming_more_than_they_hold_are_refused() {
    let good = fixture("tone.m4a");
    assert!(load_bounded(good.clone(), Some("m4a")).is_ok());
    // Each table: size and type (8), version and flags (4), then the count; stsz has its
    // constant sample size before the count.
    for (table, count_at) in [(&b"stts"[..], 8), (b"stsc", 8), (b"stsz", 12), (b"stco", 8)] {
        let mut bytes = good.clone();
        let atom = find(&bytes, table) - 4;
        set_be_u32(&mut bytes, atom + 4 + count_at, 0x4000_0000);
        let error = load_bounded(bytes, Some("m4a")).unwrap_err();
        assert!(error.to_string().contains("claims more entries"), "{error}");
    }
}

#[test]
fn an_m4a_sample_larger_than_the_file_is_refused() {
    // symphonia 0.5 allocated each packet's sample size before reading it.
    let mut bytes = fixture("tone.m4a");
    let stsz = find(&bytes, b"stsz") - 4;
    set_be_u32(&mut bytes, stsz + 20, 0xffff_fff0);
    let error = load_bounded(bytes, Some("m4a")).unwrap_err();
    assert!(
        error.to_string().contains("larger than the file"),
        "{error}"
    );
}

#[test]
fn m4a_atoms_that_wrap_or_overflow_their_parent_are_refused() {
    let good = fixture("tone-alac.m4a");
    assert!(load_bounded(good.clone(), Some("m4a")).is_ok());

    // A child atom longer than the atom holding it.
    let mut bytes = good.clone();
    let mean = find(&bytes, b"mean") - 4;
    set_be_u32(&mut bytes, mean, 0x1000);
    let error = load_bounded(bytes, Some("m4a")).unwrap_err();
    assert!(
        error.to_string().contains("runs past its parent"),
        "{error}"
    );

    // An `hdlr` shorter than its fields, followed by `free` to keep the tree intact:
    // symphonia 0.5 subtracted 24 from its length, which wrapped.
    let mut bytes = good.clone();
    let hdlr = find(&bytes, b"hdlr") - 4;
    let size = u32::from_be_bytes(bytes[hdlr..hdlr + 4].try_into().unwrap());
    set_be_u32(&mut bytes, hdlr, 16);
    set_be_u32(&mut bytes, hdlr + 16, size - 16);
    bytes[hdlr + 20..hdlr + 24].copy_from_slice(b"free");
    let error = load_bounded(bytes, Some("m4a")).unwrap_err();
    assert!(error.to_string().contains("too short"), "{error}");

    // A nested atom with size 0 (symphonia gives it no data).
    let mut bytes = good;
    let stco = find(&bytes, b"stco") - 4;
    set_be_u32(&mut bytes, stco, 0);
    let error = load_bounded(bytes, Some("m4a")).unwrap_err();
    assert!(error.to_string().contains("no size"), "{error}");
}

#[test]
fn an_m4a_edit_starting_past_the_end_of_the_track_plays_nothing() {
    // The edit list's media time is where playback starts; one past the track's length
    // leaves no frames (and once underflowed the padding).
    let mut bytes = fixture("tone-ffmpeg.m4a");
    let elst = find(&bytes, b"elst");
    // Version and flags, the entry count, the edit's duration, then its media time.
    set_be_u32(&mut bytes, elst + 16, 0x7fff_ffff);
    unguarded::read_mp4(bytes.clone());
    let loaded = load_bounded(bytes, Some("m4a")).unwrap();
    assert_eq!(loaded.frames(), 0);
}

#[test]
fn an_m4a_decoder_descriptor_longer_than_its_atom_is_refused() {
    // symphonia 0.5 allocated the AAC decoder-specific info (descriptor tag 5) at its
    // claimed length.
    let mut bytes = fixture("tone.m4a");
    let esds = find(&bytes, b"esds") - 4;
    let size = u32::from_be_bytes(bytes[esds..esds + 4].try_into().unwrap()) as usize;
    let tag = esds
        + 12
        + bytes[esds + 12..esds + size]
            .iter()
            .position(|&b| b == 5)
            .unwrap();
    // One length byte (ffmpeg and afconvert may pad it to four with 0x80 continuations).
    let mut at = tag + 1;
    while bytes[at] & 0x80 != 0 {
        bytes[at] = 0x80;
        at += 1;
    }
    bytes[at] = 0x7f;
    let error = load_bounded(bytes, Some("m4a")).unwrap_err();
    assert!(
        error.to_string().contains("descriptor runs past"),
        "{error}"
    );
}

/// Ogg's CRC-32 (polynomial 0x04c11db7, not reflected), over a page with its CRC zeroed.
fn ogg_crc(page: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &byte in page {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Rewrites the CRC of the page at `at`.
fn fix_ogg_crc(bytes: &mut [u8], at: usize) {
    let segments = usize::from(bytes[at + 26]);
    let body: usize = bytes[at + 27..at + 27 + segments]
        .iter()
        .map(|&len| usize::from(len))
        .sum();
    let end = at + 27 + segments + body;
    bytes[at + 22..at + 26].fill(0);
    let crc = ogg_crc(&bytes[at..end]);
    bytes[at + 22..at + 26].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn an_ogg_comment_longer_than_its_packet_stays_bounded() {
    // symphonia 0.5 allocated a Vorbis comment's 32-bit length before reading it (found by
    // `fuzz/`); 0.6 reads comments within their packet.
    let good = fixture("tone.ogg");
    assert!(load_bounded(good.clone(), Some("ogg")).is_ok());
    let mut bytes = good;
    let comment = find(&bytes, b"\x03vorbis");
    let vendor = u32::from_le_bytes(bytes[comment + 7..comment + 11].try_into().unwrap());
    // Vendor length and string, the comment count, then the first comment's length.
    let first = comment + 11 + vendor as usize + 4;
    bytes[first..first + 4].copy_from_slice(&0xffff_fff0u32.to_le_bytes());
    let page = bytes[..comment]
        .windows(4)
        .rposition(|w| w == b"OggS")
        .unwrap();
    fix_ogg_crc(&mut bytes, page);
    let _ = load_bounded(bytes, Some("ogg"));
}

#[test]
fn a_comment_packet_in_the_middle_of_an_ogg_stream_stays_bounded() {
    // symphonia's Vorbis mapping parses any packet that starts with `\x03vorbis`.
    let good = fixture("tone.ogg");
    let last = good.windows(4).rposition(|w| w == b"OggS").unwrap();
    let mut packet = b"\x03vorbis".to_vec();
    packet.extend(0u32.to_le_bytes()); // vendor
    packet.extend(1u32.to_le_bytes()); // one comment...
    packet.extend(0x4000_0000u32.to_le_bytes()); // ...of a gigabyte
    let mut page = good[last..last + 27].to_vec();
    page[5] = 0; // not continued, not the last page
    page[26] = 1;
    page.push(packet.len() as u8);
    page.extend(&packet);
    fix_ogg_crc(&mut page, 0);
    let mut bytes = good[..last].to_vec();
    bytes.extend(page);
    bytes.extend(&good[last..]);
    let _ = load_bounded(bytes, Some("ogg"));
}

#[test]
fn fuzz_regression_seeds_stay_bounded() {
    // fuzz/seeds/audio_load: each file claims a size its container can't hold, or spreads
    // a metadata list past its limit over several chunks. symphonia 0.6 reads most of them
    // within their container (dropping a tag, or the audio past the damage); the MP4 walk
    // refuses the M4A ones.
    let seeds = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/seeds/audio_load");
    let mut count = 0;
    for entry in std::fs::read_dir(&seeds).unwrap() {
        let path = entry.unwrap().path();
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap()
            .to_owned();
        let bytes = std::fs::read(&path).unwrap();
        let loaded = load_bounded(bytes, Some(&extension));
        if extension == "m4a" {
            assert!(loaded.is_err(), "{}", path.display());
        }
        count += 1;
    }
    assert!(count >= 10, "seeds missing from {}", seeds.display());
}

/// An IFF/RIFF chunk: id, 32-bit size, body, pad byte.
fn chunk(id: &[u8; 4], body: &[u8], big_endian: bool) -> Vec<u8> {
    let size = body.len() as u32;
    let mut out = id.to_vec();
    out.extend_from_slice(&if big_endian {
        size.to_be_bytes()
    } else {
        size.to_le_bytes()
    });
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// An AIFF whose `MARK` and `COMT` chunks each declare `per_chunk` entries: marker ids
/// count up across the file, and every comment names a marker.
fn aiff_with_marker_chunks(mark_chunks: usize, comt_chunks: usize, per_chunk: u16) -> Vec<u8> {
    let mut body = b"AIFF".to_vec();
    let mut id = 0u16;
    for _ in 0..mark_chunks {
        let mut mark = per_chunk.to_be_bytes().to_vec();
        for _ in 0..per_chunk {
            id = id.wrapping_add(1);
            mark.extend_from_slice(&id.to_be_bytes());
            mark.extend_from_slice(&u32::from(id).to_be_bytes());
            mark.extend_from_slice(&[0, 0]); // an empty name and its pad byte
        }
        body.extend(chunk(b"MARK", &mark, true));
    }
    let mut marker = 0u16;
    for _ in 0..comt_chunks {
        let mut comt = per_chunk.to_be_bytes().to_vec();
        for _ in 0..per_chunk {
            marker = marker.wrapping_add(1);
            comt.extend_from_slice(&0u32.to_be_bytes());
            comt.extend_from_slice(&marker.to_be_bytes());
            comt.extend_from_slice(&[0, 1, b'n', 0]);
        }
        body.extend(chunk(b"COMT", &comt, true));
    }
    let mut file = b"FORM".to_vec();
    file.extend_from_slice(&(body.len() as u32).to_be_bytes());
    file.extend(body);
    file
}

#[test]
fn aiff_markers_spread_over_many_chunks_are_capped_per_file_and_read_quickly() {
    // 409,600 markers against 327,680 comments in 6.5 MB: under the metadata byte limit,
    // and minutes of work if each marker were looked up by walking the comments.
    let file = aiff_with_marker_chunks(100, 80, 4096);
    let started = std::time::Instant::now();
    let read = metadata::parse(&file);
    let elapsed = started.elapsed();
    assert_eq!(read.cues.len(), metadata::MAX_MARKERS);
    assert!(read.cues.iter().all(|cue| cue.note.as_deref() == Some("n")));
    assert_eq!(read.cues[4095].position, 4096);
    assert!(
        read.info.is_empty(),
        "every kept comment names a kept marker"
    );
    assert!(elapsed < std::time::Duration::from_secs(2), "{elapsed:?}");
}

#[test]
fn aiff_comments_for_missing_markers_are_capped_per_file() {
    let file = aiff_with_marker_chunks(0, 3, 4096);
    let read = metadata::parse(&file);
    assert_eq!(read.info.len(), metadata::MAX_MARKERS);
    assert!(read.cues.is_empty());
}

#[test]
fn wav_cues_and_loops_spread_over_many_chunks_are_capped_per_file() {
    let mut cue = 4096u32.to_le_bytes().to_vec();
    cue.resize(4 + 4096 * 24, 0);
    let mut smpl = vec![0u8; 36];
    smpl[28..32].copy_from_slice(&4096u32.to_le_bytes());
    smpl.resize(36 + 4096 * 24, 0);
    let mut body = b"WAVE".to_vec();
    for _ in 0..10 {
        body.extend(chunk(b"cue ", &cue, false));
        body.extend(chunk(b"smpl", &smpl, false));
    }
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(body.len() as u32).to_le_bytes());
    file.extend(body);
    let read = metadata::parse(&file);
    assert_eq!(read.cues.len(), metadata::MAX_MARKERS);
    assert_eq!(read.loops.len(), metadata::MAX_MARKERS);
}

#[test]
fn caf_regions_and_tags_spread_over_many_chunks_are_capped_per_file() {
    // One region: id, flags, two markers (`rbeg` at 0, `rend` at 1).
    let mut region = [1u32, 0, 2].map(u32::to_be_bytes).concat();
    for (kind, position) in [(b"rbeg", 0.0f64), (b"rend", 1.0)] {
        region.extend_from_slice(kind);
        region.extend_from_slice(&position.to_be_bytes());
        region.extend_from_slice(&[0; 16]); // marker id, SMPTE time, channel
    }
    let mut regn = [0u32, 4096].map(u32::to_be_bytes).concat();
    regn.extend(region.repeat(4096));
    let mut info = 4096u32.to_be_bytes().to_vec();
    info.extend(b"k\0v\0".repeat(4096));
    let mut file = b"caff\0\x01\0\0".to_vec();
    for _ in 0..4 {
        for (id, body) in [(b"regn", &regn), (b"info", &info)] {
            file.extend_from_slice(id);
            file.extend_from_slice(&(body.len() as u64).to_be_bytes());
            file.extend_from_slice(body);
        }
    }
    let read = metadata::parse(&file);
    assert_eq!(read.cues.len(), metadata::MAX_MARKERS);
    assert_eq!(read.cues[0].length, 1);
    assert_eq!(read.info.len(), metadata::MAX_MARKERS);
}
