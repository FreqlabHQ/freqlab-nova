//! Lossy writers besides Opus. Ogg Vorbis uses
//! [vorbis_rs](https://crates.io/crates/vorbis_rs) (libvorbis with the aoTuV and Lancer
//! patches, built from source by `cc`, BSD-3-Clause); MP3 uses
//! [rusty_mp3](https://crates.io/crates/rusty_mp3) (pure Rust, Apache-2.0), behind the
//! `mp3-encoder` feature. Neither is real-time safe.

#[cfg(any(
    feature = "mp3-encoder",
    all(feature = "vorbis-encoder", not(target_arch = "wasm32"))
))]
use std::path::Path;

#[cfg(any(
    feature = "mp3-encoder",
    all(feature = "vorbis-encoder", not(target_arch = "wasm32"))
))]
use crate::error::{AudioIoError, InFile};

#[cfg(any(
    feature = "mp3-encoder",
    all(feature = "vorbis-encoder", not(target_arch = "wasm32"))
))]
use crate::{AudioFile, Metadata, Quality};

/// `sample`, with NaN and infinities as silence.
#[cfg(any(
    feature = "mp3-encoder",
    all(feature = "vorbis-encoder", not(target_arch = "wasm32"))
))]
fn finite(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}

/// Writes `file` as Ogg Vorbis (any channel count Nova reads, rates 8 to 192 kHz).
/// `quality` picks quality-based VBR (−0.2..1.0) or an average bitrate ([`Quality`]);
/// [`Metadata::info`] becomes the Vorbis comments (`INAM` as `TITLE`, `IART` as
/// `ARTIST`…, other ids as they are). Native targets only (libvorbis is C).
///
/// # Errors
///
/// No channels, more than [`crate::MAX_CHANNELS`], a rate outside 8 to 192 kHz, a
/// bitrate of 0, libvorbis refusing the settings or failing, or an I/O failure.
#[cfg(all(feature = "vorbis-encoder", not(target_arch = "wasm32")))]
pub fn write_ogg_vorbis(
    path: impl AsRef<Path>,
    file: &AudioFile,
    quality: Quality,
    metadata: &Metadata,
) -> Result<(), AudioIoError> {
    let path = path.as_ref();
    let bytes = encode_vorbis(file, quality, metadata).in_file(path.display())?;
    nova_files::write_atomically(path, &bytes).in_file(path.display())
}

#[cfg(all(feature = "vorbis-encoder", not(target_arch = "wasm32")))]
pub(crate) fn encode_vorbis(
    file: &AudioFile,
    quality: Quality,
    metadata: &Metadata,
) -> Result<Vec<u8>, AudioIoError> {
    let channels = file.channels.len();
    let frames = file.frames();
    // A serial from the content, so the same audio gives the same file.
    let serial = (frames as u32 ^ file.sample_rate.rotate_left(16) ^ channels as u32) as i32;
    let mut encoder = VorbisStream::new(
        Vec::new(),
        channels,
        file.sample_rate,
        quality,
        metadata,
        serial,
    )?;
    let mut start = 0;
    while start < frames {
        let end = (start + 4_096).min(frames);
        let block: Vec<&[f32]> = file.channels.iter().map(|c| &c[start..end]).collect();
        encoder.push(&block)?;
        start = end;
    }
    encoder.finish()
}

/// A libvorbis encoder writing into `W`, fed a block at a time.
#[cfg(all(feature = "vorbis-encoder", not(target_arch = "wasm32")))]
pub(crate) struct VorbisStream<W: std::io::Write> {
    encoder: vorbis_rs::VorbisEncoder<W>,
    channels: usize,
    frames: u64,
    /// Non-finite samples replaced by silence, per channel.
    scratch: Vec<Vec<f32>>,
}

#[cfg(all(feature = "vorbis-encoder", not(target_arch = "wasm32")))]
// SAFETY: `VorbisEncoder` holds raw pointers to libvorbis and libogg state that it alone
// allocated and owns (nothing else points into it), and libvorbis's encoder keeps no
// thread-local or global mutable state, so moving it to another thread (the recording
// thread of a `ThreadedWriter`) is sound. It is never shared: every method takes
// `&mut self`. This describes vorbis_rs 0.5.6, which Cargo.toml pins: check it again
// before moving the pin.
unsafe impl<W: std::io::Write + Send> Send for VorbisStream<W> {}

