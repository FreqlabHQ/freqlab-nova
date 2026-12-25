//! What an audio file says about itself besides the audio: loops, the root key and fine
//! tuning, cue points and regions with labels and notes, key/velocity ranges and gain,
//! tempo and beat information, text tags, Broadcast WAV, iXML and axml, and the speaker
//! mask.
//!
//! Read from WAV/RF64/BW64 (`fmt ` mask, `smpl`, `inst`, `cue `, `LIST`/`adtl` labels,
//! notes and regions, `LIST`/`INFO`, `acid`, `bext`, `iXML`, `axml`), AIFF/AIFF-C
//! (`MARK`, `INST`, `COMT`, `basc`, `NAME`, `AUTH`, `(c) `, `ANNO`), CAF (`info`, `chan`,
//! `mark`/`strg`, `regn`, `inst`) and the Vorbis comments of Ogg Vorbis, Ogg Opus and FLAC
//! (as [`Metadata::info`]). Written by [`crate::write_wav_with`], [`crate::write_aiff`],
//! [`crate::write_caf`] and the lossy writers' comments.

use crate::error::{AudioIoError, InFile};
use std::collections::HashMap;
use std::hash::Hash;
use std::path::Path;

mod aiff;
mod wav;

pub(crate) use aiff::aiff_chunks;
pub(crate) use wav::wav_chunks;

/// How a loop plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoopKind {
    /// Start to end, then from the start again.
    #[default]
    Forward,
    /// Forward then backward.
    PingPong,
    /// End to start, then from the end again.
    Backward,
}

/// A loop, in frames: `start..end` (end exclusive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleLoop {
    /// First frame of the loop.
    pub start: u64,
    /// Frame just past the loop's last.
    pub end: u64,
    /// Direction of play.
    pub kind: LoopKind,
    /// 0 loops forever.
    pub play_count: u32,
}

/// A marker at `position` (frames), with its label and note if it has them. A `length`
/// above 0 makes it a region (WAV `ltxt`; AIFF and CAF markers have none).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cue {
    /// The marker's frame.
    pub position: u64,
    /// Its name (WAV `labl`, AIFF and CAF marker names).
    pub label: Option<String>,
    /// A longer comment (WAV `adtl`/`note`, AIFF `COMT` tied to the marker).
    pub note: Option<String>,
    /// Frames the region covers; 0 for a point.
    pub length: u64,
}

/// How a sample maps onto a keyboard (WAV `inst`, AIFF `INST`); the root key and fine
/// tuning are [`Metadata::root_key`] and [`Metadata::fine_tune_cents`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instrument {
    /// Playback gain, dB (WAV stores -128..=127, AIFF -32768..=32767).
    pub gain_db: i16,
    /// Lowest MIDI key the sample plays on, 0..=127.
    pub low_note: u8,
    /// Highest MIDI key the sample plays on (inclusive), 0..=127.
    pub high_note: u8,
    /// Lowest velocity it plays at, 1..=127.
    pub low_velocity: u8,
    /// Highest velocity it plays at (inclusive), 1..=127.
    pub high_velocity: u8,
}

impl Default for Instrument {
    fn default() -> Self {
        Self {
            gain_db: 0,
            low_note: 0,
            high_note: 127,
            low_velocity: 1,
            high_velocity: 127,
        }
    }
}

/// Tempo and beat information for loops: WAV `acid` (Acidized files) and AIFF `basc`
/// (Apple Loops). AIFF has no tempo (it reads as 0.0) and no stretch or disk flags.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LoopInfo {
    /// A one-shot rather than a loop.
    pub one_shot: bool,
    /// The loop's key, as a MIDI note.
    pub root_note: Option<u8>,
    /// Beats in the loop.
    pub beats: u32,
    /// Time signature numerator.
    pub numerator: u16,
    /// Time signature denominator.
    pub denominator: u16,
    /// Beats per minute; 0.0 when unknown.
    pub tempo: f32,
    /// ACID: stretch with the project tempo.
    pub stretch: bool,
    /// ACID: stream from disk rather than load.
    pub disk_based: bool,
}

