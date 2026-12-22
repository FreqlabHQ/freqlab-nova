//! MP4/M4A: symphonia's isomp4 reader behind a walk of the atom tree that checks the sizes
//! and counts the file declares, and that reads the encoder delay and padding the reader
//! ignores.
//!
//! The walk refuses a file when an atom claims more than its parent holds, a table more
//! entries than its atom, or a sample more bytes than the file. symphonia 0.6 bounds its
//! own allocations from those fields; the walk stays in front of the largest of its
//! parsers as a second line.
//!
//! AAC starts with the encoder's priming frames (1024 from FFmpeg, 2112 from Core Audio)
//! and ends padded to a whole packet. The file says how much of the decoded audio is
//! real: an edit list (`elst`, FFmpeg) or an `iTunSMPB` tag (Core Audio, iTunes).
//! symphonia 0.6 reads neither, so [`Mp4Reader`] shifts the track's timestamps by the
//! priming and marks each packet's trims, which `load` and `AudioStream` apply.

use std::io::{Seek, SeekFrom};

use symphonia::core::codecs::CodecParameters;
use symphonia::core::errors::{Error, Result, SeekErrorKind, decode_error};
use symphonia::core::formats::prelude::*;
use symphonia::core::formats::probe::{ProbeFormatData, ProbeableFormat, Score, Scoreable};
use symphonia::core::io::{MediaSource, MediaSourceStream, ReadBytes, ScopedStream};
use symphonia::core::meta::Metadata;
use symphonia::default::formats::IsoMp4Reader;

/// Atoms visited before the walk gives up (a fragmented file has a few per fragment).
const MAX_ATOMS: usize = 1 << 16;
/// Nesting depth; real files go about eight deep (`moov/trak/mdia/minf/stbl/stsd/mp4a/esds`).
const MAX_DEPTH: usize = 16;
/// Bytes of an `iTunSMPB` value read (the tag is about 120).
const MAX_SMPB_LEN: u64 = 256;

/// Bytes kept buffered before the start when the stream is rewound for symphonia.
const REWIND_BEHIND: u64 = 16;

/// Audio sample entry types symphonia parses (stsd.rs); others it skips.
const AUDIO_SAMPLE_ENTRIES: [&[u8; 4]; 16] = [
    b"mp4a", b"alac", b"fLaC", b"Opus", b".mp3", b"lpcm", b"wave", b"alaw", b"ulaw", b"raw ",
    b"sowt", b"twos", b"in24", b"in32", b"fl32", b"fl64",
];
/// Containers whose children are atoms (`trak` is walked on its own).
const CONTAINERS: [&[u8; 4]; 10] = [
    b"moov", b"mdia", b"minf", b"stbl", b"edts", b"udta", b"mvex", b"moof", b"traf", b"dinf",
];

/// What a track's atoms say about its timing.
#[derive(Default, Clone, Copy)]
struct TrakTiming {
    id: u32,
    /// `mdhd`: the units of the track's timestamps and of `elst` media times.
    timescale: u32,
    /// The single edit that plays media, as (media time, duration in movie units).
    edit: Option<(u64, u64)>,
    /// More than one edit plays media, or one plays it at another rate: not a plain trim.
    complex_edits: bool,
    audio: bool,
}

/// The timing facts the walk collects for [`Mp4Reader`].
#[derive(Default)]
pub(super) struct Timing {
    /// `mvhd`: the units of `elst` durations.
    movie_timescale: u32,
    /// The first track with an audio sample entry.
    audio: Option<TrakTiming>,
    /// `iTunSMPB`: priming and total frames.
    smpb: Option<(u64, u64)>,
}

/// Frames to drop from the start of a track and how many follow, in its timestamp units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Trim {
    track_id: u32,
    priming: u64,
    frames: Option<u64>,
}

