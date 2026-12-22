//! Writing a file as the audio arrives: [`WavWriter`], [`AiffWriter`] and [`CafWriter`] a
//! block at a time off the audio thread; [`ThreadedWriter`] records from the audio thread
//! through a ring to a worker that writes any of them.
//!
//! These write their path in place, unlike the one-call writers: a recording is at its
//! path, readable up to the last flush, even if the process dies before the end.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use nova_sync::{AudioProducer, audio_ring};

use crate::error::{AudioIoError, InFile};
use crate::output::Output;
use crate::wav::{Header, Tpdf, WavContainer, WavFormat, check, wav_header, write_samples};
use crate::{AudioStream, Metadata};

/// Frames [`AudioWriter::write_from_stream`] and [`AudioWriter::write_from_source`] copy
/// at a time.
const COPY_BLOCK: usize = 4096;

/// A file being written a block at a time: [`WavWriter`], [`AiffWriter`] or
/// [`CafWriter`]. None of it is real-time safe; record from the audio thread through a
/// [`ThreadedWriter`].
pub trait AudioWriter: Send {
    /// Channels in the file.
    fn channel_count(&self) -> usize;
    /// Sample rate in Hz.
    fn sample_rate(&self) -> u32;
    /// Frames written so far.
    fn frames(&self) -> u64;
    /// Appends the frames in `channels` (one slice per channel, as many frames as the
    /// shortest holds; missing channels are silent, extra ones are ignored).
    ///
    /// # Errors
    ///
    /// An I/O failure (the file is cut back to the blocks it holds whole), or a write that
    /// would pass the format's size limit.
    fn write_block(&mut self, channels: &[&[f32]]) -> Result<(), AudioIoError>;
    /// Writes the header for the frames so far and hands everything to the operating
    /// system, so the file reads correctly up to here even if the writer never
    /// finishes. Writing can carry on after it.
    ///
    /// # Errors
    ///
    /// An I/O failure writing the blocks or rewriting the header.
    fn flush(&mut self) -> Result<(), AudioIoError>;
    /// Writes what remains (padding, trailing metadata, the final header) and closes
    /// the file; returns the frames written.
    ///
    /// # Errors
    ///
    /// An I/O failure writing the rest or the final header.
    fn finish_boxed(self: Box<Self>) -> Result<u64, AudioIoError>;

    /// Copies `frames` frames (all of them for `None`) from `stream`'s position on and
    /// returns the frames copied.
    ///
    /// # Errors
    ///
    /// As [`AudioStream::read`] and [`write_block`](Self::write_block).
    fn write_from_stream(
        &mut self,
        stream: &mut AudioStream,
        frames: Option<u64>,
    ) -> Result<u64, AudioIoError> {
        let mut block = vec![vec![0.0_f32; COPY_BLOCK]; self.channel_count()];
        let mut copied = 0u64;
        while frames.is_none_or(|limit| copied < limit) {
            let want = frames.map_or(COPY_BLOCK, |limit| {
                (limit - copied).min(COPY_BLOCK as u64) as usize
            });
            let mut views: Vec<&mut [f32]> = block.iter_mut().map(|c| &mut c[..want]).collect();
            let got = stream.read(&mut views)?;
            if got == 0 {
                break;
            }
            let slices: Vec<&[f32]> = block.iter().map(|c| &c[..got]).collect();
            self.write_block(&slices)?;
            copied += got as u64;
        }
        Ok(copied)
    }

    /// Renders `frames` frames from `source` (prepared here at the writer's rate) and
    /// writes them.
    ///
    /// # Errors
    ///
    /// As [`write_block`](Self::write_block).
    fn write_from_source(
        &mut self,
        source: &mut dyn nova_dsp::source::Source,
        frames: u64,
    ) -> Result<(), AudioIoError> {
        let mut block = vec![vec![0.0_f32; COPY_BLOCK]; self.channel_count()];
        source.prepare(f64::from(self.sample_rate()), COPY_BLOCK);
        let mut left = frames;
        while left > 0 {
            let len = left.min(COPY_BLOCK as u64) as usize;
            let mut views: Vec<Vec<f32>> = Vec::new();
            std::mem::swap(&mut views, &mut block);
            for channel in &mut views {
                channel.resize(len, 0.0);
            }
            source.render(&mut nova_dsp::AudioBlockMut::new(&mut views));
            let slices: Vec<&[f32]> = views.iter().map(|c| &c[..len]).collect();
            self.write_block(&slices)?;
            block = views;
            left -= len as u64;
        }
        Ok(())
    }
}

