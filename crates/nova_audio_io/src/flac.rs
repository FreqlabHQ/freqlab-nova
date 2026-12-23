//! Writing FLAC at 8, 16, 20, 24 or 32 bits and 1 to 8 channels, with compression levels
//! 0 to 8 like `flac -0` to `-8`. Not real-time safe.
//!
//! The stream is `fLaC`, STREAMINFO (block and frame size bounds, length and the MD5 of
//! the audio), a VORBIS_COMMENT block with [`Metadata::info`], then fixed-size frames;
//! the last frame holds what is left. 32-bit FLAC is FLAC 1.4's: libFLAC 1.4, FFmpeg and
//! symphonia 0.6 read it; older decoders, and Core Audio, refuse it.

mod encode;
mod lpc;

use crate::error::{AudioIoError, InFile};
use std::path::{Path, PathBuf};

use symphonia::core::checksum::Md5;
use symphonia::core::io::Monitor;

use crate::output::Output;
use crate::wav::{Tpdf, quantize};
use crate::{AudioFile, Metadata};

/// The highest rate STREAMINFO and frame headers hold.
const MAX_RATE: u32 = 655_350;
/// The most channels FLAC holds.
const MAX_CHANNELS: usize = 8;
/// STREAMINFO's total-samples field is 36 bits; longer streams write 0 (unknown).
const MAX_TOTAL_SAMPLES: u64 = (1 << 36) - 1;
/// Fixed-blocksize frames are numbered in 31 bits.
const MAX_FRAMES: u32 = 1 << 31;

/// The sample depth [`write_flac`] writes. FLAC stores integers: float audio is
/// quantized (clipped at ±1.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlacDepth {
    /// 8-bit.
    Bits8,
    /// 16-bit; `dither` adds TPDF dither before rounding, as `WavFormat::Pcm16` does.
    Bits16 {
        /// Add TPDF dither before rounding.
        dither: bool,
    },
    /// 20-bit.
    Bits20,
    /// 24-bit.
    Bits24,
    /// 32-bit (FLAC 1.4): `f32` samples from 2^-8 of full scale up are stored exactly,
    /// quieter ones to 2^-31 (24-bit rounds every sample to 2^-23). Not every decoder
    /// reads it (see the module notes).
    Bits32,
}

impl FlacDepth {
    fn bits(self) -> u32 {
        match self {
            Self::Bits8 => 8,
            Self::Bits16 { .. } => 16,
            Self::Bits20 => 20,
            Self::Bits24 => 24,
            Self::Bits32 => 32,
        }
    }

    fn dither(self) -> bool {
        matches!(self, Self::Bits16 { dither: true })
    }
}

/// How [`write_flac_with`] and [`FlacWriter::create_with`] encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlacOptions {
    /// 0 (fastest) to 8 (smallest), searching as `flac -0` to `-8` do:
    ///
    /// | Level | Predictors | Stereo decorrelation | Rice partition order |
    /// | --- | --- | --- | --- |
    /// | 0 | fixed | none | up to 3 |
    /// | 1 | fixed | estimated | up to 3 |
    /// | 2 | fixed | searched | up to 3 |
    /// | 3 | fixed, LPC up to order 6 | none | up to 4 |
    /// | 4 | fixed, LPC up to 8 | estimated | up to 4 |
    /// | 5 | fixed, LPC up to 8 | searched | up to 5 |
    /// | 6 | fixed, LPC up to 8, precisions searched | searched | up to 6 |
    /// | 7 | fixed, LPC up to 12, precisions searched | searched | up to 6 |
    /// | 8 | as 7, every LPC order and a second window | searched | up to 6 |
    ///
    /// Higher values count as 8. Every level decodes the same way; only the size and
    /// encoding time change.
    pub level: u8,
    /// Samples per frame, at least 16. 4096 suits most audio; 1152 and 4608 are the
    /// other common choices. Blocks above 4608 at 48 kHz or less (16384 above) leave
    /// FLAC's streamable subset, which some hardware players need.
    pub block_size: u16,
}