impl Timing {
    /// The audio track's trim: from its edit list if it has one, else from `iTunSMPB` when
    /// the track counts time in frames (`sample_rate`).
    fn trim(&self, sample_rate: impl Fn(u32) -> Option<u32>) -> Option<Trim> {
        let track = self.audio?;
        if track.complex_edits {
            return None;
        }
        let (priming, frames) = match track.edit {
            Some((media_time, duration)) => {
                // The duration is in movie units; the media time in the track's.
                let frames = (self.movie_timescale > 0 && duration > 0).then(|| {
                    (u128::from(duration) * u128::from(track.timescale)
                        / u128::from(self.movie_timescale))
                    .min(u128::from(u64::MAX)) as u64
                });
                (media_time, frames)
            }
            None => {
                let (priming, total) = self.smpb?;
                if sample_rate(track.id) != Some(track.timescale) {
                    return None;
                }
                (priming, (total > 0).then_some(total))
            }
        };
        (priming > 0 || frames.is_some()).then_some(Trim {
            track_id: track.id,
            priming,
            frames,
        })
    }
}

/// The `iTunSMPB` value: hex fields, the second the priming, the fourth the total frames
/// (` 00000000 00000840 000000AF 0000000000002B11 ...`).
fn parse_smpb(value: &[u8]) -> Option<(u64, u64)> {
    let text = std::str::from_utf8(value).ok()?;
    let mut fields = text.split_ascii_whitespace();
    fields.next()?;
    let priming = u64::from_str_radix(fields.next()?, 16).ok()?;
    fields.next()?;
    let total = u64::from_str_radix(fields.next()?, 16).ok()?;
    Some((priming, total))
}

