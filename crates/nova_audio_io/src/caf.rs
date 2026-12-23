//! Core Audio Format: writing linear PCM CAF files (any length: CAF sizes are 64-bit),
//! with text tags (`info`), a speaker bitmap (`chan`), markers and loops (`mark`, names
//! in `strg`), regions (`regn`) and the instrument chunk (`inst`), and reading them back.
//! Decoding (PCM and Apple Lossless in CAF) goes through [`crate::load()`]. Not real-time
//! safe: call it from a task or the UI side.

use std::io::Write;
use std::path::Path;

use crate::error::{AudioIoError, InFile};
use crate::metadata::{DEFAULT_ROOT_KEY, MAX_MARKERS, array, first_by_id, keep, text, u32be};
use crate::output::replace_file;
use crate::{AudioFile, Cue, Instrument, LoopKind, Metadata, SampleLoop, WavFormat};

/// CAF `info` keys and the RIFF `INFO` ids [`Metadata::info`] keeps them under.
const KEYS: [(&str, &str); 10] = [
    ("title", "INAM"),
    ("artist", "IART"),
    ("album", "IPRD"),
    ("comments", "ICMT"),
    ("copyright", "ICOP"),
    ("genre", "IGNR"),
    ("encoding application", "ISFT"),
    ("recorded date", "ICRD"),
    ("track number", "ITRK"),
    ("keywords", "IKEY"),
];

/// `kCAFChannelLayoutTag_UseChannelBitmap`.
const USE_BITMAP: u32 = 1 << 16;

/// Writes `file` as a linear PCM CAF (big-endian 16/24/32-bit integers or 32/64-bit
/// floats, as Apple's tools write them; `Pcm8` is refused, as Nova's reader can't read
/// it back).
///
/// From `metadata`, the [`info`](Metadata::info) tags become the `info` chunk (`INAM` as
/// `title`, `IART` as `artist` and so on; other ids as they are) and the
/// [`channel_mask`](Metadata::channel_mask) the `chan` chunk. Cues without a length become
/// generic markers in `mark` (names in `strg`), and the first and second loops the sustain
/// and release loops there; cues with a length become regions (`regn`). The root key,
/// tuning and [`crate::Instrument`] go in `inst`. CAF has no place for cue notes or further
/// loops, so they are left out.
///
/// # Errors
///
/// As [`crate::write_wav`] (no channels, more than [`crate::MAX_CHANNELS`], a rate outside
/// [`crate::SAMPLE_RATES`], an I/O failure), and [`WavFormat::Pcm8`]. There is no 4 GiB
/// limit.
pub fn write_caf(
    path: impl AsRef<Path>,
    file: &AudioFile,
    format: WavFormat,
    metadata: &Metadata,
) -> Result<(), AudioIoError> {
    let path = path.as_ref();
    let channels = file.channels.len();
    crate::wav::check(channels, file.sample_rate).in_file(path.display())?;
    if format == WavFormat::Pcm8 {
        // Core Audio reads 8-bit CAF, but symphonia (Nova's reader) doesn't.
        return Err(
            AudioIoError::unsupported("8-bit CAF isn't supported (use 16 bits or more)")
                .in_file(path.display()),
        );
    }
    let frames = file.frames();
    let header = caf_header(channels, file.sample_rate, format, frames as u64, metadata);
    replace_file(path, |out| {
        out.write_all(&header)?;
        crate::wav::write_samples(
            out,
            &file.channels,
            frames,
            format,
            true,
            &mut crate::wav::Tpdf::default(),
            false,
        )
    })
    .in_file(path.display())
}

/// Everything a linear PCM CAF holds before its samples, for `frames` frames: its
/// length doesn't depend on `frames` (the `data` size is 64-bit), so a writer can
/// rewrite it when it finishes.
pub(crate) fn caf_header(
    channels: usize,
    sample_rate: u32,
    format: WavFormat,
    frames: u64,
    metadata: &Metadata,
) -> Vec<u8> {
    let bytes = format.bytes();
    let mut header = Vec::new();
    header.extend_from_slice(b"caff");
    header.extend_from_slice(&1u16.to_be_bytes());
    header.extend_from_slice(&0u16.to_be_bytes());

    let mut desc = Vec::with_capacity(32);
    desc.extend_from_slice(&f64::from(sample_rate).to_be_bytes());
    desc.extend_from_slice(b"lpcm");
    let flags: u32 = if format.is_float() { 1 } else { 0 };
    for value in [
        flags,
        (channels * bytes) as u32,
        1,
        channels as u32,
        (bytes * 8) as u32,
    ] {
        desc.extend_from_slice(&value.to_be_bytes());
    }
    push(&mut header, b"desc", &desc);
    push_metadata_chunks(&mut header, channels, metadata);

    // `data`: an edit count, then the samples.
    let data_size = 4 + frames * (channels * bytes) as u64;
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_size.to_be_bytes());
    header.extend_from_slice(&0u32.to_be_bytes());
    header
}