impl Default for FlacOptions {
    /// Level 5 (`flac`'s default) with 4096-sample blocks.
    fn default() -> Self {
        Self {
            level: 5,
            block_size: 4096,
        }
    }
}

/// Writes `file` as FLAC with [`FlacOptions::default`]. Channels of unequal length are
/// cut to the shortest.
///
/// # Errors
///
/// No channels or more than 8, a rate of 0 or above 655,350 Hz (what FLAC holds), tags
/// taking 16 MiB or more, or an I/O failure.
pub fn write_flac(
    path: impl AsRef<Path>,
    file: &AudioFile,
    depth: FlacDepth,
) -> Result<(), AudioIoError> {
    write_flac_with(
        path,
        file,
        depth,
        &Metadata::default(),
        FlacOptions::default(),
    )
}

/// [`write_flac`] with `metadata`'s text tags as Vorbis comments and `options`' level
/// and block size.
///
/// # Errors
///
/// As [`write_flac`], and a block size under 16.
pub fn write_flac_with(
    path: impl AsRef<Path>,
    file: &AudioFile,
    depth: FlacDepth,
    metadata: &Metadata,
    options: FlacOptions,
) -> Result<(), AudioIoError> {
    let path = path.as_ref();
    let channels = file.channels.len();
    let mut stream = Stream::new(channels, file.sample_rate, depth, metadata, options)
        .in_file(path.display())?;
    let frames = file.frames();
    let block = usize::from(options.block_size);
    let mut out = stream.header();
    let mut noise = Tpdf::default();
    let mut samples = vec![Vec::with_capacity(block); channels];
    let mut start = 0;
    while start < frames {
        let len = block.min(frames - start);
        for n in start..start + len {
            // Dither in interleaved order, as the other writers do.
            for (c, channel) in file.channels.iter().enumerate() {
                let dither = depth.dither().then_some(&mut noise);
                samples[c].push(quantize(channel[n], depth.bits(), dither));
            }
        }
        stream.encode(&samples, &mut out).in_file(path.display())?;
        samples.iter_mut().for_each(Vec::clear);
        start += len;
    }
    let header = stream.header();
    out[..header.len()].copy_from_slice(&header);
    nova_files::write_atomically(path, &out).in_file(path.display())
}

/// The encoder and what STREAMINFO says about the frames written so far.
struct Stream {
    encoder: encode::FrameEncoder,
    channels: usize,
    sample_rate: u32,
    bits: u32,
    block_size: u16,
    /// The VORBIS_COMMENT block's body.
    comments: Vec<u8>,
    md5: Md5,
    md5_bytes: Vec<u8>,
    /// The MD5 covers exactly the frames written. False once frames were taken back
    /// ([`rewind`](Self::rewind)): STREAMINFO then says the MD5 is unknown (all zeros).
    md5_known: bool,
    samples: u64,
    frames: u32,
    /// Smallest and largest frame in bytes (`u32::MAX` and 0 before the first).
    frame_bytes: (u32, u32),
}

impl Stream {
    fn new(
        channels: usize,
        sample_rate: u32,
        depth: FlacDepth,
        metadata: &Metadata,
        options: FlacOptions,
    ) -> Result<Self, AudioIoError> {
        if channels == 0 || channels > MAX_CHANNELS {
            return Err(AudioIoError::unsupported(format!(
                "FLAC can't hold {channels} channels"
            )));
        }
        if sample_rate == 0 || sample_rate > MAX_RATE {
            return Err(AudioIoError::unsupported(format!(
                "FLAC can't hold a rate of {sample_rate} Hz"
            )));
        }
        if options.block_size < 16 {
            return Err(AudioIoError::unsupported(format!(
                "FLAC blocks are 16 to 65,535 samples, not {}",
                options.block_size
            )));
        }
        let comments = crate::comments::comments_from(metadata);
        let comments = crate::comments::write_block("Nova", &comments);
        if comments.len() >= 1 << 24 {
            return Err(AudioIoError::unsupported(format!(
                "the tags take {} bytes; a FLAC metadata block holds under 16 MiB",
                comments.len()
            )));
        }
        let bits = depth.bits();
        Ok(Self {
            encoder: encode::FrameEncoder::new(
                bits,
                sample_rate,
                encode::Effort::level(options.level),
            ),
            channels,
            sample_rate,
            bits,
            block_size: options.block_size,
            comments,
            md5: Md5::default(),
            md5_bytes: Vec::new(),
            md5_known: true,
            samples: 0,
            frames: 0,
            frame_bytes: (u32::MAX, 0),
        })
    }