/// A WAV written a block at a time; the header's sizes are filled in by
/// [`finish`](Self::finish). **Not real-time safe** (file I/O): for recording from
/// `process`, use [`ThreadedWriter`].
///
/// The header keeps room for a `ds64` chunk (a `JUNK` chunk until then),
/// so a recording that passes 4 GiB is finished as RF64 rather than refused.
///
/// A writer dropped without `finish` completes the file as `finish` does, with any
/// error lost: call `finish` to see it.
///
/// When a write fails (a full disk), the file is cut back to the blocks it holds whole
/// and [`frames`](Self::frames) drops to match, so finishing still leaves a file that
/// reads correctly up to the failure.
pub struct WavWriter {
    out: Output,
    path: PathBuf,
    channels: usize,
    sample_rate: u32,
    format: WavFormat,
    frames: u64,
    dither: Tpdf,
    /// TPDF dither at every integer depth.
    dither_all: bool,
    /// Metadata chunks before and after the audio.
    before: Vec<u8>,
    after: Vec<u8>,
    mask: Option<u32>,
    container: WavContainer,
    /// The header has the final sizes: nothing is left for `Drop` to do.
    finished: bool,
}

impl std::fmt::Debug for WavWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WavWriter")
            .field("path", &self.path)
            .field("channels", &self.channels)
            .field("frames", &self.frames)
            .finish()
    }
}

impl WavWriter {
    /// Creates `path` (replacing it) for `channels` channels at `sample_rate`.
    ///
    /// # Errors
    ///
    /// No channels, more than [`crate::MAX_CHANNELS`], a rate outside
    /// [`crate::SAMPLE_RATES`], or an I/O failure creating the file or writing its header.
    pub fn create(
        path: impl AsRef<Path>,
        channels: usize,
        sample_rate: u32,
        format: WavFormat,
    ) -> Result<Self, AudioIoError> {
        Self::create_with(
            path,
            channels,
            sample_rate,
            format,
            &Metadata::default(),
            WavContainer::Auto,
        )
    }

    /// [`create`](Self::create) with metadata (written as [`crate::write_wav_with`]
    /// writes it; the chunks that follow the audio are written by `finish`) and a
    /// container choice.
    ///
    /// # Errors
    ///
    /// As [`create`](Self::create).
    pub fn create_with(
        path: impl AsRef<Path>,
        channels: usize,
        sample_rate: u32,
        format: WavFormat,
        metadata: &Metadata,
        container: WavContainer,
    ) -> Result<Self, AudioIoError> {
        let path = path.as_ref();
        check(channels, sample_rate).in_file(path.display())?;
        let out = Output::create(path).in_file(path.display())?;
        Self::start(
            out,
            path,
            channels,
            sample_rate,
            format,
            metadata,
            container,
        )
    }

    /// Writes the first header to `out`. `channels` and `sample_rate` are checked.
    fn start(
        out: Output,
        path: &Path,
        channels: usize,
        sample_rate: u32,
        format: WavFormat,
        metadata: &Metadata,
        container: WavContainer,
    ) -> Result<Self, AudioIoError> {
        let (before, after) = crate::metadata::wav_chunks(metadata, sample_rate);
        let mut writer = Self {
            out,
            path: path.to_path_buf(),
            channels,
            sample_rate,
            format,
            frames: 0,
            dither: Tpdf::default(),
            dither_all: false,
            before,
            after,
            mask: metadata.channel_mask,
            container,
            finished: false,
        };
        let header = writer.header(0);
        writer.out.buffer().extend_from_slice(&header);
        writer.out.sync(0).map_err(|e| writer.error(e))?;
        Ok(writer)
    }

    fn error(&self, error: impl Into<AudioIoError>) -> AudioIoError {
        error.into().in_file(self.path.display())
    }

    /// The error for a write that failed, after cutting the file back to the blocks it
    /// holds whole.
    fn failed(&mut self, error: std::io::Error) -> AudioIoError {
        if let Ok(frames) = self.out.roll_back() {
            self.frames = frames;
        }
        self.error(error)
    }

    fn header(&self, frames: u64) -> Vec<u8> {
        self.header_with(frames, self.after.len() as u64)
    }