/// Walks the atoms from the stream's position and rewinds. Unseekable streams aren't
/// walked (Nova opens files and memory, which seek).
fn check(source: &mut MediaSourceStream<'_>) -> Result<Timing> {
    if !source.is_seekable() {
        return Ok(Timing::default());
    }
    let start = source.pos();
    let end = source.byte_len();
    let result = scan_mp4(source, end);
    // Back to the start, with the bytes before it buffered again: the probe stops at the
    // `ftyp` marker, and isomp4's reader steps back over the atom size in front of it with
    // a buffered seek.
    let behind = start.min(REWIND_BEHIND);
    source.seek(SeekFrom::Start(start - behind))?;
    source.ignore_bytes(behind)?;
    result
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Parent {
    Root,
    Atom,
    Stsd,
    SampleEntry,
    Ilst,
    IlstItem,
}

struct Walk<'a, 's> {
    source: &'a mut MediaSourceStream<'s>,
    file_len: u64,
    atoms: usize,
    timing: Timing,
    /// The track being walked.
    trak: Option<TrakTiming>,
}

fn scan_mp4(source: &mut MediaSourceStream<'_>, end: Option<u64>) -> Result<Timing> {
    let Some(end) = end else {
        return Ok(Timing::default());
    };
    // The probe leaves the stream at the `ftyp` marker, which follows the atom's size.
    let mut start = source.pos();
    let mut marker = [0u8; 4];
    if source.read_buf_exact(&mut marker).is_ok() && &marker == b"ftyp" && start >= 4 {
        start -= 4;
    }
    let mut walk = Walk {
        source,
        file_len: end,
        atoms: 0,
        timing: Timing::default(),
        trak: None,
    };
    walk.children(start, end, Parent::Root, 0)?;
    Ok(walk.timing)
}

impl Walk<'_, '_> {
    fn goto(&mut self, pos: u64) -> Result<()> {
        let current = self.source.pos();
        if pos >= current {
            self.source.ignore_bytes(pos - current)?;
        } else {
            self.source.seek(SeekFrom::Start(pos))?;
        }
        Ok(())
    }

    fn u32_at(&mut self, pos: u64) -> Result<u32> {
        self.goto(pos)?;
        Ok(self.source.read_be_u32()?)
    }

    fn children(&mut self, mut pos: u64, end: u64, parent: Parent, depth: usize) -> Result<()> {
        if depth > MAX_DEPTH {
            return decode_error("isomp4: atoms nested deeper than a real file");
        }
        while pos < end {
            self.atoms += 1;
            if self.atoms > MAX_ATOMS {
                return decode_error("isomp4: more atoms than a real file has");
            }
            if end - pos < 8 {
                // QuickTime ends some lists with a 32-bit zero.
                if end - pos == 4 && self.u32_at(pos)? == 0 {
                    return Ok(());
                }
                return decode_error("isomp4: an atom header runs past its parent");
            }
            self.goto(pos)?;
            let size = self.source.read_be_u32()?;
            let kind = self.source.read_quad_bytes()?;
            let (header, size) = match size {
                0 if parent == Parent::Root => (8, end - pos),
                // symphonia gives a zero-size atom no data; the subtractions below would wrap.
                0 => return decode_error("isomp4: a nested atom has no size"),
                1 => (16, self.source.read_be_u64()?),
                size => (8, u64::from(size)),
            };
            if size < header {
                return decode_error("isomp4: an atom is smaller than its header");
            }
            if size > end - pos {
                // The audio data of a cut-off download; symphonia reads samples, not the atom.
                if parent == Parent::Root && &kind == b"mdat" {
                    return Ok(());
                }
                return decode_error("isomp4: an atom runs past its parent");
            }
            let data = pos + header;
            let atom_end = pos + size;
            self.atom(&kind, data, atom_end, parent, depth)?;
            pos = atom_end;
        }
        Ok(())
    }

    fn atom(
        &mut self,
        kind: &[u8; 4],
        data: u64,
        end: u64,
        parent: Parent,
        depth: usize,
    ) -> Result<()> {
        let len = end - data;
        let need = |min: u64| {
            if len < min {
                decode_error("isomp4: an atom is too short for its fields")
            } else {
                Ok(())
            }
        };
        match (parent, kind) {
            (Parent::Stsd, kind) if AUDIO_SAMPLE_ENTRIES.contains(&kind) => {
                if let Some(trak) = &mut self.trak {
                    trak.audio = true;
                }
                // Base and audio sample entry fields, then version 1's or 2's extensions.
                need(28)?;
                self.goto(data + 8)?;
                let fields = match self.source.read_be_u16()? {
                    1 => 28 + 16,
                    2 => 28 + 36,
                    _ => 28,
                };
                need(fields)?;
                self.children(data + fields, end, Parent::SampleEntry, depth + 1)
            }
            (Parent::Stsd, _) => Ok(()),
            (Parent::IlstItem, b"data") => need(8),
            (Parent::Ilst, b"----") => self.freeform(data, end, depth + 1),
            (Parent::IlstItem, b"mean" | b"name") => need(4),
            (Parent::IlstItem, _) => Ok(()),
            (Parent::Ilst, _) => self.children(data, end, Parent::IlstItem, depth + 1),
            (Parent::SampleEntry, b"esds") => {
                need(4)?;
                self.esds(data + 4, end)
            }
            (Parent::SampleEntry, b"wave") => {
                self.children(data, end, Parent::SampleEntry, depth + 1)
            }
            (_, b"meta") => {
                need(4)?;
                self.children(data + 4, end, Parent::Atom, depth + 1)
            }
            (_, b"ilst") => self.children(data, end, Parent::Ilst, depth + 1),
            (_, b"stsd") => {
                need(8)?;
                self.children(data + 8, end, Parent::Stsd, depth + 1)
            }
            (_, b"trak") => {
                self.trak = Some(TrakTiming::default());
                self.children(data, end, Parent::Atom, depth + 1)?;
                let trak = self.trak.take();
                if self.timing.audio.is_none() {
                    self.timing.audio = trak.filter(|trak| trak.audio);
                }
                Ok(())
            }
            (_, b"mvhd") => {
                self.timing.movie_timescale = self.timescale(data, len)?;
                Ok(())
            }
            (_, b"mdhd") => {
                let timescale = self.timescale(data, len)?;
                if let Some(trak) = &mut self.trak {
                    trak.timescale = timescale;
                }
                Ok(())
            }
            (_, b"tkhd") => self.tkhd(data, len),
            (_, b"elst") => self.elst(data, len),
            (_, kind) if CONTAINERS.contains(&kind) => {
                self.children(data, end, Parent::Atom, depth + 1)
            }
            (_, b"ftyp") => need(8),
            (_, b"hdlr") => need(24),
            (_, b"stts") => self.table(data, len, 8),
            (_, b"stsc") => self.table(data, len, 12),
            (_, b"stco") => self.table(data, len, 4),
            (_, b"co64") => self.table(data, len, 8),
            (_, b"stsz") => self.stsz(data, len),
            (_, b"trex") => {
                need(24)?;
                let size = self.u32_at(data + 16)?;
                self.sample_size(size)
            }
            (_, b"tfhd") => self.tfhd(data, len),
            (_, b"trun") => self.trun(data, len),
            _ => Ok(()),
        }
    }

    /// `mvhd` and `mdhd`: version and flags, two dates (32 or 64-bit), then the timescale.
    fn timescale(&mut self, data: u64, len: u64) -> Result<u32> {
        if len < 4 {
            return decode_error("isomp4: an atom is too short for its fields");
        }
        let at = if self.u32_at(data)? >> 24 == 1 {
            20
        } else {
            12
        };
        if len < at + 4 {
            return decode_error("isomp4: an atom is too short for its fields");
        }
        self.u32_at(data + at)
    }

    /// `tkhd`: version and flags, two dates (32 or 64-bit), then the track id.
    fn tkhd(&mut self, data: u64, len: u64) -> Result<()> {
        if len < 4 {
            return decode_error("isomp4: an atom is too short for its fields");
        }
        let at = if self.u32_at(data)? >> 24 == 1 {
            20
        } else {
            12
        };
        if len < at + 4 {
            return decode_error("isomp4: an atom is too short for its fields");
        }
        let id = self.u32_at(data + at)?;
        if let Some(trak) = &mut self.trak {
            trak.id = id;
        }
        Ok(())
    }

    /// `elst`: version and flags, a count, then entries of a duration and a media time (32
    /// or 64-bit) and a rate. An empty edit (media time -1) plays nothing and is skipped.
    fn elst(&mut self, data: u64, len: u64) -> Result<()> {
        if len < 8 {
            return decode_error("isomp4: a sample table is too short for its fields");
        }
        self.goto(data)?;
        let wide = self.source.read_be_u32()? >> 24 == 1;
        let count = u64::from(self.source.read_be_u32()?);
        let entry = if wide { 20 } else { 12 };
        if count * entry > len - 8 {
            return decode_error("isomp4: a sample table claims more entries than it holds");
        }
        let Some(trak) = &mut self.trak else {
            return Ok(());
        };
        for _ in 0..count {
            let (duration, media_time) = if wide {
                (
                    self.source.read_be_u64()?,
                    self.source.read_be_u64()?.cast_signed(),
                )
            } else {
                (
                    u64::from(self.source.read_be_u32()?),
                    i64::from(self.source.read_be_u32()?.cast_signed()),
                )
            };
            let rate = self.source.read_be_u32()?;
            let Ok(media_time) = u64::try_from(media_time) else {
                continue;
            };
            if trak.edit.is_some() || rate != 0x0001_0000 {
                trak.complex_edits = true;
            }
            trak.edit = Some((media_time, duration));
        }
        Ok(())
    }

    /// A freeform `ilst` item (`----`): `mean`, `name`, then `data`. Only `iTunSMPB` is
    /// read; the atoms are checked as any item's are.
    fn freeform(&mut self, mut pos: u64, end: u64, depth: usize) -> Result<()> {
        self.children(pos, end, Parent::IlstItem, depth)?;
        let mut smpb = false;
        while end - pos >= 8 {
            let size = u64::from(self.u32_at(pos)?);
            let kind = self.source.read_quad_bytes()?;
            if size < 8 || size > end - pos {
                return Ok(());
            }
            match &kind {
                b"name" if size >= 12 => {
                    self.goto(pos + 12)?;
                    let mut name = [0u8; 8];
                    smpb = size == 20
                        && self.source.read_buf_exact(&mut name).is_ok()
                        && &name == b"iTunSMPB";
                }
                b"data" if smpb && size > 16 => {
                    self.goto(pos + 16)?;
                    let len = (size - 16).min(MAX_SMPB_LEN) as usize;
                    let mut value = vec![0u8; len];
                    self.source.read_buf_exact(&mut value)?;
                    self.timing.smpb = parse_smpb(&value);
                }
                _ => {}
            }
            pos += size;
        }
        Ok(())
    }

    /// Version and flags, an entry count, then that many fixed-size entries.
    fn table(&mut self, data: u64, len: u64, entry: u64) -> Result<()> {
        if len < 8 {
            return decode_error("isomp4: a sample table is too short for its fields");
        }
        let count = u64::from(self.u32_at(data + 4)?);
        if count * entry > len - 8 {
            return decode_error("isomp4: a sample table claims more entries than it holds");
        }
        Ok(())
    }

    /// No sample can be larger than the file it is in.
    fn sample_size(&self, size: u32) -> Result<()> {
        if u64::from(size) > self.file_len {
            return decode_error("isomp4: a sample is larger than the file");
        }
        Ok(())
    }

    /// Version and flags, a constant sample size (or 0), a count, then the sizes if not
    /// constant.
    fn stsz(&mut self, data: u64, len: u64) -> Result<()> {
        if len < 12 {
            return decode_error("isomp4: a sample table is too short for its fields");
        }
        self.goto(data + 4)?;
        let constant = self.source.read_be_u32()?;
        let count = u64::from(self.source.read_be_u32()?);
        if constant != 0 {
            return self.sample_size(constant);
        }
        if count * 4 > len - 12 {
            return decode_error("isomp4: a sample table claims more entries than it holds");
        }
        for _ in 0..count {
            let size = self.source.read_be_u32()?;
            self.sample_size(size)?;
        }
        Ok(())
    }

    /// A fragment's defaults: the sample size is present with flag 0x10.
    fn tfhd(&mut self, data: u64, len: u64) -> Result<()> {
        if len < 8 {
            return decode_error("isomp4: an atom is too short for its fields");
        }
        let flags = self.u32_at(data)? & 0x00ff_ffff;
        if flags & 0x10 == 0 {
            return Ok(());
        }
        let mut offset = 8;
        for (flag, bytes) in [(0x1, 8), (0x2, 4), (0x8, 4)] {
            if flags & flag != 0 {
                offset += bytes;
            }
        }
        if len < offset + 4 {
            return decode_error("isomp4: an atom is too short for its fields");
        }
        let size = self.u32_at(data + offset)?;
        self.sample_size(size)
    }

    /// A fragment's samples: optional fields by flag, then per-sample fields by flag.
    fn trun(&mut self, data: u64, len: u64) -> Result<()> {
        if len < 8 {
            return decode_error("isomp4: an atom is too short for its fields");
        }
        self.goto(data)?;
        let flags = self.source.read_be_u32()? & 0x00ff_ffff;
        let count = u64::from(self.source.read_be_u32()?);
        let mut offset = 8;
        if flags & 0x1 != 0 {
            offset += 4;
        }
        if flags & 0x4 != 0 {
            offset += 4;
        }
        let per_sample: u64 = [0x100, 0x200, 0x400, 0x800]
            .into_iter()
            .filter(|flag| flags & flag != 0)
            .count() as u64
            * 4;
        if len < offset || count * per_sample > len - offset {
            return decode_error("isomp4: a track run claims more samples than it holds");
        }
        if flags & 0x200 == 0 {
            return Ok(());
        }
        // The sample size follows the duration, when that is present.
        let size_at = if flags & 0x100 != 0 { 4 } else { 0 };
        for index in 0..count {
            let size = self.u32_at(data + offset + index * per_sample + size_at)?;
            self.sample_size(size)?;
        }
        Ok(())
    }

    /// The elementary stream descriptor and the descriptors nested in it, as symphonia
    /// reads them: each one's length must fit in what holds it.
    fn esds(&mut self, start: u64, end: u64) -> Result<()> {
        const ES: u8 = 0x03;
        const DECODER_CONFIG: u8 = 0x04;
        self.goto(start)?;
        while end - self.source.pos() > 2 {
            let (tag, len) = self.descriptor(end)?;
            let body = self.source.pos();
            if tag == ES {
                if len < 3 {
                    return decode_error("isomp4: an ES descriptor is too short");
                }
                self.source.ignore_bytes(2)?;
                let flags = self.source.read_u8()?;
                if flags & 0x80 != 0 {
                    self.source.ignore_bytes(2)?;
                }
                if flags & 0x40 != 0 {
                    let url = self.source.read_u8()?;
                    self.source.ignore_bytes(u64::from(url))?;
                }
                if flags & 0x20 != 0 {
                    self.source.ignore_bytes(2)?;
                }
                // symphonia scopes the nested descriptors to `len - 3` from here.
                let nested_end = self.source.pos() + u64::from(len) - 3;
                if nested_end > end {
                    return decode_error("isomp4: an ES descriptor runs past its atom");
                }
                while nested_end - self.source.pos() > 2 {
                    let (tag, len) = self.descriptor(nested_end)?;
                    let nested = self.source.pos();
                    if tag == DECODER_CONFIG {
                        if len < 13 {
                            return decode_error("isomp4: a decoder config is too short");
                        }
                        let config_end = nested + u64::from(len);
                        self.goto(nested + 13)?;
                        while config_end - self.source.pos() > 2 {
                            let (_, len) = self.descriptor(config_end)?;
                            self.source.ignore_bytes(u64::from(len))?;
                        }
                    }
                    self.goto(nested + u64::from(len))?;
                }
            }
            self.goto(body + u64::from(len))?;
        }
        Ok(())
    }

    /// A descriptor's tag and length (up to four 7-bit bytes); the length must fit before
    /// `end`.
    fn descriptor(&mut self, end: u64) -> Result<(u8, u32)> {
        let tag = self.source.read_u8()?;
        let mut len = 0u32;
        for _ in 0..4 {
            let byte = self.source.read_u8()?;
            len = (len << 7) | u32::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                break;
            }
        }
        if self.source.pos() > end || u64::from(len) > end - self.source.pos() {
            return decode_error("isomp4: a descriptor runs past its atom");
        }
        Ok((tag, len))
    }
}