    /// Appends one frame of `channels` (each the same 1 to `block_size` samples) to `out`.
    fn encode(&mut self, channels: &[Vec<i32>], out: &mut Vec<u8>) -> Result<(), AudioIoError> {
        if self.frames == MAX_FRAMES {
            return Err(AudioIoError::unsupported(
                "the stream has more frames than FLAC can number",
            ));
        }
        let len = channels[0].len();
        let width = self.bits.div_ceil(8) as usize;
        self.md5_bytes.clear();
        for n in 0..len {
            for channel in channels {
                self.md5_bytes
                    .extend_from_slice(&channel[n].to_le_bytes()[..width]);
            }
        }
        self.md5.process_buf_bytes(&self.md5_bytes);

        let input: Vec<&[i32]> = channels.iter().map(Vec::as_slice).collect();
        let start = out.len();
        self.encoder.encode(self.frames, &input, out);
        // At most 65,535 samples of 8 channels at 32 bits: under 2^24 bytes.
        let size = (out.len() - start) as u32;
        self.frame_bytes = (self.frame_bytes.0.min(size), self.frame_bytes.1.max(size));
        self.frames += 1;
        self.samples += len as u64;
        Ok(())
    }

    /// `fLaC` and the metadata blocks for the frames encoded so far (always the same
    /// length).
    fn header(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + 4 + 34 + 4 + self.comments.len());
        out.extend_from_slice(b"fLaC");
        out.extend_from_slice(&[0, 0, 0, 34]);
        out.extend_from_slice(&self.block_size.to_be_bytes());
        out.extend_from_slice(&self.block_size.to_be_bytes());
        let (min_frame, max_frame) = match self.frame_bytes {
            (u32::MAX, _) => (0, 0),
            sizes => sizes,
        };
        out.extend_from_slice(&min_frame.to_be_bytes()[1..]);
        out.extend_from_slice(&max_frame.to_be_bytes()[1..]);
        let total = if self.samples > MAX_TOTAL_SAMPLES {
            0
        } else {
            self.samples
        };
        let packed = u64::from(self.sample_rate) << 44
            | (self.channels as u64 - 1) << 41
            | u64::from(self.bits - 1) << 36
            | total;
        out.extend_from_slice(&packed.to_be_bytes());
        out.extend_from_slice(&if self.md5_known {
            self.md5.md5()
        } else {
            [0; 16]
        });
        // VORBIS_COMMENT, the last block.
        out.push(0x80 | 4);
        out.extend_from_slice(&(self.comments.len() as u32).to_be_bytes()[1..]);
        out.extend_from_slice(&self.comments);
        out
    }
}

impl Stream {
    /// Forgets the frames after the first `samples` samples (whole blocks), which never
    /// reached the file.
    fn rewind(&mut self, samples: u64) {
        if samples != self.samples {
            self.samples = samples;
            self.frames = (samples / u64::from(self.block_size)) as u32;
            self.md5_known = false;
        }
    }
}

