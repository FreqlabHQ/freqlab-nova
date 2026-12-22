//! [`MappedReader`]: random access to an uncompressed WAV or AIFF through a memory map.

use crate::error::{AudioIoError, InFile};
use std::fs::File;
use std::path::Path;

use crate::metadata::{Chunk, u16be, u16le, u32be, u32le, u64le, walk};
use crate::{MAX_CHANNELS, SAMPLE_RATES};

/// How the samples are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    /// Signed (or, for 8-bit WAV, unsigned) integers of `bytes` bytes.
    Int {
        bytes: usize,
        unsigned: bool,
    },
    Float32,
    Float64,
}

/// An uncompressed WAV (RIFF, RF64, BW64; 8/16/24/32-bit integer, 32/64-bit float,
/// `WAVE_FORMAT_EXTENSIBLE`) or AIFF/AIFF-C (8/16/24/32-bit integer, `sowt`
/// little-endian, `fl32`, `fl64`) read straight from a memory map: any frame, any
/// channel, from any thread at once (`&self`), with no decoder state and no copy of the
/// file in memory. For random access into large files (waveform editors, samplers that
/// jump around, convolution IRs read in pieces).
///
/// Reading is real-time safe in the sense that it doesn't lock or allocate, but the
/// first touch of a page reads the disk; [`touch`](Self::touch) a range ahead of time
/// to fault it in. The header is checked when opening; the data range is cut to what the
/// file holds.
///
/// The file must not be truncated by another program while it is mapped: reading a
/// page that no longer exists stops the process (SIGBUS).
pub struct MappedReader {
    map: memmap2::Mmap,
    /// Where the samples start, and how many bytes of them there are.
    data: std::ops::Range<usize>,
    channels: usize,
    sample_rate: u32,
    encoding: Encoding,
    big_endian: bool,
    frames: u64,
}

impl std::fmt::Debug for MappedReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MappedReader")
            .field("channels", &self.channels)
            .field("sample_rate", &self.sample_rate)
            .field("frames", &self.frames)
            .field("encoding", &self.encoding)
            .finish()
    }
}

/// What a header says.
struct Layout {
    data: std::ops::Range<usize>,
    channels: usize,
    sample_rate: u32,
    encoding: Encoding,
    big_endian: bool,
}