    fn header_with(&self, frames: u64, after_len: u64) -> Vec<u8> {
        wav_header(&Header {
            channels: self.channels,
            sample_rate: self.sample_rate,
            format: self.format,
            frames,
            before: &self.before,
            after_len,
            mask: self.mask,
            force_rf64: self.container == WavContainer::Rf64,
            reserve_ds64: true,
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

    /// Frames written so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Appends the frames in `channels` (one slice per channel, as many frames as the
    /// shortest holds; missing channels are silent, extra ones are ignored).
    ///
    /// # Errors
    ///
    /// An I/O failure; the file is cut back to the blocks it holds whole and
    /// [`frames`](Self::frames) drops to match.
    pub fn write<C: AsRef<[f32]>>(&mut self, channels: &[C]) -> Result<(), AudioIoError> {
        let frames = channels
            .iter()
            .map(|channel| channel.as_ref().len())
            .min()
            .unwrap_or(0);
        let silence = vec![
            0.0_f32;
            if channels.len() < self.channels {
                frames
            } else {
                0
            }
        ];
        let sources: Vec<&[f32]> = (0..self.channels)
            .map(|channel| {
                channels
                    .get(channel)
                    .map_or(&silence[..], |samples| &samples.as_ref()[..frames])
            })
            .collect();
        write_samples(
            self.out.buffer(),
            &sources,
            frames,
            self.format,
            false,
            &mut self.dither,
            self.dither_all,
        )
        .map_err(|e| self.error(e))?;
        self.frames += frames as u64;
        self.out.commit(self.frames).map_err(|e| self.failed(e))
    }

    /// TPDF dither (±1 LSB) before rounding, at every integer depth (`Pcm16 { dither:
    /// true }` is the 16-bit form of the same); for final exports to integer formats.
    pub fn set_dither(&mut self, dither: bool) {
        self.dither_all = dither;
    }

    /// See [`AudioWriter::flush`]. The metadata chunks that follow the audio are
    /// written by `finish`, not here.
    ///
    /// # Errors
    ///
    /// An I/O failure writing the blocks or rewriting the header.
    pub fn flush(&mut self) -> Result<(), AudioIoError> {
        self.sync_with_header(0)
    }

    /// Hands the buffered blocks to the file, then rewrites the header for the frames
    /// the file holds and `after_len` bytes of chunks after them. The header is
    /// rewritten even when the blocks didn't fit.
    fn sync_with_header(&mut self, after_len: u64) -> Result<(), AudioIoError> {
        let synced = self.out.sync(self.frames).map_err(|e| self.failed(e));
        let header = self.header_with(self.frames, after_len);
        let rewritten = self.out.rewrite_header(&header);
        synced.and(rewritten.map_err(|e| self.error(e)))
    }

    /// Pads, writes the chunks that follow the audio and the real sizes into the header
    /// (RF64 if the file passed 4 GiB), and closes the file. Returns the frames written.
    ///
    /// # Errors
    ///
    /// An I/O failure writing the audio, the trailing chunks or the header; the header
    /// still describes what the file holds.
    pub fn finish(mut self) -> Result<u64, AudioIoError> {
        self.complete()
    }

    fn complete(&mut self) -> Result<u64, AudioIoError> {
        self.finished = true;
        // The audio first, on its own: if the chunks that follow it don't fit, the file
        // is cut back to here and its header says it ends with the audio.
        let audio = self.out.sync(self.frames).map_err(|e| self.failed(e));
        let data = self.frames * (self.channels * self.format.bytes()) as u64;
        if data % 2 == 1 {
            self.out.buffer().push(0);
        }
        self.out.buffer().extend_from_slice(&self.after);
        let (tail, after_len) = match self.out.sync(self.frames) {
            Ok(()) => (Ok(()), self.after.len() as u64),
            Err(error) => (Err(self.failed(error)), 0),
        };
        let header = self.header_with(self.frames, after_len);
        let rewritten = self.out.rewrite_header(&header);
        audio
            .and(tail)
            .and(rewritten.map_err(|e| self.error(e)))
            .map(|()| self.frames)
    }
}

impl Drop for WavWriter {
    fn drop(&mut self) {
        if !self.finished {
            // Nobody is left to tell; `finish` is how a caller learns of an error.
            let _ = self.complete();
        }
    }
}

impl AudioWriter for WavWriter {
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
        WavWriter::flush(self)
    }
    fn finish_boxed(self: Box<Self>) -> Result<u64, AudioIoError> {
        self.finish()
    }
}

/// Which header a [`PcmWriter`] rewrites.
enum Container {
    /// AIFF: the metadata chunks.
    Aiff(Vec<u8>),
    Caf(Box<Metadata>),
}

/// The part of [`AiffWriter`] and [`CafWriter`] they share: a fixed-length header in
/// front of big-endian samples, rewritten with the real sizes on `flush` and `finish`.
struct PcmWriter {
    out: Output,
    path: PathBuf,
    channels: usize,
    sample_rate: u32,
    format: WavFormat,
    frames: u64,
    dither: Tpdf,
    dither_all: bool,
    container: Container,
    /// The header's length, which the sizes in it don't change.
    header_len: usize,
    /// The header has the final sizes: nothing is left for `Drop` to do.
    finished: bool,
}

impl PcmWriter {
    fn create(
        path: &Path,
        channels: usize,
        sample_rate: u32,
        format: WavFormat,
        container: Container,
    ) -> Result<Self, AudioIoError> {
        check(channels, sample_rate).in_file(path.display())?;
        if matches!(container, Container::Caf(_)) && format == WavFormat::Pcm8 {
            return Err(AudioIoError::unsupported(
                "8-bit CAF isn't supported (use 16 bits or more)",
            )
            .in_file(path.display()));
        }
        let out = Output::create(path).in_file(path.display())?;
        Self::start(out, path, channels, sample_rate, format, container)
    }

    /// Writes the first header to `out`. The arguments are checked.
    fn start(
        out: Output,
        path: &Path,
        channels: usize,
        sample_rate: u32,
        format: WavFormat,
        container: Container,
    ) -> Result<Self, AudioIoError> {
        let mut writer = Self {
            out,
            path: path.to_path_buf(),
            channels,
            sample_rate,
            format,
            frames: 0,
            dither: Tpdf::default(),
            dither_all: false,
            container,
            header_len: 0,
            finished: false,
        };
        let header = writer.header(0)?;
        writer.header_len = header.len();
        writer.out.buffer().extend_from_slice(&header);
        writer.out.sync(0).map_err(|e| writer.error(e))?;
        Ok(writer)
    }

    fn error(&self, error: impl Into<AudioIoError>) -> AudioIoError {
        error.into().in_file(self.path.display())
    }

    /// The error for a write that failed, after cutting the file back to the blocks it
    /// holds whole.
    fn failed(&mut self, error: std::io::Error) -> AudioIoError {
        if let Ok(frames) = self.out.roll_back() {
            self.frames = frames;
        }
        self.error(error)
    }

    fn header(&self, frames: u64) -> Result<Vec<u8>, AudioIoError> {
        match &self.container {
            Container::Aiff(chunks) => crate::aiff::aiff_header(
                self.channels,
                self.sample_rate,
                self.format,
                frames,
                chunks,
            ),
            Container::Caf(metadata) => Ok(crate::caf::caf_header(
                self.channels,
                self.sample_rate,
                self.format,
                frames,
                metadata,
            )),
        }
        .in_file(self.path.display())
    }

    fn write(&mut self, channels: &[&[f32]]) -> Result<(), AudioIoError> {
        let frames = channels.iter().map(|c| c.len()).min().unwrap_or(0);
        // An AIFF refuses to pass 4 GiB before anything is written.
        if matches!(self.container, Container::Aiff(_)) {
            let data = (self.frames + frames as u64)
                .saturating_mul((self.channels * self.format.bytes()) as u64);
            crate::aiff::form_size(self.header_len, data).in_file(self.path.display())?;
        }
        let silence = vec![
            0.0_f32;
            if channels.len() < self.channels {
                frames
            } else {
                0
            }
        ];
        let sources: Vec<&[f32]> = (0..self.channels)
            .map(|channel| {
                channels
                    .get(channel)
                    .map_or(&silence[..], |samples| &samples[..frames])
            })
            .collect();
        write_samples(
            self.out.buffer(),
            &sources,
            frames,
            self.format,
            true,
            &mut self.dither,
            self.dither_all,
        )
        .map_err(|e| self.error(e))?;
        self.frames += frames as u64;
        self.out.commit(self.frames).map_err(|e| self.failed(e))
    }

    /// Pads, writes the real sizes into the header and hands the file to the operating
    /// system; returns the frames written.
    fn finish(&mut self) -> Result<u64, AudioIoError> {
        self.finished = true;
        let audio = self.out.sync(self.frames).map_err(|e| self.failed(e));
        // AIFF chunks are padded to even sizes.
        if matches!(self.container, Container::Aiff(_)) && self.out.len() % 2 == 1 {
            self.out.buffer().push(0);
        }
        audio.and(self.flush()).map(|()| self.frames)
    }

    /// Hands the buffered blocks to the file, then rewrites the header for the frames
    /// the file holds. The header is rewritten even when the blocks didn't fit.
    fn flush(&mut self) -> Result<(), AudioIoError> {
        let synced = self.out.sync(self.frames).map_err(|e| self.failed(e));
        let header = self.header(self.frames)?;
        let rewritten = self.out.rewrite_header(&header);
        synced.and(rewritten.map_err(|e| self.error(e)))
    }
}

impl Drop for PcmWriter {
    fn drop(&mut self) {
        if !self.finished {
            // Nobody is left to tell; `finish` is how a caller learns of an error.
            let _ = self.finish();
        }
    }
}

macro_rules! pcm_writer {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        pub struct $name(PcmWriter);

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($name))
                    .field("path", &self.0.path)
                    .field("channels", &self.0.channels)
                    .field("frames", &self.0.frames)
                    .finish()
            }
        }

        impl $name {
            /// Appends the frames in `channels` (one slice per channel, as many frames
            /// as the shortest holds; missing channels are silent, extra ones ignored).
            ///
            /// # Errors
            ///
            /// An I/O failure (the file is cut back to the blocks it holds whole), or for
            /// an AIFF a write that would pass 4 GiB (refused before anything is written).
            pub fn write<C: AsRef<[f32]>>(&mut self, channels: &[C]) -> Result<(), AudioIoError> {
                let slices: Vec<&[f32]> = channels.iter().map(AsRef::as_ref).collect();
                self.0.write(&slices)
            }

            /// TPDF dither (±1 LSB) before rounding, at every integer depth.
            pub fn set_dither(&mut self, dither: bool) {
                self.0.dither_all = dither;
            }

            /// See [`AudioWriter::flush`].
            ///
            /// # Errors
            ///
            /// An I/O failure writing the blocks or rewriting the header.
            pub fn flush(&mut self) -> Result<(), AudioIoError> {
                self.0.flush()
            }

            /// Pads, writes the real sizes into the header and closes the file. Returns
            /// the frames written.
            ///
            /// # Errors
            ///
            /// An I/O failure writing the audio or the header.
            pub fn finish(mut self) -> Result<u64, AudioIoError> {
                self.0.finish()
            }
        }

        impl AudioWriter for $name {
            fn channel_count(&self) -> usize {
                self.0.channels
            }
            fn sample_rate(&self) -> u32 {
                self.0.sample_rate
            }
            fn frames(&self) -> u64 {
                self.0.frames
            }
            fn write_block(&mut self, channels: &[&[f32]]) -> Result<(), AudioIoError> {
                self.0.write(channels)
            }
            fn flush(&mut self) -> Result<(), AudioIoError> {
                $name::flush(self)
            }
            fn finish_boxed(self: Box<Self>) -> Result<u64, AudioIoError> {
                (*self).finish()
            }
        }
    };
}