/// symphonia's isomp4 reader behind [`scan_mp4`], with the audio track's timestamps
/// shifted by the encoder's priming so frame 0 is the first real one, and each packet
/// marked with the frames to trim from its start and end.
pub(crate) struct Mp4Reader<'s> {
    inner: IsoMp4Reader<'s>,
    /// The inner reader's tracks, the trimmed one with its delay, padding and length.
    tracks: Vec<Track>,
    trim: Option<Trim>,
}

impl Scoreable for Mp4Reader<'_> {
    fn score(source: ScopedStream<&mut MediaSourceStream<'_>>) -> Result<Score> {
        IsoMp4Reader::score(source)
    }
}

impl ProbeableFormat<'_> for Mp4Reader<'_> {
    fn try_probe_new(
        mut source: MediaSourceStream<'_>,
        options: FormatOptions,
    ) -> Result<Box<dyn FormatReader + '_>> {
        let timing = check(&mut source)?;
        let inner = IsoMp4Reader::try_new(source, options)?;
        Ok(Box::new(Mp4Reader::new(inner, &timing)))
    }

    fn probe_data() -> &'static [ProbeFormatData] {
        <IsoMp4Reader<'_> as ProbeableFormat<'_>>::probe_data()
    }
}

impl<'s> Mp4Reader<'s> {
    /// `inner` with the audio track's delay, padding and length set from `timing`.
    fn new(inner: IsoMp4Reader<'s>, timing: &Timing) -> Self {
        let sample_rate = |id: u32| {
            inner
                .tracks()
                .iter()
                .find(|track| track.id == id)
                .and_then(|track| match &track.codec_params {
                    Some(CodecParameters::Audio(params)) => params.sample_rate,
                    _ => None,
                })
        };
        let trim = timing.trim(sample_rate);
        let mut tracks = inner.tracks().to_vec();
        if let Some(trim) = trim
            && let Some(track) = tracks.iter_mut().find(|track| track.id == trim.track_id)
        {
            // An edit list can start past the end of the track: nothing is left then.
            let after_priming = track
                .duration
                .map(|duration| duration.get().saturating_sub(trim.priming));
            let frames = match (trim.frames, after_priming) {
                (Some(frames), Some(available)) => Some(frames.min(available)),
                (frames, available) => frames.or(available),
            };
            track.delay = u32::try_from(trim.priming).ok();
            if let (Some(frames), Some(available)) = (frames, after_priming) {
                track.padding = u32::try_from(available - frames).ok();
            }
            track.num_frames = frames;
            track.duration = frames.map(Duration::new);
        }
        Mp4Reader {
            inner,
            tracks,
            trim,
        }
    }