impl MappedReader {
    /// Maps `path` and reads its header.
    ///
    /// # Errors
    ///
    /// The file couldn't be opened or mapped; it isn't uncompressed WAV or AIFF; its
    /// header is damaged; or its rate is outside [`SAMPLE_RATES`] or its channel count
    /// outside 1 to [`MAX_CHANNELS`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self, AudioIoError> {
        let path = path.as_ref();
        let file = File::open(path).in_file(path.display())?;
        // SAFETY: the map is only read. Another process truncating the file while it is
        // mapped would make reads fault (documented on the type); nothing here writes
        // through or relies on the contents beyond bounds-checked reads.
        let map = unsafe { memmap2::Mmap::map(&file) }.in_file(path.display())?;
        let layout = parse(&map).in_file(path.display())?;
        let frame_bytes = layout.channels * bytes_of(layout.encoding);
        Ok(Self {
            frames: (layout.data.len() / frame_bytes) as u64,
            data: layout.data,
            channels: layout.channels,
            sample_rate: layout.sample_rate,
            encoding: layout.encoding,
            big_endian: layout.big_endian,
            map,
        })
    }

    /// Channels in the file.
    pub fn channel_count(&self) -> usize {
        self.channels
    }

    /// Sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Whole frames in the file's data.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Bits per stored sample: 8, 16, 24, 32 or 64.
    pub fn bits_per_sample(&self) -> u32 {
        bytes_of(self.encoding) as u32 * 8
    }

    /// The sample at `frame` of `channel` (0.0 outside the file).
    #[inline]
    pub fn sample(&self, channel: usize, frame: u64) -> f32 {
        if channel >= self.channels || frame >= self.frames {
            return 0.0;
        }
        let bytes = bytes_of(self.encoding);
        let at = self.data.start + (frame as usize * self.channels + channel) * bytes;
        self.map
            .get(at..at + bytes)
            .map_or(0.0, |raw| self.decode(raw))
    }

    /// Reads `out`'s length of frames from `start` (one buffer per channel, as many
    /// frames as the shortest holds) and returns how many came from the file; the rest,
    /// and buffers past the file's channels, are silence.
    pub fn read<C: AsMut<[f32]>>(&self, start: u64, out: &mut [C]) -> usize {
        let wanted = out
            .iter_mut()
            .map(|channel| channel.as_mut().len())
            .min()
            .unwrap_or(0);
        let available = self.frames.saturating_sub(start).min(wanted as u64) as usize;
        let bytes = bytes_of(self.encoding);
        let frame_bytes = self.channels * bytes;
        let first = self.data.start + start.min(self.frames) as usize * frame_bytes;
        let raw = &self.map[first..first + available * frame_bytes];
        for (c, channel) in out.iter_mut().enumerate() {
            let channel = channel.as_mut();
            if c < self.channels {
                for (value, frame) in channel[..available]
                    .iter_mut()
                    .zip(raw.chunks_exact(frame_bytes))
                {
                    *value = self.decode(&frame[c * bytes..(c + 1) * bytes]);
                }
                channel[available..wanted].fill(0.0);
            } else {
                channel[..wanted].fill(0.0);
            }
        }
        available
    }

    /// The lowest and highest sample of each channel over `frames` frames from `start`
    /// (`(0, 0)` where there are none).
    pub fn read_max_levels(&self, start: u64, frames: u64) -> Vec<(f32, f32)> {
        let end = start.saturating_add(frames).min(self.frames);
        (0..self.channels)
            .map(|channel| {
                let mut low = f32::INFINITY;
                let mut high = f32::NEG_INFINITY;
                for frame in start..end {
                    let value = self.sample(channel, frame);
                    low = low.min(value);
                    high = high.max(value);
                }
                if low > high { (0.0, 0.0) } else { (low, high) }
            })
            .collect()
    }

    /// Reads one byte of every page of frames `start..start + frames`, so later reads of
    /// them don't wait for the disk. Returns a value computed from them, only so the
    /// reads aren't optimised away.
    pub fn touch(&self, start: u64, frames: u64) -> u8 {
        let frame_bytes = (self.channels * bytes_of(self.encoding)) as u64;
        let from = self.data.start as u64 + start.min(self.frames) * frame_bytes;
        let to =
            self.data.start as u64 + start.saturating_add(frames).min(self.frames) * frame_bytes;
        let mut sum = 0u8;
        let mut at = from;
        while at < to {
            sum = sum.wrapping_add(self.map[at as usize]);
            at += 4096;
        }
        std::hint::black_box(sum)
    }

    #[inline]
    fn decode(&self, raw: &[u8]) -> f32 {
        let mut buffer = [0u8; 8];
        let bytes = &mut buffer[..raw.len()];
        bytes.copy_from_slice(raw);
        if self.big_endian {
            bytes.reverse();
        }
        match self.encoding {
            Encoding::Int { bytes: 1, unsigned } => {
                let value = if unsigned {
                    i32::from(buffer[0]) - 128
                } else {
                    i32::from(buffer[0] as i8)
                };
                value as f32 / 128.0
            }
            Encoding::Int { bytes: 2, .. } => {
                f32::from(i16::from_le_bytes([buffer[0], buffer[1]])) / 32_768.0
            }
            Encoding::Int { bytes: 3, .. } => {
                (i32::from_le_bytes([0, buffer[0], buffer[1], buffer[2]]) >> 8) as f32 / 8_388_608.0
            }
            Encoding::Int { .. } => {
                (f64::from(i32::from_le_bytes([
                    buffer[0], buffer[1], buffer[2], buffer[3],
                ])) / 2_147_483_648.0) as f32
            }
            Encoding::Float32 => {
                let value = f32::from_le_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]);
                if value.is_finite() { value } else { 0.0 }
            }
            Encoding::Float64 => {
                let value = f64::from_le_bytes(buffer) as f32;
                if value.is_finite() { value } else { 0.0 }
            }
        }
    }
}

fn bytes_of(encoding: Encoding) -> usize {
    match encoding {
        Encoding::Int { bytes, .. } => bytes,
        Encoding::Float32 => 4,
        Encoding::Float64 => 8,
    }
}

/// The layout of a WAV or AIFF from its bytes. Every offset and size is checked; the
/// data range is cut to the file.
fn parse(bytes: &[u8]) -> Result<Layout, AudioIoError> {
    let kind = bytes
        .get(..4)
        .ok_or_else(|| AudioIoError::malformed("not a WAV or AIFF file"))?;
    let form = bytes
        .get(8..12)
        .ok_or_else(|| AudioIoError::malformed("not a WAV or AIFF file"))?;
    let layout = match (kind, form) {
        (b"RIFF" | b"RF64" | b"BW64", b"WAVE") => parse_wav(bytes)?,
        (b"FORM", b"AIFF" | b"AIFC") => parse_aiff(bytes, form == b"AIFC")?,
        _ => return Err(AudioIoError::malformed("not a WAV or AIFF file")),
    };
    if layout.channels == 0 || layout.channels > MAX_CHANNELS {
        return Err(AudioIoError::unsupported(format!(
            "{} channels",
            layout.channels
        )));
    }
    if !SAMPLE_RATES.contains(&layout.sample_rate) {
        return Err(AudioIoError::unsupported(format!(
            "a rate of {} Hz",
            layout.sample_rate
        )));
    }
    Ok(layout)
}