pcm_writer!(
    /// An AIFF (AIFF-C for floats) written a block at a time, with [`write_aiff`]'s
    /// metadata; the sizes are filled in by [`finish`](Self::finish) (or
    /// [`flush`](Self::flush), or when the writer is dropped, which loses any error).
    /// Up to 4 GiB: a write that would pass it is refused. After a failed write the
    /// file is cut back to the blocks it holds whole, as [`WavWriter`]'s is. **Not
    /// real-time safe.**
    ///
    /// [`write_aiff`]: crate::write_aiff
    AiffWriter
);

pcm_writer!(
    /// A linear PCM CAF written a block at a time, with [`write_caf`]'s metadata, no
    /// length limit; the sizes are filled in by [`finish`](Self::finish) (or
    /// [`flush`](Self::flush), or when the writer is dropped, which loses any error).
    /// After a failed write the file is cut back to the blocks it holds whole, as
    /// [`WavWriter`]'s is. **Not real-time safe.**
    ///
    /// [`write_caf`]: crate::write_caf
    CafWriter
);

impl AiffWriter {
    /// Creates `path` (replacing it).
    ///
    /// # Errors
    ///
    /// No channels, more than [`crate::MAX_CHANNELS`], a rate outside
    /// [`crate::SAMPLE_RATES`], metadata too large for an AIFF header, or an I/O failure.
    pub fn create(
        path: impl AsRef<Path>,
        channels: usize,
        sample_rate: u32,
        format: WavFormat,
        metadata: &Metadata,
    ) -> Result<Self, AudioIoError> {
        let chunks = crate::metadata::aiff_chunks(metadata);
        PcmWriter::create(
            path.as_ref(),
            channels,
            sample_rate,
            format,
            Container::Aiff(chunks),
        )
        .map(Self)
    }
}