    /// The trimmed track's length, as the packets are cut to it.
    fn trimmed_frames(&self, trim: Trim) -> Option<u64> {
        self.tracks
            .iter()
            .find(|track| track.id == trim.track_id)
            .and_then(|track| track.num_frames)
    }

    /// `packet` with its timestamp shifted by the priming and its trims marked.
    fn trimmed(&self, mut packet: Packet) -> Packet {
        let Some(trim) = self.trim.filter(|trim| trim.track_id == packet.track_id) else {
            return packet;
        };
        let block = packet.block_dur().get();
        let pts = packet.pts.saturating_sub(Duration::new(trim.priming));
        let start = pts.get();
        // Frames before 0 are priming; frames from the track's length on are padding.
        let trim_start = u64::try_from(start.saturating_neg())
            .unwrap_or(0)
            .min(block);
        let trim_end = self.trimmed_frames(trim).map_or(0, |frames| {
            let end = start.saturating_add_unsigned(block);
            u64::try_from(end.saturating_sub_unsigned(frames))
                .unwrap_or(0)
                .min(block - trim_start)
        });
        packet.pts = pts;
        packet.trim_start = Duration::new(trim_start);
        packet.trim_end = Duration::new(trim_end);
        packet.dur = Duration::new(block - trim_start - trim_end);
        packet
    }
}

