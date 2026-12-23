//! Ogg Opus (RFC 7845) reading and writing, with
//! [opus-pure](https://crates.io/crates/opus-pure) (pure Rust, BSD-3-Clause). Opus always
//! decodes at 48 kHz; the encoder delay (pre-skip) and the end trim are honoured both
//! ways, so a file comes back exactly as long as it went in.

use crate::error::{AudioIoError, InFile};
use std::io::{Read, Seek};
use std::path::Path;

use opus_pure::{
    Application, MAX_PACKET_BYTES, MAX_PACKET_SAMPLES, OggOpusReader, OggOpusWriter, OpusDecoder,
    OpusEncoder, OpusHead, OpusMSDecoder, OpusMSEncoder, OpusTags, RateControl, Trim,
};

use crate::{AudioFile, MAX_CHANNELS, Metadata, Quality};

/// Opus's decoding rate.
pub(crate) const RATE: u32 = 48_000;
/// 20 ms frames.
const FRAME: usize = 960;
/// The most channels an Opus file is written with (channel mapping family 1).
const MAX_ENCODED_CHANNELS: usize = 8;

/// Whether `header` (a file's first bytes) starts an Ogg Opus stream.
pub(crate) fn is_opus(header: &[u8]) -> bool {
    header.starts_with(b"OggS") && header.get(28..36) == Some(b"OpusHead")
}

/// Anything an Opus file can be read from.
pub(crate) trait Source: Read + Seek + Send {}
impl<T: Read + Seek + Send> Source for T {}

enum AnyDecoder {
    Plain(Box<OpusDecoder>),
    /// Surround (mapping family 1), with the header's gain applied by hand.
    Multi(OpusMSDecoder, f32),
}

impl AnyDecoder {
    fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> opus_pure::Result<usize> {
        match self {
            Self::Plain(decoder) => decoder.decode(packet, MAX_PACKET_SAMPLES, out),
            Self::Multi(decoder, gain) => {
                let frames = decoder.decode(packet, MAX_PACKET_SAMPLES, out)?;
                if *gain != 1.0 {
                    for sample in out.iter_mut() {
                        *sample *= *gain;
                    }
                }
                Ok(frames)
            }
        }
    }
}

/// An Opus file being decoded packet by packet (the backend of [`crate::AudioStream`]
/// for Opus files, and of [`load`]).
pub(crate) struct OpusSource {
    reader: OggOpusReader<Box<dyn Source>>,
    decoder: AnyDecoder,
    trim: Trim,
    channels: usize,
    /// Decoded, trimmed samples of the latest packet (interleaved).
    block: Vec<f32>,
    /// Frames in the file, from the last page's granule position (when the source could
    /// be seeked to its end).
    pub(crate) frames: Option<u64>,
    /// The source's length in bytes; 0 when it can't be seeked to its end.
    byte_len: u64,
    pub(crate) tags: Vec<(String, String)>,
}

/// The granule position of the last Ogg page in the final 64 KiB of `source` (an Opus
/// stream's length at 48 kHz with the pre-skip), with the source left back at its start;
/// `None` if it doesn't start with an Ogg page or no page is found.
fn ogg_end_granule<S: std::io::Read + std::io::Seek + ?Sized>(source: &mut S) -> Option<u64> {
    use std::io::SeekFrom;
    let mut magic = [0u8; 4];
    let is_ogg = source.read_exact(&mut magic).is_ok() && &magic == b"OggS";
    let found = is_ogg
        .then(|| {
            let length = source.seek(SeekFrom::End(0)).ok()?;
            let tail = length.min(64 << 10);
            let mut bytes = vec![0u8; tail as usize];
            source.seek(SeekFrom::Start(length - tail)).ok()?;
            source.read_exact(&mut bytes).ok()?;
            let at = bytes.windows(4).rposition(|window| window == b"OggS")?;
            let granule = i64::from_le_bytes(bytes.get(at + 6..at + 14)?.try_into().ok()?);
            u64::try_from(granule).ok()
        })
        .flatten();
    source.seek(SeekFrom::Start(0)).ok()?;
    found
}