impl CafWriter {
    /// Creates `path` (replacing it).
    ///
    /// # Errors
    ///
    /// No channels, more than [`crate::MAX_CHANNELS`], a rate outside
    /// [`crate::SAMPLE_RATES`], [`WavFormat::Pcm8`], or an I/O failure.
    pub fn create(
        path: impl AsRef<Path>,
        channels: usize,
        sample_rate: u32,
        format: WavFormat,
        metadata: &Metadata,
    ) -> Result<Self, AudioIoError> {
        PcmWriter::create(
            path.as_ref(),
            channels,
            sample_rate,
            format,
            Container::Caf(Box::new(metadata.clone())),
        )
        .map(Self)
    }
}

/// How long the writer's thread sleeps when there's nothing to write.
const IDLE: Duration = Duration::from_millis(5);
/// Frames the writer's thread writes at a time.
const CHUNK: usize = 4096;

/// Records from the audio thread: [`push`](Self::push) copies a block into a ring
/// (real-time safe: no locks, allocation or I/O) and a thread of its own writes it to an
/// [`AudioWriter`] ([`WavWriter`], [`AiffWriter`] or [`CafWriter`]).
/// [`finish`](Self::finish) (off the audio thread) writes what's left and closes the
/// file.
///
/// If the thread falls behind and the ring fills, `push` keeps what fits and counts the
/// rest as [`dropped`](Self::dropped): a recording with a gap, never a blocked audio
/// thread. A few seconds of ring is plenty for a local disk.
///
/// If writing fails (a full disk), the thread completes the file with what it wrote so far
/// and stops; [`failed`](Self::failed) turns true, later pushes count as dropped once the
/// ring fills, and `finish` returns the error.
///
/// [`flush_every`](Self::flush_every) has the thread [flush](AudioWriter::flush) the
/// file at an interval, so a crash loses at most that much of the recording.
pub struct ThreadedWriter {
    inner: Arc<WriterShared>,
    ring: AudioProducer,
    worker: Option<JoinHandle<Result<u64, AudioIoError>>>,
}