/// A FLAC written a block at a time (an [`crate::AudioWriter`]: recording, long
/// renders), with [`crate::Metadata::info`] as Vorbis comments. Samples are encoded in
/// fixed blocks as they arrive; STREAMINFO (length, frame sizes, MD5) is rewritten by
/// [`finish`](Self::finish), and by [`flush`](Self::flush) for everything up to the last
/// whole block. A writer dropped without `finish` completes the file the same way, with
/// any error lost. **Not real-time safe**: record through a [`crate::ThreadedWriter`].
///
/// When a write fails (a full disk), the file is cut back to the frames it holds whole
/// and STREAMINFO is rewritten for them, without an MD5.
pub struct FlacWriter {
    out: Output,
    path: PathBuf,
    stream: Stream,
    depth: FlacDepth,
    noise: Tpdf,
    /// Samples of each channel not yet a whole block.
    pending: Vec<Vec<i32>>,
    frames: u64,
    /// STREAMINFO has the final length: nothing is left for `Drop` to do.
    finished: bool,
}

impl std::fmt::Debug for FlacWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlacWriter")
            .field("path", &self.path)
            .field("channels", &self.stream.channels)
            .field("frames", &self.frames)
            .finish()
    }
}

impl FlacWriter {
    /// Creates `path` (replacing it) with [`FlacOptions::default`].
    ///
    /// # Errors
    ///
    /// As [`write_flac`], and a rate outside [`crate::SAMPLE_RATES`].
    pub fn create(
        path: impl AsRef<Path>,
        channels: usize,
        sample_rate: u32,
        depth: FlacDepth,
        metadata: &Metadata,
    ) -> Result<Self, AudioIoError> {
        Self::create_with(
            path,
            channels,
            sample_rate,
            depth,
            metadata,
            FlacOptions::default(),
        )
    }

    /// [`create`](Self::create) with `options`' level and block size.
    ///
    /// # Errors
    ///
    /// As [`create`](Self::create), and a block size under 16.
    pub fn create_with(
        path: impl AsRef<Path>,
        channels: usize,
        sample_rate: u32,
        depth: FlacDepth,
        metadata: &Metadata,
        options: FlacOptions,
    ) -> Result<Self, AudioIoError> {
        let path = path.as_ref();
        if !crate::SAMPLE_RATES.contains(&sample_rate) {
            return Err(AudioIoError::unsupported(format!(
                "FLAC can't hold a rate of {sample_rate} Hz"
            ))
            .in_file(path.display()));
        }
        let stream =
            Stream::new(channels, sample_rate, depth, metadata, options).in_file(path.display())?;
        let out = Output::create(path).in_file(path.display())?;
        Self::start(out, path, stream, depth)
    }

    /// Writes the first header to `out`.
    fn start(
        mut out: Output,
        path: &Path,
        stream: Stream,
        depth: FlacDepth,
    ) -> Result<Self, AudioIoError> {
        out.buffer().extend_from_slice(&stream.header());
        out.sync(0).in_file(path.display())?;
        let block = usize::from(stream.block_size);
        Ok(Self {
            out,
            path: path.to_path_buf(),
            depth,
            noise: Tpdf::default(),
            pending: vec![Vec::with_capacity(block); stream.channels],
            stream,
            frames: 0,
            finished: false,
        })
    }

    fn error(&self, error: impl Into<AudioIoError>) -> AudioIoError {
        error.into().in_file(self.path.display())
    }

    /// The error for a write that failed, after cutting the file back to the frames it
    /// holds whole. The samples of an unfinished block go with them.
    fn failed(&mut self, error: std::io::Error) -> AudioIoError {
        let samples = self.out.roll_back();
        self.stream.rewind(samples);
        self.pending.iter_mut().for_each(Vec::clear);
        self.frames = samples;
        self.error(error)
    }

    /// Encodes the pending samples as one frame and writes it.
    fn encode(&mut self) -> Result<(), AudioIoError> {
        self.stream
            .encode(&self.pending, self.out.buffer())
            .map_err(|e| self.error(e))?;
        self.pending.iter_mut().for_each(Vec::clear);
        self.out
            .commit(self.stream.samples)
            .map_err(|e| self.failed(e))
    }