impl OpusSource {
    pub(crate) fn open(mut source: Box<dyn Source>, name: &str) -> Result<Self, AudioIoError> {
        let byte_len = source
            .seek(std::io::SeekFrom::End(0))
            .and_then(|len| source.rewind().map(|()| len))
            .unwrap_or(0);
        let frames = ogg_end_granule(&mut *source);
        let reader = OggOpusReader::new(source)
            .map_err(|error| AudioIoError::codec("Opus", error).in_file(name))?;
        let head = reader.head().clone();
        let channels = usize::from(head.channel_count);
        if channels == 0 || channels > MAX_CHANNELS {
            return Err(AudioIoError::unsupported(format!("{channels} channels")).in_file(name));
        }
        let decoder = match head.mapping_family {
            0 => AnyDecoder::Plain(Box::new(
                head.decoder(RATE as i32)
                    .map_err(|error| AudioIoError::codec("Opus", error).in_file(name))?,
            )),
            family => AnyDecoder::Multi(
                OpusMSDecoder::new(RATE as i32, channels, family)
                    .map_err(|error| AudioIoError::codec("Opus", error).in_file(name))?,
                10f32.powf(head.output_gain_db() / 20.0),
            ),
        };
        let trim = Trim::new(&head, RATE as i32, channels)
            .map_err(|error| AudioIoError::codec("Opus", error).in_file(name))?;
        let tags = crate::comments::parse_block(&tags_block(reader.tags()));
        Ok(Self {
            frames: frames.map(|granule| granule.saturating_sub(u64::from(head.pre_skip))),
            reader,
            decoder,
            trim,
            channels,
            block: vec![0.0; MAX_PACKET_SAMPLES * channels],
            byte_len,
            tags,
        })
    }

    pub(crate) fn channel_count(&self) -> usize {
        self.channels
    }

    /// The next packet's trimmed, interleaved samples (possibly none, for the packets
    /// inside the pre-skip); `None` at the end. A damaged packet is skipped.
    pub(crate) fn next(&mut self) -> Result<Option<&[f32]>, AudioIoError> {
        loop {
            let packet = match self.reader.read_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(None),
                Err(error) => return Err(AudioIoError::codec("Opus", error)),
            };
            let Ok(frames) = self.decoder.decode(&packet.data, &mut self.block) else {
                continue;
            };
            let decoded = &self.block[..frames * self.channels];
            return Ok(Some(self.trim.keep(&packet, decoded)));
        }
    }

    /// Back to the first frame.
    pub(crate) fn rewind(&mut self) -> Result<(), AudioIoError> {
        self.reader
            .rewind()
            .map_err(|error| AudioIoError::codec("Opus", error))?;
        let head = self.reader.head().clone();
        match &mut self.decoder {
            AnyDecoder::Plain(decoder) => decoder.reset_state(),
            AnyDecoder::Multi(decoder, _) => decoder.reset_state(),
        }
        .map_err(|error| AudioIoError::codec("Opus", error))?;
        self.trim = Trim::new(&head, RATE as i32, self.channels)
            .map_err(|error| AudioIoError::codec("Opus", error))?;
        Ok(())
    }
}

/// The comment header's comments as a Vorbis comment block, for [`crate::comments`].
fn tags_block(tags: &OpusTags) -> Vec<u8> {
    let comments: Vec<(String, String)> = tags
        .comments
        .iter()
        .filter_map(|entry| {
            let (name, value) = entry.split_once('=')?;
            Some((name.to_string(), value.to_string()))
        })
        .collect();
    crate::comments::write_block(&tags.vendor, &comments)
}

/// Decodes a whole Opus file (at 48 kHz), refusing more than `max_samples`.
pub(crate) fn load(
    source: Box<dyn Source>,
    max_samples: usize,
    name: &str,
) -> Result<AudioFile, AudioIoError> {
    let mut source = OpusSource::open(source, name)?;
    let count = source.channel_count();
    let reserve = crate::load::reserve_frames(source.frames, source.byte_len, max_samples, count);
    let mut channels: Vec<Vec<f32>> = (0..count).map(|_| Vec::with_capacity(reserve)).collect();
    while let Some(samples) = source.next().in_file(name)? {
        if channels[0].len() * count + samples.len() > max_samples {
            return Err(AudioIoError::too_long(max_samples).in_file(name));
        }
        for frame in samples.chunks_exact(count) {
            for (channel, sample) in channels.iter_mut().zip(frame) {
                channel.push(*sample);
            }
        }
    }
    if channels[0].is_empty() {
        return Err(AudioIoError::malformed("no audio").in_file(name));
    }
    Ok(AudioFile {
        channels,
        sample_rate: RATE,
    })
}

enum AnyEncoder {
    Plain(Box<OpusEncoder>),
    Multi(Box<OpusMSEncoder>),
}

