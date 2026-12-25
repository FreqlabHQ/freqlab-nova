//! Writing WAV files. Not real-time safe (file I/O): call it from a task or the UI side,
//! never from `process`.

use std::io::Write;
use std::path::Path;

use crate::error::{AudioIoError, InFile};
use crate::output::replace_file;
use crate::{AudioFile, MAX_CHANNELS, SAMPLE_RATES};

/// The sample format [`write_wav`] writes (also used by [`crate::write_aiff`] and
/// [`crate::write_caf`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WavFormat {
    /// 8-bit integer (unsigned in WAV, signed in AIFF and CAF).
    Pcm8,
    /// 16-bit integer. With `dither`, TPDF dither of ±1 LSB is added before rounding,
    /// so quiet material fades into noise instead of distorting (use it for final
    /// 16-bit exports; leave it off for files that are processed further).
    Pcm16 {
        /// Add TPDF dither before rounding.
        dither: bool,
    },
    /// 24-bit integer.
    Pcm24,
    /// 32-bit integer.
    Pcm32,
    /// 32-bit float: lossless for `f32` audio, and keeps values beyond ±1.0.
    Float32,
    /// 64-bit float.
    Float64,
}

impl WavFormat {
    pub(crate) fn bytes(self) -> usize {
        match self {
            WavFormat::Pcm8 => 1,
            WavFormat::Pcm16 { .. } => 2,
            WavFormat::Pcm24 => 3,
            WavFormat::Pcm32 | WavFormat::Float32 => 4,
            WavFormat::Float64 => 8,
        }
    }

    pub(crate) fn is_float(self) -> bool {
        matches!(self, WavFormat::Float32 | WavFormat::Float64)
    }
}

/// Whether a WAV is written as RIFF or RF64 (EBU Tech 3306: a `ds64` chunk with 64-bit
/// sizes, for files past the 4 GiB RIFF limit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum WavContainer {
    /// RIFF, switching to RF64 only when the file passes 4 GiB.
    #[default]
    Auto,
    /// RF64 whatever the size (for tools that want one container for every length).
    Rf64,
}

/// Writes `file` as a WAV. Integer formats clip at ±1.0; NaN is written as silence. If
/// the channels' lengths differ, all are cut to the shortest ([`AudioFile::frames`]).
/// Files with more than two channels or integer samples over 16 bits use
/// `WAVE_FORMAT_EXTENSIBLE`; files past 4 GiB are written as RF64.
///
/// The file is written beside `path` and renamed over it when it is complete: a failed
/// write leaves a file already at `path` as it was.
///
/// # Errors
///
/// No channels, more than [`MAX_CHANNELS`], a rate outside [`SAMPLE_RATES`], or an I/O
/// failure.
pub fn write_wav(
    path: impl AsRef<Path>,
    file: &AudioFile,
    format: WavFormat,
) -> Result<(), AudioIoError> {
    write_wav_with(path, file, format, &crate::Metadata::default())
}

/// [`write_wav`] with metadata: loops, root key and tuning (`smpl`), key and velocity
/// ranges (`inst`, when [`crate::Metadata::instrument`] is set), cue points, regions,
/// labels and notes (`cue `, `LIST`/`adtl`), text tags (`LIST`/`INFO`), tempo (`acid`),
/// Broadcast WAV (`bext`), `iXML`, `axml` and the speaker mask. [`crate::read_metadata`]
/// reads them back.
///
/// # Errors
///
/// As [`write_wav`].
pub fn write_wav_with(
    path: impl AsRef<Path>,
    file: &AudioFile,
    format: WavFormat,
    metadata: &crate::Metadata,
) -> Result<(), AudioIoError> {
    write_wav_as(path, file, format, metadata, WavContainer::Auto)
}

/// [`write_wav_with`], choosing the container.
///
/// # Errors
///
/// As [`write_wav`].
pub fn write_wav_as(
    path: impl AsRef<Path>,
    file: &AudioFile,
    format: WavFormat,
    metadata: &crate::Metadata,
    container: WavContainer,
) -> Result<(), AudioIoError> {
    let path = path.as_ref();
    let channels = file.channels.len();
    check(channels, file.sample_rate).in_file(path.display())?;
    let frames = file.frames();
    let (before, after) = crate::metadata::wav_chunks(metadata, file.sample_rate);
    let header = wav_header(&Header {
        channels,
        sample_rate: file.sample_rate,
        format,
        frames: frames as u64,
        before: &before,
        after_len: after.len() as u64,
        mask: metadata.channel_mask,
        force_rf64: container == WavContainer::Rf64,
        reserve_ds64: false,
    });
    let pad = (frames as u64 * (channels * format.bytes()) as u64) % 2;

    replace_file(path, |out| {
        out.write_all(&header)?;
        write_samples(
            out,
            &file.channels,
            frames,
            format,
            false,
            &mut Tpdf::default(),
            false,
        )?;
        if pad == 1 {
            out.write_all(&[0])?;
        }
        out.write_all(&after)
    })
    .in_file(path.display())
}