#[cfg(all(feature = "vorbis-encoder", not(target_arch = "wasm32")))]
impl<W: std::io::Write> VorbisStream<W> {
    pub(crate) fn new(
        sink: W,
        channels: usize,
        sample_rate: u32,
        quality: Quality,
        metadata: &Metadata,
        serial: i32,
    ) -> Result<Self, AudioIoError> {
        use std::num::{NonZeroU8, NonZeroU32};
        use vorbis_rs::{VorbisBitrateManagementStrategy, VorbisEncoderBuilder};

        crate::wav::check(channels, sample_rate)?;
        if !(8_000..=192_000).contains(&sample_rate) {
            return Err(AudioIoError::unsupported(format!(
                "Ogg Vorbis takes 8 to 192 kHz, not {sample_rate} Hz"
            )));
        }
        let rate = NonZeroU32::new(sample_rate)
            .ok_or_else(|| AudioIoError::unsupported("a rate of 0 Hz"))?;
        let count = u8::try_from(channels)
            .ok()
            .and_then(NonZeroU8::new)
            .ok_or_else(|| AudioIoError::unsupported(format!("can't write {channels} channels")))?;
        let vorbis_error = |e: vorbis_rs::VorbisError| AudioIoError::codec("Ogg Vorbis", e);
        let mut builder = VorbisEncoderBuilder::new_with_serial(rate, count, sink, serial);
        builder.bitrate_management_strategy(match quality {
            Quality::Vbr(q) => VorbisBitrateManagementStrategy::QualityVbr {
                target_quality: -0.2 + 1.2 * Quality::vbr_amount(q),
            },
            Quality::Bitrate(kbps) => VorbisBitrateManagementStrategy::Abr {
                average_bitrate: NonZeroU32::new(kbps.clamp(32, 500) * 1_000)
                    .ok_or_else(|| AudioIoError::unsupported("a bitrate of 0"))?,
            },
        });
        let comments = crate::comments::comments_from(metadata);
        builder
            .comment_tags(
                comments
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_str())),
            )
            .map_err(vorbis_error)?;
        Ok(Self {
            encoder: builder.build().map_err(vorbis_error)?,
            channels,
            frames: 0,
            scratch: vec![Vec::new(); channels],
        })
    }

    /// Encodes the frames in `channels` (missing channels are silent).
    pub(crate) fn push<C: AsRef<[f32]>>(&mut self, channels: &[C]) -> Result<(), AudioIoError> {
        let frames = channels.iter().map(|c| c.as_ref().len()).min().unwrap_or(0);
        if frames == 0 {
            return Ok(());
        }
        for (c, target) in self.scratch.iter_mut().enumerate() {
            target.clear();
            match channels.get(c) {
                Some(channel) => {
                    target.extend(channel.as_ref()[..frames].iter().map(|&x| finite(x)))
                }
                None => target.resize(frames, 0.0),
            }
        }
        self.encoder
            .encode_audio_block(&self.scratch)
            .map_err(|e| AudioIoError::codec("Ogg Vorbis", e))?;
        self.frames += frames as u64;
        Ok(())
    }

    pub(crate) fn frames(&self) -> u64 {
        self.frames
    }

    pub(crate) fn channel_count(&self) -> usize {
        self.channels
    }

    pub(crate) fn finish(self) -> Result<W, AudioIoError> {
        self.encoder
            .finish()
            .map_err(|e| AudioIoError::codec("Ogg Vorbis", e))
    }
}