/// Writes `file` as Ogg Opus: 1 to 8 channels (more than 2 as Vorbis-order surround,
/// mapping family 1), resampled to 48 kHz first if its rate isn't one Opus codes
/// (8, 12, 16, 24 or 48 kHz; the original rate is recorded in the header). `quality`
/// picks the bitrate ([`Quality`]); [`Metadata::info`] becomes the comments (`INAM` as
/// `TITLE`…). The file decodes to exactly `file.frames()` frames at 48 kHz (pre-skip
/// and end trim are written). Not real-time safe.
///
/// # Errors
///
/// No channels or more than 8, a rate outside [`crate::SAMPLE_RATES`], the encoder
/// refusing the settings or the tags or failing, or an I/O failure.
pub fn write_opus(
    path: impl AsRef<Path>,
    file: &AudioFile,
    quality: Quality,
    metadata: &Metadata,
) -> Result<(), AudioIoError> {
    let path = path.as_ref();
    let bytes = encode(file, quality, metadata).in_file(path.display())?;
    nova_files::write_atomically(path, &bytes).in_file(path.display())
}

/// [`write_opus`] into memory.
pub(crate) fn encode(
    file: &AudioFile,
    quality: Quality,
    metadata: &Metadata,
) -> Result<Vec<u8>, AudioIoError> {
    let channels = file.channels.len();
    crate::wav::check(channels, file.sample_rate)?;
    let coded_rate = opus_rate(file.sample_rate).unwrap_or(RATE);
    let resampled;
    let audio = if coded_rate == file.sample_rate {
        file
    } else {
        resampled = file.resampled(coded_rate)?;
        &resampled
    };
    let mut stream = OpusStream::new(
        Vec::new(),
        channels,
        coded_rate,
        file.sample_rate,
        quality,
        metadata,
    )?;
    let frames = audio.frames();
    let mut start = 0;
    while start < frames {
        let end = (start + 4_096).min(frames);
        let block: Vec<&[f32]> = audio.channels.iter().map(|c| &c[start..end]).collect();
        stream.push(&block)?;
        start = end;
    }
    stream.finish()
}

/// `rate` if Opus codes it directly.
fn opus_rate(rate: u32) -> Option<u32> {
    matches!(rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000).then_some(rate)
}

/// An Ogg Opus stream being encoded a block at a time into `W`. The last packet is held
/// back until [`finish`](Self::finish), which writes it with the end trim, so the file
/// decodes to exactly the frames pushed.
pub(crate) struct OpusStream<W: std::io::Write> {
    encoder: AnyEncoder,
    writer: OggOpusWriter<W>,
    channels: usize,
    /// Frames per packet at the coded rate (20 ms).
    frame: usize,
    pre_skip: u64,
    /// 48 kHz samples per coded frame.
    scale: u64,
    frames: u64,
    /// One packet's worth of interleaved input, `filled` frames of it so far.
    block: Vec<f32>,
    filled: usize,
    packet: Vec<u8>,
    held: Option<Vec<u8>>,
}

impl<W: std::io::Write> OpusStream<W> {
    /// `coded_rate` must be one Opus codes; `header_rate` is recorded as the input rate.
    pub(crate) fn new(
        sink: W,
        channels: usize,
        coded_rate: u32,
        header_rate: u32,
        quality: Quality,
        metadata: &Metadata,
    ) -> Result<Self, AudioIoError> {
        if channels == 0 || channels > MAX_ENCODED_CHANNELS {
            return Err(AudioIoError::unsupported(format!(
                "Opus files hold 1 to {MAX_ENCODED_CHANNELS} channels, not {channels}"
            )));
        }
        let coded_rate = opus_rate(coded_rate).ok_or_else(|| {
            AudioIoError::unsupported(format!(
                "Opus codes 8, 12, 16, 24 or 48 kHz, not {coded_rate} Hz"
            ))
        })?;
        let opus_error = |e: opus_pure::Error| AudioIoError::codec("Opus", e);
        let bitrate = match quality {
            Quality::Bitrate(kbps) => (kbps.clamp(6, 510 * channels as u32) * 1_000) as i32,
            Quality::Vbr(q) => {
                ((16.0 + 112.0 * Quality::vbr_amount(q)) * 1_000.0) as i32 * channels as i32
            }
        };
        let rate_control = match quality {
            Quality::Bitrate(_) => RateControl::ConstrainedVbr,
            Quality::Vbr(_) => RateControl::Vbr,
        };
        let (encoder, head) = if channels <= 2 {
            let mut encoder = OpusEncoder::new(coded_rate as i32, channels, Application::Audio)
                .map_err(opus_error)?;
            encoder.bitrate_bps = bitrate;
            encoder.rate_control = rate_control;
            let head = OpusHead::for_encoder(&encoder, header_rate);
            (AnyEncoder::Plain(Box::new(encoder)), head)
        } else {
            let mut encoder =
                OpusMSEncoder::new(coded_rate as i32, channels, 1, Application::Audio)
                    .map_err(opus_error)?;
            encoder.set_bitrate(bitrate);
            for stream in encoder.streams_mut() {
                stream.rate_control = rate_control;
            }
            let head = OpusHead::for_ms_encoder(&encoder, header_rate);
            (AnyEncoder::Multi(Box::new(encoder)), head)
        };
        let mut tags = OpusTags::new();
        for (name, value) in crate::comments::comments_from(metadata) {
            tags.push(&name, &value).map_err(opus_error)?;
        }
        let pre_skip = u64::from(head.pre_skip);
        let writer = OggOpusWriter::with_tags(sink, head, tags).map_err(opus_error)?;
        let frame = FRAME * coded_rate as usize / RATE as usize;
        Ok(Self {
            encoder,
            writer,
            channels,
            frame,
            pre_skip,
            scale: u64::from(RATE / coded_rate),
            frames: 0,
            block: vec![0.0; frame * channels],
            filled: 0,
            packet: vec![0u8; MAX_PACKET_BYTES],
            held: None,
        })
    }