fn parse_wav(bytes: &[u8]) -> Result<Layout, AudioIoError> {
    let mut format = None;
    let mut data64 = None;
    let mut data = None;
    for Chunk { id, body, size } in walk(bytes, 12, false, None) {
        let chunk = &bytes[body.clone()];
        match &id {
            b"ds64" if chunk.len() >= 16 => data64 = Some(u64le(chunk, 8)),
            b"fmt " if chunk.len() >= 16 => format = Some(chunk),
            b"data" => {
                // RF64: the 32-bit size is 0xFFFFFFFF and the real one is in `ds64`.
                let len = match (size, data64) {
                    (0xffff_ffff, Some(real)) => usize::try_from(real).unwrap_or(usize::MAX),
                    _ => body.len(),
                };
                let end = body.start.saturating_add(len).min(bytes.len());
                data = Some(body.start..end);
                break;
            }
            _ => {}
        }
    }
    let format = format.ok_or_else(|| AudioIoError::malformed("no fmt chunk"))?;
    let data = data.ok_or_else(|| AudioIoError::malformed("no data chunk"))?;
    let mut tag = u16le(format, 0);
    let channels = usize::from(u16le(format, 2));
    let sample_rate = u32le(format, 4);
    let bits = u16le(format, 14);
    if tag == 0xfffe {
        // WAVE_FORMAT_EXTENSIBLE: the real tag starts the subformat GUID.
        tag = u16le(format, 24);
    }
    let encoding = match (tag, bits) {
        (1, 8) => Encoding::Int {
            bytes: 1,
            unsigned: true,
        },
        (1, 16) => Encoding::Int {
            bytes: 2,
            unsigned: false,
        },
        (1, 24) => Encoding::Int {
            bytes: 3,
            unsigned: false,
        },
        (1, 32) => Encoding::Int {
            bytes: 4,
            unsigned: false,
        },
        (3, 32) => Encoding::Float32,
        (3, 64) => Encoding::Float64,
        _ => {
            return Err(AudioIoError::unsupported(format!(
                "format {tag} at {bits} bits isn't uncompressed PCM"
            )));
        }
    };
    Ok(Layout {
        data,
        channels,
        sample_rate,
        encoding,
        big_endian: false,
    })
}

fn parse_aiff(bytes: &[u8], compressed: bool) -> Result<Layout, AudioIoError> {
    let mut comm = None;
    let mut data = None;
    for Chunk { id, body, .. } in walk(bytes, 12, true, None) {
        let chunk = &bytes[body.clone()];
        match &id {
            b"COMM" if chunk.len() >= 18 => comm = Some(chunk),
            b"SSND" if chunk.len() >= 8 => {
                let offset = u32be(chunk, 0) as usize;
                let start = body
                    .start
                    .saturating_add(8)
                    .saturating_add(offset)
                    .min(body.end);
                data = Some(start..body.end);
            }
            _ => {}
        }
    }
    let comm = comm.ok_or_else(|| AudioIoError::malformed("no COMM chunk"))?;
    let data = data.ok_or_else(|| AudioIoError::malformed("no SSND chunk"))?;
    let channels = usize::from(u16be(comm, 0));
    let bits = u16be(comm, 6);
    let sample_rate = extended_to_rate(&comm[8..18]);
    let compression = if compressed {
        comm.get(18..22)
            .ok_or_else(|| AudioIoError::malformed("AIFF-C COMM without a compression type"))?
    } else {
        b"NONE"
    };
    let (encoding, big_endian) = match (compression, bits) {
        (b"NONE" | b"twos", 8) => (
            Encoding::Int {
                bytes: 1,
                unsigned: false,
            },
            true,
        ),
        (b"NONE" | b"twos", 16) => (
            Encoding::Int {
                bytes: 2,
                unsigned: false,
            },
            true,
        ),
        (b"NONE" | b"twos", 24) => (
            Encoding::Int {
                bytes: 3,
                unsigned: false,
            },
            true,
        ),
        (b"NONE" | b"twos", 32) => (
            Encoding::Int {
                bytes: 4,
                unsigned: false,
            },
            true,
        ),
        (b"sowt", 16) => (
            Encoding::Int {
                bytes: 2,
                unsigned: false,
            },
            false,
        ),
        (b"sowt", 24) => (
            Encoding::Int {
                bytes: 3,
                unsigned: false,
            },
            false,
        ),
        (b"sowt", 32) => (
            Encoding::Int {
                bytes: 4,
                unsigned: false,
            },
            false,
        ),
        (b"fl32" | b"FL32", _) => (Encoding::Float32, true),
        (b"fl64" | b"FL64", _) => (Encoding::Float64, true),
        _ => {
            return Err(AudioIoError::unsupported(format!(
                "AIFF compression {} at {bits} bits isn't uncompressed PCM",
                String::from_utf8_lossy(compression)
            )));
        }
    };
    Ok(Layout {
        data,
        channels,
        sample_rate,
        encoding,
        big_endian,
    })
}

/// An 80-bit extended float (AIFF's sample rate) as a whole number of Hz; 0 for
/// anything out of range.
fn extended_to_rate(bytes: &[u8]) -> u32 {
    let exponent = i32::from(u16be(bytes, 0) & 0x7fff) - 16_383;
    let mantissa = u64::from(u32be(bytes, 2)) << 32 | u64::from(u32be(bytes, 6));
    if !(0..=31).contains(&exponent) || bytes[0] & 0x80 != 0 {
        return 0;
    }
    (mantissa >> (63 - exponent)) as u32
}