/// The `chan`, `info` and marker chunks for `metadata` (shared with the ALAC writer).
pub(crate) fn push_metadata_chunks(header: &mut Vec<u8>, channels: usize, metadata: &Metadata) {
    if let Some(mask) = metadata.channel_mask
        && mask.count_ones() as usize == channels
    {
        let mut chan = Vec::with_capacity(12);
        for value in [USE_BITMAP, mask, 0] {
            chan.extend_from_slice(&value.to_be_bytes());
        }
        push(header, b"chan", &chan);
    }

    if !metadata.info.is_empty() {
        let mut info = (metadata.info.len() as u32).to_be_bytes().to_vec();
        for (id, value) in &metadata.info {
            let key = KEYS
                .iter()
                .find(|(_, riff)| riff == id)
                .map_or(id.as_str(), |(key, _)| key);
            for text in [key, value.as_str()] {
                info.extend(text.bytes().filter(|&b| b != 0));
                info.push(0);
            }
        }
        push(header, b"info", &info);
    }

    push_markers(header, metadata);
}

pub(crate) fn push(out: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(id);
    out.extend_from_slice(&(body.len() as u64).to_be_bytes());
    out.extend_from_slice(body);
}

/// Marker types (Apple's `kCAFMarkerType_*`).
const GENERIC: u32 = 0;
const REGION_START: u32 = u32::from_be_bytes(*b"rbeg");
const REGION_END: u32 = u32::from_be_bytes(*b"rend");
const SUSTAIN_START: u32 = u32::from_be_bytes(*b"slbg");
const SUSTAIN_END: u32 = u32::from_be_bytes(*b"slen");
const RELEASE_START: u32 = u32::from_be_bytes(*b"rlbg");
const RELEASE_END: u32 = u32::from_be_bytes(*b"rlen");
/// `kCAFRegionFlag_PlayForward`.
const PLAY_FORWARD: u32 = 2;
/// Bytes of a `CAFMarker`: type, position (f64), name id, SMPTE time (8), channel.
const MARKER: usize = 28;

/// One `CAFMarker`.
fn marker(out: &mut Vec<u8>, kind: u32, position: u64, name: u32) {
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&(position as f64).to_be_bytes());
    out.extend_from_slice(&name.to_be_bytes());
    out.extend_from_slice(&[0; 8]);
    out.extend_from_slice(&0u32.to_be_bytes());
}