/// An Ogg Vorbis file written a block at a time (an [`crate::AudioWriter`]: recording,
/// long renders), with [`Metadata::info`] as comments. libvorbis hands each Ogg page to
/// the file as it completes, so a recording cut off early keeps everything up to the
/// last page, and a writer dropped without [`finish`](Self::finish) still ends the
/// stream (any error is lost). **Not real-time safe**: record through a [`crate::ThreadedWriter`].
/// Native targets, `vorbis-encoder` feature.
#[cfg(all(feature = "vorbis-encoder", not(target_arch = "wasm32")))]
pub struct VorbisWriter {
    stream: VorbisStream<std::fs::File>,
    path: std::path::PathBuf,
    sample_rate: u32,
}

#[cfg(all(feature = "vorbis-encoder", not(target_arch = "wasm32")))]
impl std::fmt::Debug for VorbisWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VorbisWriter")
            .field("path", &self.path)
            .field("channels", &self.stream.channel_count())
            .field("frames", &self.stream.frames())
            .finish()
    }
}

#[cfg(all(feature = "vorbis-encoder", not(target_arch = "wasm32")))]
impl VorbisWriter {
    /// Creates `path` (replacing it).
    ///
    /// # Errors
    ///
    /// As [`write_ogg_vorbis`].
    pub fn create(
        path: impl AsRef<Path>,
        channels: usize,
        sample_rate: u32,
        quality: Quality,
        metadata: &Metadata,
    ) -> Result<Self, AudioIoError> {
        let path = path.as_ref().to_path_buf();
        // Replacing the file comes last: a call refused for its rate, channel count or
        // tags must leave an existing file alone. libvorbis takes its sink when it is
        // built, so the settings are proven on one that writes nowhere first.
        VorbisStream::new(std::io::sink(), channels, sample_rate, quality, metadata, 0)
            .in_file(path.display())?;
        let file = std::fs::File::create(&path).in_file(path.display())?;
        // A serial from the path, so two recordings rarely share one.
        let serial = path
            .to_string_lossy()
            .bytes()
            .fold(0x811c_9dc5_u32, |hash, b| {
                (hash ^ u32::from(b)).wrapping_mul(0x0100_0193)
            }) as i32;
        let stream = VorbisStream::new(file, channels, sample_rate, quality, metadata, serial)
            .in_file(path.display())?;
        Ok(Self {
            stream,
            path,
            sample_rate,
        })
    }

    /// Appends the frames in `channels` (one slice per channel, as many frames as the
    /// shortest holds; missing channels are silent, extra ones ignored).
    ///
    /// # Errors
    ///
    /// libvorbis failing, or an I/O failure.
    pub fn write<C: AsRef<[f32]>>(&mut self, channels: &[C]) -> Result<(), AudioIoError> {
        self.stream.push(channels).in_file(self.path.display())
    }

    /// Writes the last pages and closes the file; returns the frames written.
    ///
    /// # Errors
    ///
    /// libvorbis failing, or an I/O failure.
    pub fn finish(self) -> Result<u64, AudioIoError> {
        let frames = self.stream.frames();
        let path = self.path;
        self.stream.finish().in_file(path.display())?;
        Ok(frames)
    }
}

#[cfg(all(feature = "vorbis-encoder", not(target_arch = "wasm32")))]
impl crate::AudioWriter for VorbisWriter {
    fn channel_count(&self) -> usize {
        self.stream.channel_count()
    }
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    fn frames(&self) -> u64 {
        self.stream.frames()
    }
    fn write_block(&mut self, channels: &[&[f32]]) -> Result<(), AudioIoError> {
        self.write(channels)
    }
    /// Nothing to do: pages go to the file as libvorbis completes them, unbuffered.
    fn flush(&mut self) -> Result<(), AudioIoError> {
        Ok(())
    }
    fn finish_boxed(self: Box<Self>) -> Result<u64, AudioIoError> {
        (*self).finish()
    }
}