    pub(crate) fn frames(&self) -> u64 {
        self.frames
    }

    /// Appends the frames in `channels` (missing channels are silent; NaN and
    /// infinities as silence).
    pub(crate) fn push<C: AsRef<[f32]>>(&mut self, channels: &[C]) -> Result<(), AudioIoError> {
        let frames = channels.iter().map(|c| c.as_ref().len()).min().unwrap_or(0);
        for n in 0..frames {
            let out = &mut self.block[self.filled * self.channels..][..self.channels];
            for (c, sample) in out.iter_mut().enumerate() {
                let value = channels.get(c).map_or(0.0, |channel| channel.as_ref()[n]);
                *sample = if value.is_finite() { value } else { 0.0 };
            }
            self.filled += 1;
            if self.filled == self.frame {
                self.encode_block()?;
            }
        }
        self.frames += frames as u64;
        Ok(())
    }

    /// Encodes the block (zero-padded), writes the packet held before it and holds this
    /// one.
    fn encode_block(&mut self) -> Result<(), AudioIoError> {
        let opus_error = |e: opus_pure::Error| AudioIoError::codec("Opus", e);
        let size = match &mut self.encoder {
            AnyEncoder::Plain(encoder) => encoder.encode(&self.block, self.frame, &mut self.packet),
            AnyEncoder::Multi(encoder) => encoder.encode(&self.block, self.frame, &mut self.packet),
        }
        .map_err(opus_error)?;
        if let Some(previous) = self.held.replace(self.packet[..size].to_vec()) {
            self.writer.write_packet(&previous).map_err(opus_error)?;
        }
        self.block.fill(0.0);
        self.filled = 0;
        Ok(())
    }

    /// The sink, for flushing.
    pub(crate) fn sink(&mut self) -> Option<&mut W> {
        self.writer.get_mut()
    }

    /// Encodes the rest and silence until the encoder delay is out, writes the last
    /// packet with the end trim and the end-of-stream page.
    pub(crate) fn finish(mut self) -> Result<W, AudioIoError> {
        let opus_error = |e: opus_pure::Error| AudioIoError::codec("Opus", e);
        if self.filled > 0 {
            self.encode_block()?;
        }
        let final_granule = self.pre_skip + self.frames * self.scale;
        // Past the audio: silence until the held packet covers the end.
        while self.held.is_none() || (self.writer.granule() as u64) + (FRAME as u64) < final_granule
        {
            self.encode_block()?;
        }
        if let Some(last) = self.held.take() {
            let granule = self.writer.granule() as u64;
            self.writer
                .write_packet_with_duration(&last, final_granule.saturating_sub(granule) as u32)
                .map_err(opus_error)?;
        }
        self.writer.finish().map_err(opus_error)
    }
}