/// Runs the walk and the trim arithmetic over `bytes` with no panic guard, so a bug in
/// them fails a test or a fuzz run instead of reading as a damaged file. symphonia's own
/// reader stays guarded: its panics are not what this looks for.
pub(crate) fn read_unguarded(bytes: Vec<u8>) {
    /// Packets read: enough to reach the padding of a short file.
    const MAX_PACKETS: usize = 256;
    let is_mp4 = bytes.get(4..8) == Some(b"ftyp");
    let mut source =
        MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes)), Default::default());
    if !is_mp4 {
        // Not a file the probe would hand over; the walk must still hold up.
        let _ = check(&mut source);
        return;
    }
    // The probe leaves the stream at the marker, after the atom's size.
    if source.ignore_bytes(4).is_err() {
        return;
    }
    let Ok(timing) = check(&mut source) else {
        return;
    };
    let opened = crate::load::guard_decoder("mp4", || {
        IsoMp4Reader::try_new(source, FormatOptions::default()).map_err(Into::into)
    });
    let Ok(inner) = opened else {
        return;
    };
    let mut reader = Mp4Reader::new(inner, &timing);
    for _ in 0..MAX_PACKETS {
        let next =
            crate::load::guard_decoder("mp4", || reader.inner.next_packet().map_err(Into::into));
        let Ok(Some(packet)) = next else {
            return;
        };
        let packet = reader.trimmed(packet);
        assert!(packet.trim_start.get() + packet.trim_end.get() <= packet.block_dur().get());
    }
}