/// Writes `file` as MP3 (mono or stereo; MPEG-1/2/2.5 rates, others resampled to 44.1
/// kHz first), with a LAME/Xing tag recording the encoder delay and padding so tag-aware
/// decoders (ffmpeg, Core Audio, symphonia) return exactly `file.frames()` frames.
/// `quality` picks VBR (V9..V0) or a constant bitrate ([`Quality`]); [`Metadata::info`]
/// becomes an ID3v2.4 tag (`INAM` → `TIT2`, `IART` → `TPE1`, `IPRD` → `TALB`, `ICRD` →
/// `TDRC`, `IGNR` → `TCON`, `ITRK` → `TRCK`, `ICMT` → `COMM`, `ICOP` → `TCOP`, `ISFT` →
/// `TSSE`; others as `TXXX`). Behind the `mp3-encoder` feature.
///
/// # Errors
///
/// No channels or more than 2, a rate outside [`crate::SAMPLE_RATES`], the encoder
/// failing, or an I/O failure.
#[cfg(feature = "mp3-encoder")]
pub fn write_mp3(
    path: impl AsRef<Path>,
    file: &AudioFile,
    quality: Quality,
    metadata: &Metadata,
) -> Result<(), AudioIoError> {
    let path = path.as_ref();
    let bytes = encode_mp3(file, quality, metadata).in_file(path.display())?;
    nova_files::write_atomically(path, &bytes).in_file(path.display())
}

#[cfg(feature = "mp3-encoder")]
pub(crate) fn encode_mp3(
    file: &AudioFile,
    quality: Quality,
    metadata: &Metadata,
) -> Result<Vec<u8>, AudioIoError> {
    use rusty_mp3::{Error, Mp3Encoder};

    let channels = file.channels.len();
    crate::wav::check(channels, file.sample_rate)?;
    if channels > 2 {
        return Err(AudioIoError::unsupported(format!(
            "MP3 holds 1 or 2 channels, not {channels}"
        )));
    }
    let resampled;
    let audio = match file.sample_rate {
        8_000 | 11_025 | 12_000 | 16_000 | 22_050 | 24_000 | 32_000 | 44_100 | 48_000 => file,
        _ => {
            resampled = file.resampled(44_100)?;
            &resampled
        }
    };
    let config = mp3_config(quality);
    let mut encoder = Mp3Encoder::new(config);
    let frames = audio.frames();
    const BLOCK: usize = 4608;
    let mut interleaved = Vec::with_capacity(BLOCK * channels);
    let mut start = 0;
    while start < frames {
        let len = BLOCK.min(frames - start);
        interleaved.clear();
        for n in start..start + len {
            for channel in &audio.channels {
                interleaved.push(finite(channel[n]));
            }
        }
        encoder
            .push_pcm_f32(&interleaved, channels as u16, audio.sample_rate)
            .map_err(|e| AudioIoError::codec("MP3", e))?;
        start += len;
    }
    encoder.finish();
    let mut out = id3v2(metadata);
    loop {
        match encoder.next_packet() {
            Ok(packet) => out.extend_from_slice(&packet),
            Err(Error::Eof | Error::Again) => break,
            Err(e) => return Err(AudioIoError::codec("MP3", e)),
        }
    }
    Ok(out)
}

/// An ID3v2.4 tag for [`Metadata::info`] (empty when there are no tags).
#[cfg(feature = "mp3-encoder")]
pub(crate) fn id3v2(metadata: &Metadata) -> Vec<u8> {
    const FRAMES: [(&str, &str); 9] = [
        ("INAM", "TIT2"),
        ("IART", "TPE1"),
        ("IPRD", "TALB"),
        ("ICRD", "TDRC"),
        ("IGNR", "TCON"),
        ("ITRK", "TRCK"),
        ("ICOP", "TCOP"),
        ("ISFT", "TSSE"),
        ("ICMT", "COMM"),
    ];
    // Sizes are 28-bit "synchsafe" integers (7 bits a byte).
    let synchsafe = |size: usize| -> [u8; 4] {
        let size = size.min(0x0fff_ffff) as u32;
        [
            (size >> 21) as u8 & 0x7f,
            (size >> 14) as u8 & 0x7f,
            (size >> 7) as u8 & 0x7f,
            size as u8 & 0x7f,
        ]
    };
    let mut body = Vec::new();
    for (id, value) in &metadata.info {
        let frame_id = FRAMES
            .iter()
            .find(|(info, _)| info == id)
            .map_or("TXXX", |(_, frame)| frame);
        // Text encoding 3 (UTF-8), then the text; TXXX and COMM carry a description
        // (the INFO id; COMM also a language) before it.
        let mut content = vec![3u8];
        match frame_id {
            "TXXX" => {
                content.extend_from_slice(id.as_bytes());
                content.push(0);
            }
            "COMM" => content.extend_from_slice(b"und\0"),
            _ => {}
        }
        content.extend_from_slice(value.as_bytes());
        if content.len() > 0x0fff_ffff {
            continue;
        }
        body.extend_from_slice(frame_id.as_bytes());
        body.extend_from_slice(&synchsafe(content.len()));
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(&content);
    }
    if body.is_empty() {
        return body;
    }
    let mut tag = b"ID3\x04\x00\x00".to_vec();
    tag.extend_from_slice(&synchsafe(body.len()));
    tag.extend_from_slice(&body);
    tag
}