struct WriterShared {
    stop: AtomicBool,
    dropped: AtomicU64,
    /// Writing failed; the file was completed with what was written before the error.
    failed: AtomicBool,
    /// Frames between flushes (0: only at the end).
    flush_every: AtomicU64,
}

impl std::fmt::Debug for ThreadedWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadedWriter")
            .field("dropped", &self.dropped())
            .finish()
    }
}

impl ThreadedWriter {
    /// Creates a WAV and starts the writing thread, with room for `buffer_frames`
    /// frames between them. Not real-time safe.
    ///
    /// # Errors
    ///
    /// As [`WavWriter::create`], and [`ErrorKind::Thread`](crate::ErrorKind::Thread) when
    /// the thread can't be spawned.
    pub fn create_wav(
        path: impl AsRef<Path>,
        channels: usize,
        sample_rate: u32,
        format: WavFormat,
        buffer_frames: usize,
    ) -> Result<Self, AudioIoError> {
        let writer = WavWriter::create(path, channels, sample_rate, format)?;
        Self::start(Box::new(writer), buffer_frames)
    }

    /// Records through any [`AudioWriter`] (a [`WavWriter::create_with`] for metadata or a
    /// container choice, say), with room for `buffer_frames` frames. Not real-time safe.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Thread`](crate::ErrorKind::Thread) when the thread can't be spawned.
    pub fn new(
        writer: impl AudioWriter + 'static,
        buffer_frames: usize,
    ) -> Result<Self, AudioIoError> {
        Self::start(Box::new(writer), buffer_frames)
    }

    /// [`new`](Self::new) for a writer chosen at run time (a format picked by the user).
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn from_boxed(
        writer: Box<dyn AudioWriter>,
        buffer_frames: usize,
    ) -> Result<Self, AudioIoError> {
        Self::start(writer, buffer_frames)
    }