/// `strg`, `mark`, `regn` and `inst` for `metadata`'s cues, loops and instrument.
fn push_markers(header: &mut Vec<u8>, metadata: &Metadata) {
    // Names: string ids from 1, offsets into the string bytes. Markers are named by
    // their marker id and regions by their region id, from one id space (as Core Audio
    // writes them).
    let mut next_id = 0u32;
    let mut ids: Vec<(u32, u64)> = Vec::new();
    let mut strings: Vec<u8> = Vec::new();
    let mut name = |label: &Option<String>, always: bool| -> u32 {
        let label = label.as_deref().filter(|label| !label.is_empty());
        if label.is_none() && !always {
            return 0;
        }
        next_id += 1;
        if let Some(label) = label {
            ids.push((next_id, strings.len() as u64));
            strings.extend(label.bytes().filter(|&b| b != 0));
            strings.push(0);
        }
        next_id
    };
    let mut markers = Vec::new();
    let mut count = 0u32;
    let mut regions = Vec::new();
    let mut region_count = 0u32;
    for cue in metadata.cues.iter().take(MAX_MARKERS) {
        if cue.length == 0 {
            let id = name(&cue.label, false);
            marker(&mut markers, GENERIC, cue.position, id);
            count += 1;
        } else {
            let id = name(&cue.label, true);
            region_count += 1;
            regions.extend_from_slice(&id.to_be_bytes());
            regions.extend_from_slice(&PLAY_FORWARD.to_be_bytes());
            regions.extend_from_slice(&2u32.to_be_bytes());
            marker(&mut regions, REGION_START, cue.position, 0);
            marker(
                &mut regions,
                REGION_END,
                cue.position.saturating_add(cue.length),
                0,
            );
        }
    }
    for (sample_loop, (start, end)) in metadata
        .loops
        .iter()
        .zip([(SUSTAIN_START, SUSTAIN_END), (RELEASE_START, RELEASE_END)])
    {
        marker(&mut markers, start, sample_loop.start, 0);
        marker(&mut markers, end, sample_loop.end, 0);
        count += 2;
    }
    if !ids.is_empty() {
        let mut strg = (ids.len() as u32).to_be_bytes().to_vec();
        for (id, offset) in &ids {
            strg.extend_from_slice(&id.to_be_bytes());
            strg.extend_from_slice(&offset.to_be_bytes());
        }
        strg.extend_from_slice(&strings);
        push(header, b"strg", &strg);
    }
    if count > 0 {
        let mut mark = 0u32.to_be_bytes().to_vec();
        mark.extend_from_slice(&count.to_be_bytes());
        mark.extend_from_slice(&markers);
        push(header, b"mark", &mark);
    }
    if region_count > 0 {
        let mut regn = 0u32.to_be_bytes().to_vec();
        regn.extend_from_slice(&region_count.to_be_bytes());
        regn.extend_from_slice(&regions);
        push(header, b"regn", &regn);
    }
    if metadata.root_key.is_some() || metadata.instrument.is_some() {
        let instrument = metadata.instrument.unwrap_or_default();
        let base = f32::from(metadata.root_key.unwrap_or(DEFAULT_ROOT_KEY))
            + metadata.fine_tune_cents / 100.0;
        let mut inst = Vec::with_capacity(28);
        inst.extend_from_slice(&base.to_be_bytes());
        inst.extend_from_slice(&[
            instrument.low_note,
            instrument.high_note,
            instrument.low_velocity,
            instrument.high_velocity,
        ]);
        inst.extend_from_slice(&f32::from(instrument.gain_db).to_be_bytes());
        inst.extend_from_slice(&[0; 16]); // start, sustain, release region ids; instrument id
        push(header, b"inst", &inst);
    }
}

/// The markers of a `mark` chunk or a region (`count` of them from `at`), as
/// `(type, position, name id)`; positions that aren't finite and non-negative are
/// dropped.
fn read_markers(body: &[u8], at: usize, count: usize) -> Vec<(u32, u64, u32)> {
    (0..count.min(MAX_MARKERS))
        .map_while(|index| {
            let start = at.checked_add(index.checked_mul(MARKER)?)?;
            let marker = body.get(start..start.checked_add(MARKER)?)?;
            let position = f64::from_be_bytes(marker[4..12].try_into().ok()?);
            Some((u32be(marker, 0), position, u32be(marker, 12)))
        })
        .filter(|(_, position, _)| position.is_finite() && *position >= 0.0)
        .map(|(kind, position, name)| (kind, position.min(u64::MAX as f64) as u64, name))
        .collect()
}

/// A `strg` chunk's strings by id.
fn read_strings(body: &[u8]) -> Vec<(u32, String)> {
    let count = (u32be(body, 0) as usize).min(MAX_MARKERS);
    let table_end = 4usize.saturating_add(count.saturating_mul(12));
    let Some(strings) = body.get(table_end..) else {
        return Vec::new();
    };
    (0..count)
        .filter_map(|index| {
            let entry = body.get(4 + index * 12..4 + index * 12 + 12)?;
            let offset = usize::try_from(u64::from_be_bytes(entry[4..12].try_into().ok()?)).ok()?;
            let rest = strings.get(offset..)?;
            Some((u32be(entry, 0), text(rest)?))
        })
        .collect()
}