/// The Broadcast WAV `bext` chunk (EBU Tech 3285 v2). Strings longer than their fields
/// are cut; read strings are trimmed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BroadcastWav {
    /// Up to 256 bytes.
    pub description: String,
    /// Up to 32 bytes.
    pub originator: String,
    /// Up to 32 bytes.
    pub originator_reference: String,
    /// `yyyy-mm-dd`.
    pub origination_date: String,
    /// `hh:mm:ss`.
    pub origination_time: String,
    /// The file's start, in samples since midnight.
    pub time_reference: u64,
    /// The version written is at least 1 with a UMID and 2 with any loudness value.
    pub version: u16,
    /// SMPTE 330M UMID (basic: the first 32 bytes, extended: all 64).
    pub umid: Option<[u8; 64]>,
    /// Integrated loudness, LUFS (stored in 0.01 steps, -327.67..=327.67).
    pub loudness_value: Option<f32>,
    /// Loudness range, LU.
    pub loudness_range: Option<f32>,
    /// dBTP.
    pub max_true_peak: Option<f32>,
    /// LUFS.
    pub max_momentary_loudness: Option<f32>,
    /// LUFS.
    pub max_short_term_loudness: Option<f32>,
    /// EBU R98 lines (`A=PCM,F=48000,W=24,M=stereo,T=...`), CR/LF separated.
    pub coding_history: String,
}

/// What an audio file says about itself besides the audio.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Metadata {
    /// The MIDI key the sample plays at its own pitch.
    pub root_key: Option<u8>,
    /// Fine tuning of the root key, cents. AIFF and WAV `inst` store -50..=50; WAV `smpl`
    /// stores 0..100 above the root key, so a WAV's `smpl` writes negative tuning as 0
    /// (its `inst`, written with an [`Instrument`], keeps it).
    pub fine_tune_cents: f32,
    /// Loops in file order (at most [`MAX_MARKERS`] read).
    pub loops: Vec<SampleLoop>,
    /// Markers and regions in file order (at most [`MAX_MARKERS`] read).
    pub cues: Vec<Cue>,
    /// Key and velocity range, gain.
    pub instrument: Option<Instrument>,
    /// Tempo, beats, meter.
    pub loop_info: Option<LoopInfo>,
    /// Text tags as `(id, text)`, keyed by RIFF `INFO` ids: `INAM` title, `IART` artist,
    /// `ICMT` comment, `ICOP` copyright, `ICRD` date, `IGNR` genre, `IPRD` album, `ISFT`
    /// software, `ITRK` track, `IKEY` keywords, `ISBJ` subject, `IENG` engineer and so
    /// on. AIFF's `NAME`, `AUTH`, `(c) ` and `ANNO` read as and write from `INAM`,
    /// `IART`, `ICOP` and `ICMT`; CAF `info` keys map to the same ids where one exists
    /// (`title` → `INAM`…) and are kept as they are otherwise; so do Vorbis comment names
    /// (Ogg Vorbis, Ogg Opus, FLAC: `TITLE` → `INAM`, `ARTIST` → `IART`, `ALBUM` →
    /// `IPRD`, `DATE` → `ICRD`, `GENRE` → `IGNR`, `COMMENT` → `ICMT`…). WAV writes only
    /// 4-character ids.
    pub info: Vec<(String, String)>,
    /// Broadcast WAV.
    pub broadcast: Option<BroadcastWav>,
    /// The `iXML` chunk (production audio metadata), as text.
    pub ixml: Option<String>,
    /// The `axml` chunk (EBU Core / ISRC), as text.
    pub axml: Option<String>,
    /// The WAV speaker mask (`WAVE_FORMAT_EXTENSIBLE` files: bit 0 front left, 1 front
    /// right, 2 centre, 3 LFE, 4 back left…). Written when its bit count matches the
    /// channels; otherwise the first channels' bits are set.
    pub channel_mask: Option<u32>,
}

impl Metadata {
    /// The text of tag `id` (an `INFO` id such as `INAM`).
    pub fn info(&self, id: &str) -> Option<&str> {
        self.info
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, text)| text.as_str())
    }
}

/// The root key of a file that gives none: middle C.
pub(crate) const DEFAULT_ROOT_KEY: u8 = 60;

/// Chunks bigger than this aren't metadata: skipped unread.
const MAX_CHUNK: usize = 1 << 20;
/// Most loops, most cues and most tags kept from one file, however many chunks they are
/// spread over; the rest are dropped.
pub const MAX_MARKERS: usize = 4096;

/// Appends `item` unless `list` already holds [`MAX_MARKERS`]. Returns whether there was
/// room, so a reader can stop walking a chunk once its list is full.
pub(crate) fn keep<T>(list: &mut Vec<T>, item: T) -> bool {
    let room = list.len() < MAX_MARKERS;
    if room {
        list.push(item);
    }
    room
}