/// An Ogg Opus file written a block at a time (an [`crate::AudioWriter`]: recording,
/// long renders), at a rate Opus codes (8, 12, 16, 24 or 48 kHz; [`write_opus`]
/// resamples whole files, this doesn't), 1 to 8 channels, with [`Metadata::info`] as
/// comments. [`finish`](Self::finish) writes the end trim, so the file decodes to
/// exactly the frames written; a writer dropped without it completes the file the same
/// way, with any error lost. **Not real-time safe**: record through a
/// [`crate::ThreadedWriter`].
pub struct OpusWriter {
    /// Taken when the file is completed, by `finish` or by `Drop`.
    stream: Option<OpusStream<std::io::BufWriter<std::fs::File>>>,
    frames: u64,
    path: std::path::PathBuf,
    channels: usize,
    sample_rate: u32,
}

impl std::fmt::Debug for OpusWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpusWriter")
            .field("path", &self.path)
            .field("channels", &self.channels)
            .field("frames", &self.frames)
            .finish()
    }
}

impl Drop for OpusWriter {
    fn drop(&mut self) {
        // Nobody is left to tell; `finish` is how a caller learns of an error.
        let _ = self.complete();
    }
}

impl OpusWriter {
    /// Creates `path` (replacing it).
    ///
    /// # Errors
    ///
    /// No channels or more than 8, a rate Opus doesn't code (8, 12, 16, 24 or 48 kHz;
    /// nothing is resampled here), the encoder refusing the settings or the tags, or an
    /// I/O failure. A refused call leaves an existing file alone.
    pub fn create(
        path: impl AsRef<Path>,
        channels: usize,
        sample_rate: u32,
        quality: Quality,
        metadata: &Metadata,
    ) -> Result<Self, AudioIoError> {
        let path = path.as_ref().to_path_buf();
        crate::wav::check(channels, sample_rate).in_file(path.display())?;
        // Replacing the file comes last: a call refused for its rate, channel count or
        // tags must leave an existing file alone. The encoder takes its sink when it is
        // built, so the settings are proven on one that writes nowhere first.
        OpusStream::new(
            std::io::sink(),
            channels,
            sample_rate,
            sample_rate,
            quality,
            metadata,
        )
        .in_file(path.display())?;
        let file = std::fs::File::create(&path).in_file(path.display())?;
        let stream = OpusStream::new(
            std::io::BufWriter::new(file),
            channels,
            sample_rate,
            sample_rate,
            quality,
            metadata,
        )
        .in_file(path.display())?;
        Ok(Self {
            stream: Some(stream),
            frames: 0,
            path,
            channels,
            sample_rate,
        })
    }

    /// Appends the frames in `channels` (one slice per channel, as many frames as the
    /// shortest holds; missing channels are silent, extra ones ignored).
    ///
    /// # Errors
    ///
    /// The encoder failing, or an I/O failure.
    pub fn write<C: AsRef<[f32]>>(&mut self, channels: &[C]) -> Result<(), AudioIoError> {
        let Some(stream) = &mut self.stream else {
            return Ok(());
        };
        let result = stream.push(channels);
        self.frames = stream.frames();
        result.in_file(self.path.display())
    }

    /// Hands the pages written so far to the operating system. An Ogg file reads up to
    /// its last complete page, so a recording cut off after a flush keeps what was
    /// flushed (without the end trim).
    ///
    /// # Errors
    ///
    /// An I/O failure.
    pub fn flush(&mut self) -> Result<(), AudioIoError> {
        use std::io::Write;
        match self.stream.as_mut().and_then(OpusStream::sink) {
            Some(sink) => sink.flush().in_file(self.path.display()),
            None => Ok(()),
        }
    }

    /// Writes the rest with the end trim and closes the file; returns the frames.
    ///
    /// # Errors
    ///
    /// The encoder failing, or an I/O failure.
    pub fn finish(mut self) -> Result<u64, AudioIoError> {
        self.complete()
    }

    /// [`finish`](Self::finish), once: the stream is consumed by ending it.
    fn complete(&mut self) -> Result<u64, AudioIoError> {
        use std::io::Write;
        let Some(stream) = self.stream.take() else {
            return Ok(self.frames);
        };
        let mut sink = stream.finish().in_file(self.path.display())?;
        sink.flush().in_file(self.path.display())?;
        Ok(self.frames)
    }
}

impl crate::AudioWriter for OpusWriter {
    fn channel_count(&self) -> usize {
        self.channels
    }
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn frames(&self) -> u64 {
        self.frames
    }
    fn write_block(&mut self, channels: &[&[f32]]) -> Result<(), AudioIoError> {
        self.write(channels)
    }
    fn flush(&mut self) -> Result<(), AudioIoError> {
        OpusWriter::flush(self)
    }
    fn finish_boxed(self: Box<Self>) -> Result<u64, AudioIoError> {
        (*self).finish()
    }
}