/// The channel count and rate a writer accepts.
pub(crate) fn check(channels: usize, sample_rate: u32) -> Result<(), AudioIoError> {
    if channels == 0 || channels > MAX_CHANNELS {
        return Err(AudioIoError::unsupported(format!(
            "can't write {channels} channels"
        )));
    }
    if !SAMPLE_RATES.contains(&sample_rate) {
        return Err(AudioIoError::unsupported(format!(
            "can't write a rate of {sample_rate} Hz"
        )));
    }
    Ok(())
}

/// What a WAV header describes.
pub(crate) struct Header<'a> {
    pub(crate) channels: usize,
    pub(crate) sample_rate: u32,
    pub(crate) format: WavFormat,
    pub(crate) frames: u64,
    /// Metadata chunks before `data`, and the length of those after it (both from
    /// `metadata::wav_chunks`).
    pub(crate) before: &'a [u8],
    pub(crate) after_len: u64,
    pub(crate) mask: Option<u32>,
    /// RF64 even when the file fits in RIFF.
    pub(crate) force_rf64: bool,
    /// A RIFF header keeps a `JUNK` chunk where `ds64` would go, so the header is the
    /// same length either way and a writer can turn into RF64 when it finishes.
    pub(crate) reserve_ds64: bool,
}

/// Bytes of a `ds64` chunk (header and body) without a table.
const DS64: u64 = 8 + 28;