/// An MP3 written a block at a time (an [`crate::AudioWriter`]: recording, long
/// renders): mono or stereo at an MPEG-1/2/2.5 rate (8, 11.025, 12, 16, 22.05, 24, 32,
/// 44.1 or 48 kHz; [`write_mp3`] resamples whole files, this doesn't), with
/// [`Metadata::info`] as an ID3v2.4 tag. Frames go to the file as they are encoded;
/// [`finish`](Self::finish) writes the LAME/Xing tag over the first frame, so the file
/// is gapless. A writer dropped without `finish` completes the file the same way, with
/// any error lost. **Not real-time safe**: record through a [`crate::ThreadedWriter`].
/// `mp3-encoder` feature.
#[cfg(feature = "mp3-encoder")]
pub struct Mp3Writer {
    encoder: rusty_mp3::Mp3Encoder,
    out: std::io::BufWriter<std::fs::File>,
    path: std::path::PathBuf,
    channels: usize,
    sample_rate: u32,
    frames: u64,
    /// Where the first MP3 frame (the tag placeholder) starts.
    first_frame: u64,
    interleaved: Vec<f32>,
    /// The last frames and the tag are written: nothing is left for `Drop` to do.
    finished: bool,
}

#[cfg(feature = "mp3-encoder")]
impl Drop for Mp3Writer {
    fn drop(&mut self) {
        if !self.finished {
            // Nobody is left to tell; `finish` is how a caller learns of an error.
            let _ = self.complete();
        }
    }
}

#[cfg(feature = "mp3-encoder")]
impl std::fmt::Debug for Mp3Writer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mp3Writer")
            .field("path", &self.path)
            .field("channels", &self.channels)
            .field("frames", &self.frames)
            .finish()
    }
}

#[cfg(feature = "mp3-encoder")]
impl Mp3Writer {
    /// Creates `path` (replacing it).
    ///
    /// # Errors
    ///
    /// No channels or more than 2, a rate MP3 doesn't have (8, 11.025, 12, 16, 22.05, 24,
    /// 32, 44.1 and 48 kHz; nothing is resampled here), or an I/O failure.
    pub fn create(
        path: impl AsRef<Path>,
        channels: usize,
        sample_rate: u32,
        quality: Quality,
        metadata: &Metadata,
    ) -> Result<Self, AudioIoError> {
        use std::io::Write;
        let path = path.as_ref().to_path_buf();
        crate::wav::check(channels, sample_rate).in_file(path.display())?;
        if channels > 2 {
            return Err(AudioIoError::unsupported(format!(
                "MP3 holds 1 or 2 channels, not {channels}"
            ))
            .in_file(path.display()));
        }
        if !matches!(
            sample_rate,
            8_000 | 11_025 | 12_000 | 16_000 | 22_050 | 24_000 | 32_000 | 44_100 | 48_000
        ) {
            return Err(
                AudioIoError::unsupported(format!("MP3 has no rate of {sample_rate} Hz"))
                    .in_file(path.display()),
            );
        }
        let mut out =
            std::io::BufWriter::new(std::fs::File::create(&path).in_file(path.display())?);
        let tag = id3v2(metadata);
        out.write_all(&tag).in_file(path.display())?;
        Ok(Self {
            encoder: rusty_mp3::Mp3Encoder::new(mp3_config(quality)),
            out,
            path,
            channels,
            sample_rate,
            frames: 0,
            first_frame: tag.len() as u64,
            interleaved: Vec::new(),
            finished: false,
        })
    }