    fn start(mut writer: Box<dyn AudioWriter>, buffer_frames: usize) -> Result<Self, AudioIoError> {
        let channels = writer.channel_count();
        let (ring, mut queued) = audio_ring(buffer_frames.max(CHUNK), channels);
        let inner = Arc::new(WriterShared {
            stop: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            failed: AtomicBool::new(false),
            flush_every: AtomicU64::new(0),
        });
        let shared = inner.clone();
        let worker = std::thread::Builder::new()
            .name("nova-writer".into())
            .spawn(move || {
                let mut chunk = vec![vec![0.0_f32; CHUNK]; channels];
                let mut since_flush = 0u64;
                loop {
                    // Read `stop` first: everything pushed before it is in the ring.
                    let stopping = shared.stop.load(Ordering::Acquire);
                    let count = queued.pop(&mut chunk, CHUNK);
                    if count > 0 {
                        let block: Vec<&[f32]> =
                            chunk.iter().map(|channel| &channel[..count]).collect();
                        let every = shared.flush_every.load(Ordering::Relaxed);
                        since_flush += count as u64;
                        let mut result = writer.write_block(&block);
                        if result.is_ok() && every > 0 && since_flush >= every {
                            since_flush = 0;
                            result = writer.flush();
                        }
                        if let Err(error) = result {
                            shared.failed.store(true, Ordering::Release);
                            // Complete the header for what is already on disk, so the
                            // file doesn't say it's empty.
                            return Err(AudioIoError::incomplete(error, writer.finish_boxed()));
                        }
                    } else if stopping {
                        return writer.finish_boxed();
                    } else {
                        std::thread::sleep(IDLE);
                    }
                }
            })
            .map_err(|error| {
                AudioIoError::thread(format!("can't start the writing thread: {error}"))
            })?;
        Ok(Self {
            inner,
            ring,
            worker: Some(worker),
        })
    }

    /// Has the writing thread [flush](AudioWriter::flush) the file every `frames`
    /// frames (0, the default: only when it finishes). `[audio-thread]`
    pub fn flush_every(&self, frames: u64) {
        self.inner.flush_every.store(frames, Ordering::Relaxed);
    }

    /// Queues the frames in `channels` (one slice per channel, as many frames as the
    /// shortest holds) and returns how many fitted; the rest count as dropped.
    /// `[audio-thread]`
    ///
    /// Takes `&mut self` because the ring has a single producer.
    pub fn push<C: AsRef<[f32]>>(&mut self, channels: &[C]) -> usize {
        let frames = channels
            .iter()
            .map(|channel| channel.as_ref().len())
            .min()
            .unwrap_or(0);
        let written = self.ring.push(channels, frames);
        if written < frames {
            self.inner
                .dropped
                .fetch_add((frames - written) as u64, Ordering::Relaxed);
        }
        written
    }

    /// Frames lost because the ring was full. `[audio-thread]`
    pub fn dropped(&self) -> u64 {
        self.inner.dropped.load(Ordering::Relaxed)
    }

    /// Writing failed and the thread stopped; [`finish`](Self::finish) returns the error.
    /// The file holds what was written before it. `[audio-thread]`
    pub fn failed(&self) -> bool {
        self.inner.failed.load(Ordering::Acquire)
    }

    /// Writes what's queued, completes the file and returns its length in frames. Not
    /// real-time safe (it waits for the thread).
    ///
    /// # Errors
    ///
    /// - What the writer's [`finish_boxed`](AudioWriter::finish_boxed) returned.
    /// - [`ErrorKind::Incomplete`](crate::ErrorKind::Incomplete) when writing failed
    ///   earlier: the error, and how completing the file went.
    /// - [`ErrorKind::Thread`](crate::ErrorKind::Thread) when the thread panicked.
    pub fn finish(mut self) -> Result<u64, AudioIoError> {
        self.stop()
    }

    fn stop(&mut self) -> Result<u64, AudioIoError> {
        self.inner.stop.store(true, Ordering::Release);
        match self.worker.take() {
            Some(worker) => worker
                .join()
                .map_err(|_| AudioIoError::thread("the writing thread panicked"))?,
            None => Ok(0),
        }
    }
}

impl Drop for ThreadedWriter {
    /// Dropping finishes the file too (errors are lost: call `finish` to see them).
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests;