    /// Appends the frames in `channels` (one slice per channel, as many frames as the
    /// shortest holds; missing channels are silent, extra ones ignored), clipped at ±1.0.
    ///
    /// # Errors
    ///
    /// An I/O failure writing a finished block (the file is cut back to the blocks it
    /// holds whole), or a stream past FLAC's 2^31 frame numbers.
    pub fn write<C: AsRef<[f32]>>(&mut self, channels: &[C]) -> Result<(), AudioIoError> {
        let frames = channels.iter().map(|c| c.as_ref().len()).min().unwrap_or(0);
        let block = usize::from(self.stream.block_size);
        let (bits, dither) = (self.depth.bits(), self.depth.dither());
        for n in 0..frames {
            for (c, pending) in self.pending.iter_mut().enumerate() {
                let sample = channels.get(c).map_or(0.0, |channel| channel.as_ref()[n]);
                pending.push(quantize(sample, bits, dither.then_some(&mut self.noise)));
            }
            if self.pending[0].len() == block {
                self.encode()?;
            }
        }
        self.frames += frames as u64;
        Ok(())
    }

    /// Rewrites STREAMINFO for the whole blocks encoded so far (the samples of an
    /// unfinished block come with the next block or `finish`) and hands the file to the
    /// operating system. STREAMINFO is rewritten even when the blocks didn't fit.
    ///
    /// # Errors
    ///
    /// An I/O failure writing the blocks or rewriting STREAMINFO.
    pub fn flush(&mut self) -> Result<(), AudioIoError> {
        let synced = self
            .out
            .sync(self.stream.samples)
            .map_err(|e| self.failed(e));
        let header = self.stream.header();
        let rewritten = self.out.rewrite_header(&header);
        synced.and(rewritten.map_err(|e| self.error(e)))
    }

    /// Encodes the last (short) block, writes the real length, frame sizes and MD5, and
    /// closes the file. Returns the frames written.
    ///
    /// # Errors
    ///
    /// As [`write`](Self::write) for the last block, and as [`flush`](Self::flush).
    pub fn finish(mut self) -> Result<u64, AudioIoError> {
        self.complete()
    }

    fn complete(&mut self) -> Result<u64, AudioIoError> {
        self.finished = true;
        let encoded = if self.pending[0].is_empty() {
            Ok(())
        } else {
            self.encode()
        };
        encoded.and(self.flush()).map(|()| self.frames)
    }
}

impl Drop for FlacWriter {
    fn drop(&mut self) {
        if !self.finished {
            // Nobody is left to tell; `finish` is how a caller learns of an error.
            let _ = self.complete();
        }
    }
}