impl FormatReader for Mp4Reader<'_> {
    fn format_info(&self) -> &FormatInfo {
        self.inner.format_info()
    }

    fn media_info(&self) -> &MediaInfo {
        self.inner.media_info()
    }

    fn attachments(&self) -> &[Attachment] {
        self.inner.attachments()
    }

    fn chapters(&self) -> Option<&ChapterGroup> {
        self.inner.chapters()
    }

    fn metadata(&mut self) -> Metadata<'_> {
        self.inner.metadata()
    }

    fn seek(&mut self, mode: SeekMode, to: SeekTo) -> Result<SeekedTo> {
        let Some(trim) = self.trim else {
            return self.inner.seek(mode, to);
        };
        let (ts, track_id) = match to {
            SeekTo::Timestamp { ts, track_id } => (ts, track_id),
            SeekTo::Time { time, track_id } => {
                let track_id = track_id.unwrap_or(trim.track_id);
                let ts = self
                    .tracks
                    .iter()
                    .find(|track| track.id == track_id)
                    .and_then(|track| track.time_base)
                    .and_then(|base| base.calc_timestamp(time))
                    .ok_or(Error::SeekError(SeekErrorKind::Unseekable))?;
                (ts, track_id)
            }
        };
        if track_id != trim.track_id {
            return self.inner.seek(mode, SeekTo::Timestamp { ts, track_id });
        }
        let priming = Duration::new(trim.priming);
        let shifted = ts
            .checked_add(priming)
            .ok_or(Error::SeekError(SeekErrorKind::OutOfRange))?;
        let seeked = self.inner.seek(
            mode,
            SeekTo::Timestamp {
                ts: shifted,
                track_id,
            },
        )?;
        Ok(SeekedTo {
            track_id,
            required_ts: seeked.required_ts.saturating_sub(priming),
            actual_ts: seeked.actual_ts.saturating_sub(priming),
        })
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        Ok(self.inner.next_packet()?.map(|packet| self.trimmed(packet)))
    }

    fn into_inner<'a>(self: Box<Self>) -> MediaSourceStream<'a>
    where
        Self: 'a,
    {
        Box::new(self.inner).into_inner()
    }
}