/// `entries` keyed by id, keeping the first entry for each id. A map keeps matching
/// thousands of markers to thousands of labels linear.
pub(crate) fn first_by_id<K: Eq + Hash, T>(
    entries: impl IntoIterator<Item = (K, T)>,
) -> HashMap<K, T> {
    let mut map = HashMap::new();
    for (id, value) in entries {
        map.entry(id).or_insert(value);
    }
    map
}

/// Most metadata bytes read from one file (the chunks that matter, not the audio).
const MAX_METADATA: usize = 8 << 20;

/// Most chunk headers [`read_metadata`] reads from one file. Real files hold a few dozen;
/// one made of empty chunks would otherwise be walked eight bytes at a time to its end.
const MAX_CHUNKS: usize = 1 << 16;

/// Reads the metadata of a WAV (RIFF, RF64 or BW64), AIFF or CAF file, and the
/// comments of an Ogg Vorbis, Ogg Opus or FLAC file (other formats have none here: an
/// empty [`Metadata`]; [`crate::AudioStream::tags`] reads MP3 and MPEG-4 tags). Only
/// chunk headers and the metadata chunks are read; the audio is skipped, so a
/// multi-gigabyte file costs a few kilobytes. Chunks past the first 65,536 are not
/// looked at.
///
/// # Errors
///
/// The file could not be opened or read. A damaged file is not an error: what can be
/// read of its metadata is returned.
pub fn read_metadata(path: impl AsRef<Path>) -> Result<Metadata, AudioIoError> {
    let path = path.as_ref();
    let file = std::fs::File::open(path).in_file(path.display())?;
    let bytes = metadata_chunks(std::io::BufReader::new(file)).in_file(path.display())?;
    Ok(parse(&bytes))
}

/// The file's header followed by just its metadata chunks, as `parse` reads them.
fn metadata_chunks<R: std::io::Read + std::io::Seek>(
    mut file: std::io::BufReader<R>,
) -> std::io::Result<Vec<u8>> {
    use std::io::{ErrorKind, Read, Seek, SeekFrom};
    let mut out = vec![0u8; 12];
    if let Err(error) = file.read_exact(&mut out) {
        return if error.kind() == ErrorKind::UnexpectedEof {
            Ok(Vec::new())
        } else {
            Err(error)
        };
    }
    let kind = match &out[..4] {
        b"FORM" => Kind::Aiff,
        b"RIFF" | b"RF64" | b"BW64" => Kind::Wav,
        b"caff" => Kind::Caf,
        b"OggS" | b"fLaC" => {
            // Vorbis comments: in the first pages (Ogg) or metadata blocks (FLAC).
            let limit = (crate::comments::MAX_COMMENTS_BYTES + (64 << 10)) as u64;
            file.take(limit - 12).read_to_end(&mut out)?;
            return Ok(out);
        }
        _ => return Ok(out),
    };
    let wanted: &[&[u8; 4]] = match kind {
        Kind::Aiff => &[
            b"MARK", b"INST", b"COMT", b"basc", b"NAME", b"AUTH", b"(c) ", b"ANNO",
        ],
        Kind::Wav => &[
            b"fmt ", b"ds64", b"smpl", b"inst", b"cue ", b"LIST", b"bext", b"acid", b"iXML",
            b"axml",
        ],
        Kind::Caf => &[b"info", b"chan", b"strg", b"mark", b"regn", b"inst"],
    };
    // CAF: an 8-byte file header, then 12-byte chunk headers with 64-bit sizes.
    let header_len = if kind == Kind::Caf {
        file.seek(SeekFrom::Start(8))?;
        out.truncate(8);
        12
    } else {
        8
    };
    // RF64's 64-bit `data` size, from `ds64`.
    let mut data64: Option<u64> = None;
    let mut header = [0u8; 12];
    for _ in 0..MAX_CHUNKS {
        match file.read_exact(&mut header[..header_len]) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        }
        let id = [header[0], header[1], header[2], header[3]];
        let size = match kind {
            Kind::Aiff => u64::from(u32be(&header, 4)),
            Kind::Wav => match (u32le(&header, 4), &id, data64) {
                (u32::MAX, b"data", Some(size)) => size,
                (size, ..) => u64::from(size),
            },
            Kind::Caf => {
                let size = u64::from_be_bytes(array(&header, 4));
                // -1: the audio runs to the end of the file.
                if size == u64::MAX {
                    break;
                }
                size
            }
        };
        let pad = if kind == Kind::Caf { 0 } else { size & 1 };
        // A size that doesn't fit `usize` (a 64-bit CAF size on a 32-bit target) is
        // skipped like any other chunk over the limit, not truncated into range.
        let kept = usize::try_from(size).ok().filter(|&size| {
            wanted.contains(&&id)
                && size <= MAX_CHUNK
                && out.len() + header_len + size <= MAX_METADATA
        });
        if let Some(size) = kept {
            let start = out.len();
            out.extend_from_slice(&header[..header_len]);
            out.resize(start + header_len + size, 0);
            if file.read_exact(&mut out[start + header_len..]).is_err() {
                out.truncate(start);
                break;
            }
            if &id == b"ds64" && size >= 16 {
                data64 = Some(u64le(&out, start + header_len + 8));
            }
            if pad == 1 {
                out.push(0);
                file.seek_relative(1)?;
            }
        } else {
            // A crafted size near u64::MAX can't overflow: stop scanning instead.
            let Some(Ok(skip)) = size.checked_add(pad).map(i64::try_from) else {
                break;
            };
            // Relative, so a skip inside the buffer costs no system call.
            file.seek_relative(skip)?;
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Wav,
    Aiff,
    Caf,
}

/// [`read_metadata`] on bytes already in memory (a whole file, or its header and
/// metadata chunks). Bytes that are damaged or of another format give what can be read,
/// down to an empty [`Metadata`].
pub fn parse(bytes: &[u8]) -> Metadata {
    match bytes.get(..4) {
        Some(b"RIFF" | b"RF64" | b"BW64") if bytes.get(8..12) == Some(b"WAVE") => wav::read(bytes),
        Some(b"FORM") if matches!(bytes.get(8..12), Some(b"AIFF" | b"AIFC")) => aiff::read(bytes),
        Some(b"caff") => crate::caf::read_metadata(bytes),
        Some(b"OggS" | b"fLaC") => Metadata {
            info: crate::comments::read(bytes),
            ..Metadata::default()
        },
        _ => Metadata::default(),
    }
}

/// The `N` bytes at `at`, which the caller has checked are there.
pub(crate) fn array<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    std::array::from_fn(|index| bytes[at + index])
}