/// The WAV header for `header.frames` frames, up to the `data` chunk's size: everything
/// before the samples. RIFF while the file fits in 32-bit sizes, RF64 past them.
pub(crate) fn wav_header(header: &Header) -> Vec<u8> {
    let Header {
        channels,
        sample_rate,
        format,
        frames,
        before,
        after_len,
        ..
    } = *header;
    let bytes = format.bytes();
    let data_size = frames * channels as u64 * bytes as u64;
    let bits = (bytes * 8) as u16;
    let float = format.is_float();
    let default_mask: u32 = if channels < 32 {
        (1 << channels) - 1
    } else {
        0
    };
    let mask = header
        .mask
        .filter(|mask| mask.count_ones() as usize == channels)
        .unwrap_or(default_mask);
    let extensible = channels > 2 || (!float && bits > 16) || mask != default_mask;
    let fmt_size: u32 = if extensible { 40 } else { 16 };
    let fact = if float { 12 } else { 0 };
    let pad = data_size % 2;
    let riff_size_without_ds64 =
        4 + (8 + fmt_size as u64) + fact + before.len() as u64 + 8 + data_size + pad + after_len;
    let rf64 = header.force_rf64 || riff_size_without_ds64 + DS64 > u64::from(u32::MAX);
    let with_ds64 = rf64 || header.reserve_ds64;
    let riff_size = riff_size_without_ds64 + if with_ds64 { DS64 } else { 0 };

    let mut out = Vec::with_capacity(120);
    out.extend_from_slice(if rf64 { b"RF64" } else { b"RIFF" });
    let size32 = |size: u64| if rf64 { u32::MAX } else { size as u32 };
    out.extend_from_slice(&size32(riff_size).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    if with_ds64 {
        out.extend_from_slice(if rf64 { b"ds64" } else { b"JUNK" });
        out.extend_from_slice(&28u32.to_le_bytes());
        let mut ds64 = [0u8; 28];
        if rf64 {
            ds64[..8].copy_from_slice(&riff_size.to_le_bytes());
            ds64[8..16].copy_from_slice(&data_size.to_le_bytes());
            ds64[16..24].copy_from_slice(&frames.to_le_bytes());
        }
        out.extend_from_slice(&ds64);
    }
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&fmt_size.to_le_bytes());
    let tag: u16 = match (extensible, float) {
        (true, _) => 0xfffe,
        (false, true) => 3,
        (false, false) => 1,
    };
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&(channels as u16).to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    let block_align = (channels * bytes) as u32;
    out.extend_from_slice(&(sample_rate * block_align).to_le_bytes());
    out.extend_from_slice(&(block_align as u16).to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    if extensible {
        out.extend_from_slice(&22_u16.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(&mask.to_le_bytes());
        // KSDATAFORMAT_SUBTYPE_PCM / _IEEE_FLOAT.
        out.extend_from_slice(&[
            if float { 3 } else { 1 },
            0x00,
            0x00,
            0x00,
            0x00,
            0x00,
            0x10,
            0x00,
            0x80,
            0x00,
            0x00,
            0xaa,
            0x00,
            0x38,
            0x9b,
            0x71,
        ]);
    }
    if float {
        out.extend_from_slice(b"fact");
        out.extend_from_slice(&4_u32.to_le_bytes());
        out.extend_from_slice(&(frames.min(u32::MAX as u64) as u32).to_le_bytes());
    }
    out.extend_from_slice(before);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&size32(data_size).to_le_bytes());
    out
}

/// The interleaved samples in `format`, little-endian (WAV) or big-endian (AIFF). Integer
/// formats clip at ±1.0; NaN is written as silence. `dither_all` adds TPDF dither to
/// every integer depth (`Pcm16 { dither: true }` has it either way).
pub(crate) fn write_samples<C: AsRef<[f32]>>(
    out: &mut impl Write,
    channels: &[C],
    frames: usize,
    format: WavFormat,
    big_endian: bool,
    dither: &mut Tpdf,
    dither_all: bool,
) -> std::io::Result<()> {
    let mut frame = Vec::with_capacity(channels.len() * format.bytes());
    for n in 0..frames {
        frame.clear();
        for channel in channels {
            let sample = channel.as_ref()[n];
            let sample = if sample.is_nan() { 0.0 } else { sample };
            let start = frame.len();
            match format {
                WavFormat::Pcm8 => {
                    let value = quantize(sample, 8, dither_all.then_some(&mut *dither));
                    // WAV is unsigned, AIFF and CAF (big-endian here) signed.
                    let byte = if big_endian {
                        value as i8 as u8
                    } else {
                        (value + 128) as u8
                    };
                    frame.push(byte);
                }
                WavFormat::Pcm16 { dither: on } => {
                    let value =
                        quantize(sample, 16, (on || dither_all).then_some(&mut *dither)) as i16;
                    frame.extend_from_slice(&value.to_le_bytes());
                }
                WavFormat::Pcm24 => {
                    let value = quantize(sample, 24, dither_all.then_some(&mut *dither));
                    frame.extend_from_slice(&value.to_le_bytes()[..3]);
                }
                WavFormat::Pcm32 => {
                    let value = quantize(sample, 32, dither_all.then_some(&mut *dither));
                    frame.extend_from_slice(&value.to_le_bytes());
                }
                WavFormat::Float32 => frame.extend_from_slice(&sample.to_le_bytes()),
                WavFormat::Float64 => frame.extend_from_slice(&f64::from(sample).to_le_bytes()),
            }
            if big_endian {
                frame[start..].reverse();
            }
        }
        out.write_all(&frame)?;
    }
    Ok(())
}

/// `sample` as a `bits`-bit integer: clipped at ±1.0, NaN as silence, with TPDF dither
/// when given.
pub(crate) fn quantize(sample: f32, bits: u32, dither: Option<&mut Tpdf>) -> i32 {
    let sample = if sample.is_nan() { 0.0 } else { sample as f64 };
    let full = (1_i64 << (bits - 1)) as f64;
    let noise = dither.map_or(0.0, Tpdf::next);
    (sample * full + noise).round().clamp(-full, full - 1.0) as i32
}

/// Triangular dither, ±1 LSB: the sum of two uniform values (xorshift32).
pub(crate) struct Tpdf(u32);

impl Default for Tpdf {
    fn default() -> Self {
        Self(0x9e37_79b9)
    }
}

impl Tpdf {
    /// 0 ..< 1.
    fn uniform(&mut self) -> f64 {
        const STATES: f64 = (1u64 << 32) as f64;
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        f64::from(self.0) / STATES
    }

    fn next(&mut self) -> f64 {
        self.uniform() + self.uniform() - 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_turn_into_rf64_past_4_gib() {
        let header = |frames: u64, reserve_ds64: bool, force_rf64: bool| {
            wav_header(&Header {
                channels: 2,
                sample_rate: 48_000,
                format: WavFormat::Pcm24,
                frames,
                before: &[],
                after_len: 0,
                mask: None,
                force_rf64,
                reserve_ds64,
            })
        };
        let small = header(1_000, false, false);
        assert_eq!(&small[..4], b"RIFF");
        assert_eq!(&small[12..16], b"fmt ");
        let reserved = header(1_000, true, false);
        assert_eq!(&reserved[12..16], b"JUNK");
        assert_eq!(reserved.len(), small.len() + 36);
        // 6 bytes a frame: one frame more than 4 GiB holds.
        let frames = u64::from(u32::MAX) / 6 + 1;
        for big in [header(frames, true, false), header(frames, false, false)] {
            assert_eq!(big.len(), reserved.len());
            assert_eq!(&big[..4], b"RF64");
            assert_eq!(big[4..8], [0xff; 4]);
            assert_eq!(&big[12..20], b"ds64\x1c\0\0\0");
            let u64_at = |at: usize| u64::from_le_bytes(big[at..at + 8].try_into().unwrap());
            assert_eq!(u64_at(28), frames * 6);
            assert_eq!(u64_at(36), frames);
            assert_eq!(u64_at(20), big.len() as u64 - 8 + frames * 6);
            assert_eq!(big[big.len() - 4..], [0xff; 4]);
        }
        let forced = header(1_000, false, true);
        assert_eq!(&forced[..4], b"RF64");
        assert_eq!(forced.len(), reserved.len());
    }
}