/// The `info` tags, `chan` bitmap, markers, loops, regions and instrument of a CAF file
/// (its 8-byte header and chunks). Every count and offset is checked against the bytes.
pub(crate) fn read_metadata(bytes: &[u8]) -> Metadata {
    let mut metadata = Metadata::default();
    let mut strings: Vec<(u32, String)> = Vec::new();
    let mut markers: Vec<(u32, u64, u32)> = Vec::new();
    let mut regions: Vec<(u64, u64, u32, u32)> = Vec::new();
    let mut at = 8;
    // `at` can be anywhere up to `usize::MAX` after a chunk that claims a huge size, so
    // `at + 12` could overflow.
    while bytes.len().saturating_sub(at) >= 12 {
        let id = &bytes[at..at + 4];
        let size = u64::from_be_bytes(array(bytes, at + 4));
        let start = at + 12;
        let Some(end) = usize::try_from(size)
            .ok()
            .and_then(|size| start.checked_add(size))
        else {
            break;
        };
        let body = &bytes[start..end.min(bytes.len())];
        match id {
            b"info" if body.len() >= 4 => {
                let mut strings = body[4..].split(|&b| b == 0);
                for _ in 0..u32be(body, 0) {
                    let (Some(key), Some(value)) = (strings.next(), strings.next()) else {
                        break;
                    };
                    let (Some(key), Some(value)) = (text(key), text(value)) else {
                        continue;
                    };
                    let id = KEYS
                        .iter()
                        .find(|(caf, _)| caf.eq_ignore_ascii_case(&key))
                        .map_or(key, |(_, riff)| riff.to_string());
                    if !keep(&mut metadata.info, (id, value)) {
                        break;
                    }
                }
            }
            b"chan" if body.len() >= 12 && u32be(body, 0) == USE_BITMAP => {
                metadata.channel_mask = Some(u32be(body, 4));
            }
            b"strg" if body.len() >= 4 => strings = read_strings(body),
            b"mark" if body.len() >= 8 => {
                markers = read_markers(body, 8, u32be(body, 4) as usize);
            }
            b"regn" if body.len() >= 8 => {
                // Regions: id, flags, marker count, then their markers.
                let mut offset = 8usize;
                for _ in 0..u32be(body, 4) {
                    let Some(header) = body.get(offset..offset + 12) else {
                        break;
                    };
                    let count = (u32be(header, 8) as usize).min(MAX_MARKERS);
                    let found = read_markers(body, offset + 12, count);
                    let start = found.iter().find(|(kind, ..)| *kind == REGION_START);
                    let end = found.iter().find(|(kind, ..)| *kind == REGION_END);
                    if let (Some(start), Some(end)) = (start, end) {
                        // Named by the region id (Core Audio), or by its start marker.
                        let id = u32be(header, 0);
                        let region = (start.1, end.1.saturating_sub(start.1), id, start.2);
                        if !keep(&mut regions, region) {
                            break;
                        }
                    }
                    let Some(next) = count
                        .checked_mul(MARKER)
                        .and_then(|bytes| offset.checked_add(12 + bytes))
                    else {
                        break;
                    };
                    offset = next;
                }
            }
            b"inst" if body.len() >= 12 => {
                let base = f32::from_be_bytes(array(body, 0));
                if base.is_finite() && (0.0..128.0).contains(&base) {
                    let key = base.round();
                    metadata.root_key = Some(key as u8);
                    metadata.fine_tune_cents = ((base - key) * 100.0).clamp(-50.0, 50.0);
                }
                let gain = f32::from_be_bytes(array(body, 8));
                metadata.instrument = Some(Instrument {
                    gain_db: if gain.is_finite() {
                        gain.round().clamp(-32_768.0, 32_767.0) as i16
                    } else {
                        0
                    },
                    low_note: body[4].min(127),
                    high_note: body[5].min(127),
                    low_velocity: body[6].min(127),
                    high_velocity: body[7].min(127),
                });
            }
            _ => {}
        }
        at = end;
    }
    let strings = first_by_id(strings);
    let label = |id: u32| (id != 0).then(|| strings.get(&id).cloned()).flatten();
    for &(kind, position, name) in &markers {
        if kind != SUSTAIN_START
            && kind != SUSTAIN_END
            && kind != RELEASE_START
            && kind != RELEASE_END
        {
            let cue = Cue {
                position,
                label: label(name),
                note: None,
                length: 0,
            };
            keep(&mut metadata.cues, cue);
        }
    }
    for (position, length, region, name) in regions {
        let cue = Cue {
            position,
            label: label(region).or_else(|| label(name)),
            note: None,
            length,
        };
        keep(&mut metadata.cues, cue);
    }
    // Loops: the first start and end marker of each kind.
    for (start_kind, end_kind) in [(SUSTAIN_START, SUSTAIN_END), (RELEASE_START, RELEASE_END)] {
        let start = markers.iter().find(|(kind, ..)| *kind == start_kind);
        let end = markers.iter().find(|(kind, ..)| *kind == end_kind);
        if let (Some(start), Some(end)) = (start, end)
            && end.1 > start.1
        {
            metadata.loops.push(SampleLoop {
                start: start.1,
                end: end.1,
                kind: LoopKind::Forward,
                play_count: 0,
            });
        }
    }
    metadata
}