pub(crate) fn u16le(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2)
        .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}
pub(crate) fn u32le(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
pub(crate) fn u64le(b: &[u8], at: usize) -> u64 {
    u64::from(u32le(b, at)) | (u64::from(u32le(b, at + 4)) << 32)
}
pub(crate) fn u16be(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2)
        .map_or(0, |b| u16::from_be_bytes([b[0], b[1]]))
}
pub(crate) fn u32be(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Text up to the first NUL, trimmed; `None` when empty.
pub(crate) fn text(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// One RIFF or IFF chunk of a file in memory.
pub(crate) struct Chunk {
    pub(crate) id: [u8; 4],
    /// Where its body is, cut to the bytes there are.
    pub(crate) body: std::ops::Range<usize>,
    /// The size its header declares (`data64` for an RF64 `data` chunk).
    pub(crate) size: u64,
}

/// Walks the chunks of `bytes` from `start`, with `big_endian` sizes (IFF) or little-
/// endian ones (RIFF). `data64` replaces a `data` chunk's size of `u32::MAX` (RF64). The
/// walk ends at the first chunk header that isn't whole, which is also where a chunk
/// claiming more than the file holds leaves it.
pub(crate) fn walk(
    bytes: &[u8],
    start: usize,
    big_endian: bool,
    data64: Option<u64>,
) -> impl Iterator<Item = Chunk> + '_ {
    let mut at = start;
    std::iter::from_fn(move || {
        let header = bytes.get(at..at.checked_add(8)?)?;
        let id = [header[0], header[1], header[2], header[3]];
        let size = if big_endian {
            u32be(header, 4)
        } else {
            u32le(header, 4)
        };
        let size = match (size, &id, data64) {
            (u32::MAX, b"data", Some(size)) => size,
            (size, ..) => u64::from(size),
        };
        let body_start = at + 8;
        let len = usize::try_from(size).unwrap_or(usize::MAX);
        let body_end = body_start.saturating_add(len);
        // Chunks are padded to even sizes. A position that saturates is past every file.
        at = body_end.saturating_add((size & 1) as usize);
        Some(Chunk {
            id,
            body: body_start..body_end.min(bytes.len()),
            size,
        })
    })
}

/// `(id, body)` of each metadata-sized chunk in `bytes` (from `start`); see [`walk`].
/// Bigger chunks are left out, except the audio.
pub(crate) fn chunks(
    bytes: &[u8],
    start: usize,
    big_endian: bool,
    data64: Option<u64>,
) -> Vec<([u8; 4], &[u8])> {
    walk(bytes, start, big_endian, data64)
        .filter(|chunk| {
            chunk.size <= MAX_CHUNK as u64 || &chunk.id == b"data" || &chunk.id == b"SSND"
        })
        .map(|chunk| (chunk.id, &bytes[chunk.body]))
        .collect()
}

/// Appends a chunk: id, 32-bit size (`big_endian` for AIFF), body, pad byte.
pub(crate) fn push_chunk(out: &mut Vec<u8>, id: &[u8; 4], body: &[u8], big_endian: bool) {
    out.extend_from_slice(id);
    let size = body.len() as u32;
    out.extend_from_slice(&if big_endian {
        size.to_be_bytes()
    } else {
        size.to_le_bytes()
    });
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_rf64_data_size_near_u64_max_stops_the_scan() {
        // ds64 says the data chunk is u64::MAX bytes (odd, so padding would overflow).
        let mut rf64 = b"RF64\xff\xff\xff\xffWAVEds64\x1c\0\0\0".to_vec();
        rf64.extend_from_slice(&0u64.to_le_bytes());
        rf64.extend_from_slice(&u64::MAX.to_le_bytes());
        rf64.extend_from_slice(&0u64.to_le_bytes());
        rf64.extend_from_slice(&0u32.to_le_bytes());
        rf64.extend_from_slice(b"data\xff\xff\xff\xff");
        let _ = parse(&rf64);
    }

    /// A reader that counts the reads made of it.
    struct Counted<'a> {
        bytes: std::io::Cursor<&'a [u8]>,
        reads: usize,
    }

    impl std::io::Read for Counted<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            self.bytes.read(buf)
        }
    }

    impl std::io::Seek for Counted<'_> {
        fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
            self.bytes.seek(pos)
        }
    }

    /// A WAV of `empty` empty chunks followed by a `LIST` chunk naming the file "late".
    fn wav_of_empty_chunks(empty: usize) -> Vec<u8> {
        let mut wav = b"RIFF\0\0\0\0WAVE".to_vec();
        for _ in 0..empty {
            wav.extend_from_slice(b"JUNK\0\0\0\0");
        }
        push_chunk(&mut wav, b"LIST", b"INFOINAM\x05\0\0\0late\0\0", false);
        wav
    }

    #[test]
    fn a_long_run_of_empty_chunks_is_read_in_buffers_and_only_so_far() {
        let within = wav_of_empty_chunks(MAX_CHUNKS - 1);
        let mut counted = Counted {
            bytes: std::io::Cursor::new(&within),
            reads: 0,
        };
        let kept = metadata_chunks(std::io::BufReader::new(&mut counted)).unwrap();
        assert_eq!(parse(&kept).info("INAM"), Some("late"));
        // Half a megabyte of headers through an 8 KiB buffer, not two calls per header.
        assert!(counted.reads < 200, "{} reads", counted.reads);

        let past = wav_of_empty_chunks(MAX_CHUNKS);
        let kept = metadata_chunks(std::io::BufReader::new(std::io::Cursor::new(&past))).unwrap();
        assert_eq!(kept, b"RIFF\0\0\0\0WAVE", "the scan stops at the limit");
    }

    #[test]
    fn damaged_files_are_read_as_far_as_they_go() {
        assert_eq!(parse(b""), Metadata::default());
        let mut riff = b"RIFF\xff\xff\xff\xffWAVEsmpl\xff\xff\x00\x00".to_vec();
        riff.extend_from_slice(&[0xff; 40]);
        let _ = parse(&riff);
        let _ = parse(b"FORM\0\0\0\x10AIFFMARK\0\0\0\x08\xff\xff");
        let _ = parse(b"RF64\xff\xff\xff\xffWAVEds64\x1c\0\0\0\xff\xff");
        let _ = parse(b"caff\0\x01\0\0info\xff\xff\xff\xff\xff\xff\xff\xff\0\0\0\x09");
        for kind in [&b"inst"[..], b"acid", b"bext", b"LIST", b"iXML", b"cue "] {
            let mut riff = b"RIFF\0\0\0\0WAVE".to_vec();
            riff.extend_from_slice(kind);
            riff.extend_from_slice(&3u32.to_le_bytes());
            riff.extend_from_slice(&[0xff; 3]);
            let _ = parse(&riff);
        }
    }
}