impl crate::AudioWriter for FlacWriter {
    fn channel_count(&self) -> usize {
        self.stream.channels
    }
    fn sample_rate(&self) -> u32 {
        self.stream.sample_rate
    }
    fn frames(&self) -> u64 {
        self.frames
    }
    fn write_block(&mut self, channels: &[&[f32]]) -> Result<(), AudioIoError> {
        self.write(channels)
    }
    fn flush(&mut self) -> Result<(), AudioIoError> {
        FlacWriter::flush(self)
    }
    fn finish_boxed(self: Box<Self>) -> Result<u64, AudioIoError> {
        (*self).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use encode::Assignment;

    use crate::output::testing::FullDisk;

    /// `channels` encoded whole in memory; also returns each frame's length.
    fn encode(
        channels: &[Vec<i32>],
        depth: FlacDepth,
        options: FlacOptions,
        forced: Option<Assignment>,
    ) -> (Vec<u8>, Vec<usize>) {
        let mut stream =
            Stream::new(channels.len(), 48_000, depth, &Metadata::default(), options).unwrap();
        stream.encoder.forced = forced;
        let mut out = stream.header();
        let mut sizes = Vec::new();
        let block = usize::from(options.block_size);
        let mut start = 0;
        while start < channels[0].len() {
            let end = (start + block).min(channels[0].len());
            let frame: Vec<Vec<i32>> = channels.iter().map(|c| c[start..end].to_vec()).collect();
            let before = out.len();
            stream.encode(&frame, &mut out).unwrap();
            sizes.push(out.len() - before);
            start = end;
        }
        let header = stream.header();
        out[..header.len()].copy_from_slice(&header);
        (out, sizes)
    }

    /// The integers symphonia decodes (it returns them shifted to 32 bits).
    fn decoded_ints(bytes: Vec<u8>, bits: u32) -> Vec<Vec<i32>> {
        let (mut format, mut decoder) = symphonia_decoder(bytes, false);
        let mut channels: Vec<Vec<i32>> = Vec::new();
        while let Ok(Some(packet)) = format.next_packet() {
            let mut planes = Vec::new();
            decoder
                .decode(&packet)
                .unwrap()
                .copy_to_vecs_planar::<i32>(&mut planes);
            channels.resize(planes.len(), Vec::new());
            for (channel, plane) in channels.iter_mut().zip(planes) {
                channel.extend(plane.iter().map(|&s| s >> (32 - bits)));
            }
        }
        channels
    }

    fn symphonia_decoder(
        bytes: Vec<u8>,
        verify: bool,
    ) -> (
        Box<dyn symphonia::core::formats::FormatReader>,
        Box<dyn symphonia::core::codecs::audio::AudioDecoder>,
    ) {
        use symphonia::core::codecs::CodecParameters;
        use symphonia::core::codecs::audio::AudioDecoderOptions;
        use symphonia::core::formats::TrackType;
        use symphonia::core::formats::probe::Hint;
        use symphonia::core::io::MediaSourceStream;
        let source =
            MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes)), Default::default());
        let format = symphonia::default::get_probe()
            .probe(
                Hint::new().with_extension("flac"),
                source,
                Default::default(),
                Default::default(),
            )
            .unwrap();
        let track = format.default_track(TrackType::Audio).unwrap();
        let Some(CodecParameters::Audio(params)) = track.codec_params.clone() else {
            panic!("no audio track");
        };
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&params, &AudioDecoderOptions::default().verify(verify))
            .unwrap();
        (format, decoder)
    }

    /// Decodes with symphonia's MD5 check on, and says whether the MD5 matched.
    fn md5_matches(bytes: Vec<u8>) -> Option<bool> {
        let (mut format, mut decoder) = symphonia_decoder(bytes, true);
        while let Ok(Some(packet)) = format.next_packet() {
            decoder.decode(&packet).unwrap();
        }
        decoder.finalize().verify_ok
    }

    fn noise(seed: u64, len: usize, bits: u32) -> Vec<i32> {
        let mut state = seed | 1;
        let half = 1_i64 << (bits - 1);
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                ((state % (2 * half) as u64) as i64 - half) as i32
            })
            .collect()
    }

    /// The depths with side channels (32-bit has none).
    const DEPTHS: [FlacDepth; 4] = [
        FlacDepth::Bits8,
        FlacDepth::Bits16 { dither: false },
        FlacDepth::Bits20,
        FlacDepth::Bits24,
    ];

    #[test]
    fn every_stereo_decorrelation_round_trips_at_every_depth() {
        for depth in DEPTHS {
            let bits = depth.bits();
            let len = 3 * 4096 + 77;
            // Correlated (a shared part) and full-scale extremes, where side needs its
            // extra bit.
            let shared = noise(1, len, bits - 1);
            let left: Vec<i32> = shared
                .iter()
                .zip(noise(2, len, bits - 2))
                .map(|(a, b)| a + b / 2)
                .collect();
            let mut right: Vec<i32> = shared
                .iter()
                .zip(noise(3, len, bits - 2))
                .map(|(a, b)| a - b / 2)
                .collect();
            let max = (1 << (bits - 1)) - 1;
            for n in 0..64 {
                (right[n], right[n + 64]) = (-max - 1, max);
            }
            let input = vec![left, right];
            for assignment in [
                Assignment::Independent,
                Assignment::LeftSide,
                Assignment::SideRight,
                Assignment::MidSide,
            ] {
                let (bytes, _) = encode(&input, depth, FlacOptions::default(), Some(assignment));
                assert_eq!(
                    decoded_ints(bytes.clone(), bits),
                    input,
                    "{depth:?} {assignment:?}"
                );
                assert_eq!(md5_matches(bytes), Some(true), "{depth:?} {assignment:?}");
            }
        }
    }

    #[test]
    fn full_range_32_bit_samples_round_trip_without_side_channels() {
        // Every bit used, the extremes, a constant run and a ramp of quiet values, at
        // every level: symphonia returns exactly these integers, and the MD5 matches.
        let len = 2 * 4096 + 333;
        let mut left = noise(6, len, 32);
        left[..8].copy_from_slice(&[i32::MIN, i32::MAX, i32::MIN, i32::MAX, 0, -1, 1, 0]);
        let mut right = left.clone();
        right[100..400].fill(i32::MIN);
        for (n, sample) in right[4096..].iter_mut().enumerate() {
            *sample = n as i32 - 2000;
        }
        let input = vec![left, right];
        for level in [0, 2, 5, 8] {
            let options = FlacOptions {
                level,
                ..FlacOptions::default()
            };
            let (bytes, _) = encode(&input, FlacDepth::Bits32, options, None);
            let header = 4 + 4 + 34 + 4 + crate::comments::write_block("Nova", &[]).len();
            // Left and right as they are (channel nibble 1), 32-bit (size code 7).
            assert_eq!(bytes[header + 3], 0x1e, "level {level}");
            assert_eq!(decoded_ints(bytes.clone(), 32), input, "level {level}");
            assert_eq!(md5_matches(bytes), Some(true), "level {level}");
        }
        // Mono, and eight channels.
        for channels in [1, 8] {
            let input: Vec<Vec<i32>> = (0..channels).map(|c| noise(10 + c, 5000, 32)).collect();
            let (bytes, _) = encode(&input, FlacDepth::Bits32, FlacOptions::default(), None);
            assert_eq!(decoded_ints(bytes, 32), input, "{channels} channels");
        }
    }

    #[test]
    fn stereo_search_uses_side_channels_for_matching_channels() {
        let left = noise(4, 4096, 16);
        let (bytes, _) = encode(
            &[left.clone(), left],
            FlacDepth::Bits16 { dither: false },
            FlacOptions::default(),
            None,
        );
        let header = 4 + 4 + 34 + 4 + crate::comments::write_block("Nova", &[]).len();
        assert_eq!(&bytes[header..header + 2], [0xff, 0xf8]);
        // Channel assignment nibble: left/side (all three side pairs tie; the first wins).
        assert_eq!(bytes[header + 3] >> 4, 8);
    }

    #[test]
    fn streaminfo_holds_the_block_and_frame_size_bounds_length_and_md5() {
        let input = vec![noise(5, 10_000, 16), vec![0; 10_000]];
        let options = FlacOptions {
            level: 5,
            block_size: 1152,
        };
        let (bytes, sizes) = encode(&input, FlacDepth::Bits16 { dither: false }, options, None);
        let info = &bytes[8..42];
        assert_eq!(u16::from_be_bytes([info[0], info[1]]), 1152);
        assert_eq!(u16::from_be_bytes([info[2], info[3]]), 1152);
        let u24 =
            |at: usize| u32::from_be_bytes([0, info[at], info[at + 1], info[at + 2]]) as usize;
        assert_eq!(u24(4), *sizes.iter().min().unwrap());
        assert_eq!(u24(7), *sizes.iter().max().unwrap());
        let packed = u64::from_be_bytes(info[10..18].try_into().unwrap());
        assert_eq!(packed >> 44, 48_000);
        assert_eq!((packed >> 41) & 7, 1);
        assert_eq!((packed >> 36) & 31, 15);
        assert_eq!(packed & MAX_TOTAL_SAMPLES, 10_000);
        assert_eq!(sizes.len(), 9);
        assert_eq!(md5_matches(bytes), Some(true));
    }

    #[test]
    fn streams_past_flacs_counters_say_so() {
        let mut stream = Stream::new(
            1,
            44_100,
            FlacDepth::Bits16 { dither: false },
            &Metadata::default(),
            FlacOptions::default(),
        )
        .unwrap();
        // Over 36 bits of samples: STREAMINFO's total reads 0 (unknown).
        stream.samples = MAX_TOTAL_SAMPLES + 1;
        let header = stream.header();
        assert_eq!(
            u64::from_be_bytes(header[18..26].try_into().unwrap()) & MAX_TOTAL_SAMPLES,
            0
        );
        // No frame number left: refused, nothing written.
        stream.frames = MAX_FRAMES;
        let mut out = Vec::new();
        assert!(stream.encode(&[vec![0; 16]], &mut out).is_err());
        assert!(out.is_empty());
    }

    #[test]
    fn settings_flac_cannot_hold_are_refused() {
        let open = |channels, rate, block_size| {
            let options = FlacOptions {
                level: 5,
                block_size,
            };
            Stream::new(
                channels,
                rate,
                FlacDepth::Bits24,
                &Metadata::default(),
                options,
            )
            .is_ok()
        };
        assert!(open(8, 655_350, 16));
        assert!(!open(0, 48_000, 4096));
        assert!(!open(9, 48_000, 4096));
        assert!(!open(2, 0, 4096));
        assert!(!open(2, 655_351, 4096));
        assert!(!open(2, 48_000, 15));
        let mut huge = Metadata::default();
        huge.info.push(("ICMT".into(), "x".repeat(1 << 24)));
        let options = FlacOptions::default();
        assert!(Stream::new(2, 48_000, FlacDepth::Bits24, &huge, options).is_err());
    }

    #[test]
    fn a_flac_on_a_full_disk_keeps_the_frames_that_fitted() {
        let disk = FullDisk::with_room_for(200_000);
        let (kept, bytes) = fill(&disk);
        // STREAMINFO: the length of what is there, and no MD5 for audio that was cut.
        assert_eq!(streaminfo_frames(&bytes), kept);
        assert_eq!(bytes[26..42], [0; 16]);
        let read = crate::load_from_memory(bytes, Some("flac")).unwrap();
        assert_eq!(read.frames() as u64, kept);
    }

    #[test]
    fn a_flac_that_cannot_be_cut_back_still_gets_streaminfo_for_its_whole_blocks() {
        let disk = FullDisk::with_room_for(200_000).that_cannot_truncate();
        let (kept, bytes) = fill(&disk);
        assert_eq!(streaminfo_frames(&bytes), kept);
    }

    /// The total length STREAMINFO gives.
    fn streaminfo_frames(bytes: &[u8]) -> u64 {
        u64::from_be_bytes(bytes[18..26].try_into().unwrap()) & ((1 << 36) - 1)
    }

    /// Writes noise to `disk` until it is full and finishes; returns the frames kept
    /// and the file.
    fn fill(disk: &FullDisk) -> (u64, Vec<u8>) {
        let options = FlacOptions::default();
        let block = usize::from(options.block_size);
        let stream = Stream::new(
            1,
            48_000,
            FlacDepth::Bits16 { dither: false },
            &Metadata::default(),
            options,
        )
        .unwrap();
        let mut writer = FlacWriter::start(
            Output::new(Box::new(disk.clone())),
            Path::new("full.flac"),
            stream,
            FlacDepth::Bits16 { dither: false },
        )
        .unwrap();
        // Noise, so that each block takes nearly its PCM size.
        let mut state = 1u32;
        let noise: Vec<f32> = (0..block)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 8) as f32 / (1 << 23) as f32 - 1.0
            })
            .collect();
        let mut accepted = 0;
        while writer.write(&[&noise]).is_ok() {
            accepted += 1;
            assert!(accepted < 1_000, "the disk never filled");
        }
        let kept = writer.frames;
        assert!(kept > 0 && kept.is_multiple_of(block as u64), "{kept}");
        assert!(kept <= accepted * block as u64);
        assert_eq!(writer.finish().unwrap(), kept);
        (kept, disk.bytes())
    }
}