    /// Appends the frames in `channels` (one slice per channel, as many frames as the
    /// shortest holds; missing channels are silent, extra ones ignored).
    ///
    /// # Errors
    ///
    /// The encoder failing, or an I/O failure.
    pub fn write<C: AsRef<[f32]>>(&mut self, channels: &[C]) -> Result<(), AudioIoError> {
        let frames = channels.iter().map(|c| c.as_ref().len()).min().unwrap_or(0);
        if frames == 0 {
            return Ok(());
        }
        self.interleaved.clear();
        for n in 0..frames {
            for c in 0..self.channels {
                let sample = channels.get(c).map_or(0.0, |channel| channel.as_ref()[n]);
                self.interleaved.push(finite(sample));
            }
        }
        self.encoder
            .push_pcm_f32(&self.interleaved, self.channels as u16, self.sample_rate)
            .map_err(|e| AudioIoError::codec("MP3", e).in_file(self.path.display()))?;
        self.frames += frames as u64;
        self.drain()
    }

    /// Writes the packets the encoder has ready.
    fn drain(&mut self) -> Result<(), AudioIoError> {
        use std::io::Write;
        loop {
            match self.encoder.next_packet() {
                Ok(packet) => self.out.write_all(&packet).in_file(self.path.display())?,
                Err(rusty_mp3::Error::Again | rusty_mp3::Error::Eof) => return Ok(()),
                Err(e) => return Err(AudioIoError::codec("MP3", e).in_file(self.path.display())),
            }
        }
    }

    /// Hands the frames written so far to the operating system (an MP3 plays up to its
    /// last whole frame; the gapless tag comes with `finish`).
    ///
    /// # Errors
    ///
    /// An I/O failure.
    pub fn flush(&mut self) -> Result<(), AudioIoError> {
        use std::io::Write;
        self.out.flush().in_file(self.path.display())
    }

    /// Encodes the rest, writes the LAME/Xing tag over the first frame and closes the
    /// file; returns the frames written.
    ///
    /// # Errors
    ///
    /// The encoder failing, or an I/O failure.
    pub fn finish(mut self) -> Result<u64, AudioIoError> {
        self.complete()
    }

    fn complete(&mut self) -> Result<u64, AudioIoError> {
        use std::io::{Seek, SeekFrom, Write};
        self.finished = true;
        self.encoder.finish();
        self.drain()?;
        let path = self.path.clone();
        let io = |e: std::io::Error| AudioIoError::from(e).in_file(path.display());
        if let Some(tag) = self.encoder.lame_tag_frame() {
            let end = self.out.stream_position().map_err(io)?;
            self.out
                .seek(SeekFrom::Start(self.first_frame))
                .map_err(io)?;
            self.out.write_all(tag).map_err(io)?;
            self.out.seek(SeekFrom::Start(end)).map_err(io)?;
        }
        self.out.flush().map_err(io)?;
        Ok(self.frames)
    }
}

#[cfg(feature = "mp3-encoder")]
impl crate::AudioWriter for Mp3Writer {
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
        Mp3Writer::flush(self)
    }
    fn finish_boxed(self: Box<Self>) -> Result<u64, AudioIoError> {
        (*self).finish()
    }
}

#[cfg(feature = "mp3-encoder")]
fn mp3_config(quality: Quality) -> rusty_mp3::Mp3EncoderConfig {
    use rusty_mp3::{Mp3EncoderConfig, vbr_quality_index};
    match quality {
        Quality::Vbr(q) => Mp3EncoderConfig {
            bitrate_kbps: 0,
            vbr_quality: Some(vbr_quality_index(9.0 - 9.0 * Quality::vbr_amount(q))),
        },
        Quality::Bitrate(kbps) => Mp3EncoderConfig {
            bitrate_kbps: kbps.clamp(8, 320),
            vbr_quality: None,
        },
    }
}
