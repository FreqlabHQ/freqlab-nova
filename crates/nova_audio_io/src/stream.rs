//! Streaming long files from disk, a chunk at a time, instead of decoding them whole.

use crate::error::{AudioIoError, InFile};
use std::path::{Path, PathBuf};

use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{SeekMode, SeekTo};
use symphonia::core::units::Timestamp;

use crate::MAX_CHANNELS;
use crate::load::{Opened, audio_frames, caught, first_frame, open_track};

/// Where the frames come from: symphonia, or the Opus decoder.
enum Backend {
    Symphonia(Opened),
    #[cfg(feature = "opus")]
    Opus(Box<crate::opus::OpusSource>),
}

/// Opens `path` with the backend its contents need.
fn open_backend(path: &Path) -> Result<Backend, AudioIoError> {
    #[cfg(feature = "opus")]
    if crate::formats::detect_format(path)? == Some(crate::FileFormat::Opus) {
        let name = path.display().to_string();
        let file = std::fs::File::open(path).in_file(&name)?;
        let source = crate::load::guard_decoder(&name, || {
            crate::opus::OpusSource::open(Box::new(std::io::BufReader::new(file)), &name)
        })?;
        return Ok(Backend::Opus(Box::new(source)));
    }
    open_track(path).map(Backend::Symphonia)
}

/// A file decoded on demand: [`read`] returns the next frames, [`seek`] jumps. For disk
/// streaming of files too long to hold in memory (long samples, backing tracks).
///
/// **Not real-time safe**: it reads the disk, decodes and allocates. Run it on a
/// background thread (or `Block::spawn_task` → `Dsp::run_task`) that keeps a ring buffer
/// ahead of the playback position; the audio thread only reads that ring buffer.
///
/// Memory stays bounded by one decoded packet, so unlike [`crate::load()`] there is no
/// length limit; the rate and channel limits are the same. A stream whose channel count
/// or rate changes mid-file (chained Ogg) ends there.
///
/// [`read`]: AudioStream::read
/// [`seek`]: AudioStream::seek
pub struct AudioStream {
    backend: Backend,
    channels: usize,
    /// The latest decoded packet, interleaved.
    samples: Vec<f32>,
    /// Opus: the frame the next decoded packet starts at.
    #[cfg(feature = "opus")]
    opus_next: u64,
    /// Decoded samples in `samples`, and how many of them have been returned.
    buffered: usize,
    cursor: usize,
    /// The frame the next `read` starts at.
    position: u64,
    /// After a seek: the timestamp to start returning frames from.
    seek_target: Option<u64>,
    finished: bool,
    /// A decoder panicked: whatever it holds is in no known state, and the next seek
    /// opens the file afresh.
    poisoned: bool,
    name: String,
    path: PathBuf,
}

impl std::fmt::Debug for AudioStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioStream")
            .field("file", &self.name)
            .field("channels", &self.channels)
            .field("sample_rate", &self.sample_rate())
            .field("position", &self.position)
            .finish()
    }
}

impl AudioStream {
    /// Opens a file and decodes its first packet (so a file that can't be decoded fails
    /// here, and the channel count is known).
    ///
    /// # Errors
    ///
    /// As [`crate::load()`] for a file that can't be opened, probed or decoded; and
    /// [`ErrorKind::Malformed`](crate::ErrorKind::Malformed) for one with no audio.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, AudioIoError> {
        let path = path.as_ref();
        let backend = open_backend(path)?;
        let mut stream = Self {
            backend,
            channels: 0,
            samples: Vec::new(),
            #[cfg(feature = "opus")]
            opus_next: 0,
            buffered: 0,
            cursor: 0,
            position: 0,
            seek_target: None,
            finished: false,
            poisoned: false,
            name: path.display().to_string(),
            path: path.to_path_buf(),
        };
        if !stream.decode_next_guarded()? {
            return Err(AudioIoError::malformed("no audio").in_file(&stream.name));
        }
        Ok(stream)
    }

    /// Channels in the file.
    pub fn channel_count(&self) -> usize {
        self.channels
    }

    /// Sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        match &self.backend {
            Backend::Symphonia(opened) => opened.sample_rate,
            #[cfg(feature = "opus")]
            Backend::Opus(_) => crate::opus::RATE,
        }
    }

    /// Frames in the file, if its header says (WAV, AIFF and FLAC do; MP3 and Ogg may
    /// not; Opus files that can be seeked to their end do). Untrusted: a damaged file
    /// may end sooner.
    pub fn frames(&self) -> Option<u64> {
        match &self.backend {
            Backend::Symphonia(opened) => opened.frames,
            #[cfg(feature = "opus")]
            Backend::Opus(source) => source.frames,
        }
    }

    /// Bits per sample of the source, when its format has them (PCM, FLAC, ALAC; not
    /// MP3, AAC, Vorbis or Opus).
    pub fn bits_per_sample(&self) -> Option<u32> {
        match &self.backend {
            Backend::Symphonia(opened) => opened.bits_per_sample,
            #[cfg(feature = "opus")]
            Backend::Opus(_) => None,
        }
    }

    /// The codec's short name: `pcm_s16le`, `pcm_f32le`, `flac`, `alac`, `aac`, `mp3`,
    /// `vorbis`, `opus`...
    pub fn codec(&self) -> &'static str {
        match &self.backend {
            Backend::Symphonia(opened) => opened.codec,
            #[cfg(feature = "opus")]
            Backend::Opus(_) => "opus",
        }
    }

    /// The file's text tags: ID3 frames of MP3s, Vorbis comments of Ogg Vorbis, Opus
    /// and FLAC files, MP4 atoms, WAV `INFO`, named as
    /// [`crate::Metadata::info`] ids where one fits (`INAM` title, `IART` artist…) and by
    /// their own key otherwise. [`crate::read_metadata`] has the rest (loops, cues,
    /// Broadcast WAV) without opening a decoder.
    pub fn tags(&self) -> &[(String, String)] {
        match &self.backend {
            Backend::Symphonia(opened) => &opened.tags,
            #[cfg(feature = "opus")]
            Backend::Opus(source) => &source.tags,
        }
    }

    /// The frame the next [`read`](AudioStream::read) starts at.
    pub fn position(&self) -> u64 {
        self.position
    }

    /// True once the end of the file has been read.
    pub fn is_finished(&self) -> bool {
        self.finished && self.cursor >= self.buffered
    }

    /// Decodes the next frames into `out` (one buffer per channel; it reads as many
    /// frames as the shortest buffer holds) and returns how many it wrote: fewer than
    /// asked only at the end of the file, 0 after it. Buffers past the file's channels,
    /// and frames past the end, are zero-filled; channels past `out` are dropped.
    ///
    /// # Errors
    ///
    /// The file couldn't be read, or the decoder failed on it (a damaged file); the
    /// frames already written to `out` are lost with the count.
    pub fn read<C: AsMut<[f32]>>(&mut self, out: &mut [C]) -> Result<usize, AudioIoError> {
        let wanted = out
            .iter_mut()
            .map(|channel| channel.as_mut().len())
            .min()
            .unwrap_or(0);
        let mut written = 0;
        while written < wanted {
            if self.cursor >= self.buffered {
                if self.finished || !self.decode_next_guarded()? {
                    break;
                }
                continue;
            }
            let available = (self.buffered - self.cursor) / self.channels;
            let count = available.min(wanted - written);
            let samples = &self.samples[self.cursor..self.cursor + count * self.channels];
            for (c, channel) in out.iter_mut().enumerate() {
                let target = &mut channel.as_mut()[written..written + count];
                if c < self.channels {
                    for (value, frame) in target.iter_mut().zip(samples.chunks_exact(self.channels))
                    {
                        *value = frame[c];
                    }
                } else {
                    target.fill(0.0);
                }
            }
            self.cursor += count * self.channels;
            self.position += count as u64;
            written += count;
        }
        for channel in out.iter_mut() {
            channel.as_mut()[written..wanted].fill(0.0);
        }
        Ok(written)
    }

    /// Moves to `frame`; the next [`read`](AudioStream::read) starts there. Sample-
    /// accurate for WAV, AIFF and FLAC; lossy formats land within their decoder's
    /// accuracy. Seeking at or past a known end finishes the stream. Seeking backwards
    /// in a compressed file reopens it (the header is probed again).
    ///
    /// After a failed seek the stream is finished (reads return nothing) rather than
    /// somewhere unknown: seek again to recover. A seek after a decoder failed on the file
    /// ("damaged file") opens it again.
    ///
    /// # Errors
    ///
    /// The file couldn't be reopened or read, the format couldn't seek there (`frame`
    /// past `i64::MAX` is [`ErrorKind::OutOfRange`](crate::ErrorKind::OutOfRange)), or the
    /// decoder failed on the file.
    pub fn seek(&mut self, frame: u64) -> Result<(), AudioIoError> {
        let result = caught(|| self.try_seek(frame)).unwrap_or_else(|| {
            self.poisoned = true;
            Err(AudioIoError::damaged(&self.name))
        });
        if result.is_err() {
            self.finished = true;
        }
        result
    }

    fn try_seek(&mut self, frame: u64) -> Result<(), AudioIoError> {
        self.cursor = 0;
        self.buffered = 0;
        let reopened = self.poisoned;
        if reopened {
            self.backend = open_backend(&self.path)?;
            #[cfg(feature = "opus")]
            {
                self.opus_next = 0;
            }
            self.poisoned = false;
        }
        if let Some(frames) = self.frames().filter(|&frames| frame >= frames) {
            self.position = frames;
            self.finished = true;
            return Ok(());
        }
        // A file just opened is at its start: nothing to go back over.
        let rewind = !reopened && (self.finished || frame < self.position);
        match &mut self.backend {
            Backend::Symphonia(opened) => {
                if rewind && !opened.seeks_back_in_place() {
                    *opened = open_track(&self.path)?;
                }
                let ts = i64::try_from(frame)
                    .map_err(|_| AudioIoError::out_of_range(frame).in_file(&self.name))?;
                let seeked = opened
                    .format
                    .seek(
                        SeekMode::Accurate,
                        SeekTo::Timestamp {
                            ts: Timestamp::new(ts),
                            track_id: opened.track_id,
                        },
                    )
                    .in_file(&self.name)?;
                opened.decoder.reset();
                self.seek_target = Some(u64::try_from(seeked.required_ts.get()).unwrap_or(0));
            }
            // Opus pages carry no index: rewind if needed and decode up to the frame.
            #[cfg(feature = "opus")]
            Backend::Opus(source) => {
                if rewind || frame < self.opus_next {
                    source.rewind().in_file(&self.name)?;
                    self.opus_next = 0;
                }
                self.seek_target = Some(frame);
            }
        }
        self.position = frame;
        self.finished = false;
        Ok(())
    }

    /// [`decode_next`](Self::decode_next) with a decoder's panic caught. A decoder that
    /// panicked has unknown state, so the stream ends there and the next seek opens the
    /// file afresh.
    fn decode_next_guarded(&mut self) -> Result<bool, AudioIoError> {
        caught(|| self.decode_next()).unwrap_or_else(|| {
            self.finished = true;
            self.poisoned = true;
            Err(AudioIoError::damaged(&self.name))
        })
    }

    /// Decodes the next packet into the buffer. False at the end of the stream.
    fn decode_next(&mut self) -> Result<bool, AudioIoError> {
        #[cfg(feature = "opus")]
        if let Backend::Opus(source) = &mut self.backend {
            let count = source.channel_count();
            return loop {
                let Some(samples) = source.next().in_file(&self.name)? else {
                    self.finished = true;
                    break Ok(false);
                };
                self.channels = count;
                let frames = samples.len() / count;
                let start = self.opus_next;
                self.opus_next += frames as u64;
                let skip = self.seek_target.map_or(0, |target| {
                    (target.saturating_sub(start) as usize).min(frames)
                });
                if skip == frames {
                    continue;
                }
                self.seek_target = None;
                self.samples.clear();
                self.samples.extend_from_slice(samples);
                self.buffered = frames * count;
                self.cursor = skip * count;
                break Ok(true);
            };
        }
        #[cfg_attr(
            not(feature = "opus"),
            expect(
                irrefutable_let_patterns,
                reason = "symphonia is the only backend without the `opus` feature"
            )
        )]
        let Backend::Symphonia(opened) = &mut self.backend else {
            return Ok(false);
        };
        loop {
            let packet = match opened.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) | Err(SymphoniaError::ResetRequired) => {
                    self.finished = true;
                    return Ok(false);
                }
                Err(SymphoniaError::IoError(error))
                    if error.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    self.finished = true;
                    return Ok(false);
                }
                Err(error) => return Err(AudioIoError::from(error).in_file(&self.name)),
            };
            if packet.track_id != opened.track_id {
                continue;
            }
            let decoded = match opened.decoder.decode(&packet) {
                Ok(decoded) => decoded,
                // A damaged packet: skip it, as players do.
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(error) => return Err(AudioIoError::from(error).in_file(&self.name)),
            };
            let spec = decoded.spec();
            let count = spec.channels().count();
            if count == 0 || count > MAX_CHANNELS {
                return Err(
                    AudioIoError::unsupported(format!("{count} channels")).in_file(&self.name)
                );
            }
            if self.channels == 0 {
                self.channels = count;
            } else if count != self.channels || spec.rate() != opened.sample_rate {
                self.finished = true;
                return Ok(false);
            }
            let range = audio_frames(&packet, decoded.frames());
            let frames = range.len();
            // After a seek, drop what comes before the target.
            let mut skip = 0;
            if let Some(target) = self.seek_target {
                let start = first_frame(&packet);
                let ahead = i64::try_from(target)
                    .unwrap_or(i64::MAX)
                    .saturating_sub(start);
                skip = usize::try_from(ahead).unwrap_or(0).min(frames);
                if skip < frames {
                    self.seek_target = None;
                }
            }
            if skip == frames {
                continue;
            }
            decoded
                .slice(range.start + skip..range.end)
                .copy_to_vec_interleaved(&mut self.samples);
            self.buffered = self.samples.len();
            self.cursor = 0;
            return Ok(true);
        }
    }

    /// Reads `out`'s length of frames from `start`: seeks first unless the stream is
    /// already there. Returns the frames that came from the file; the rest of `out` is
    /// silence.
    ///
    /// # Errors
    ///
    /// As [`seek`](Self::seek) and [`read`](Self::read).
    pub fn read_range<C: AsMut<[f32]>>(
        &mut self,
        start: u64,
        out: &mut [C],
    ) -> Result<usize, AudioIoError> {
        if start != self.position || self.is_finished() {
            self.seek(start)?;
        }
        self.read(out)
    }

    /// The lowest and highest sample of each channel over `frames` frames from `start`
    /// (`(0, 0)` for channels with nothing there). Reads through the range (allocating
    /// a block to read into): not real-time safe.
    ///
    /// # Errors
    ///
    /// As [`read_range`](Self::read_range).
    pub fn read_max_levels(
        &mut self,
        start: u64,
        frames: u64,
    ) -> Result<Vec<(f32, f32)>, AudioIoError> {
        let channels = self.channels.max(1);
        let mut levels = vec![(f32::INFINITY, f32::NEG_INFINITY); channels];
        let mut block = vec![vec![0.0_f32; LEVEL_BLOCK]; channels];
        let mut left = frames;
        let mut first = true;
        while left > 0 {
            let want = (left.min(LEVEL_BLOCK as u64)) as usize;
            let mut views: Vec<&mut [f32]> = block.iter_mut().map(|c| &mut c[..want]).collect();
            let got = if first {
                first = false;
                self.read_range(start, &mut views)?
            } else {
                self.read(&mut views)?
            };
            for (level, channel) in levels.iter_mut().zip(&block) {
                let (low, high) = nova_dsp::buffer::min_max(&channel[..got]);
                if got > 0 {
                    *level = (level.0.min(low), level.1.max(high));
                }
            }
            if got < want {
                break;
            }
            left -= got as u64;
        }
        Ok(levels
            .into_iter()
            .map(|(low, high)| if low > high { (0.0, 0.0) } else { (low, high) })
            .collect())
    }

    /// The first frame of a run of at least `min_consecutive` frames in which some
    /// channel's magnitude is within `min_magnitude..=max_magnitude`, searching
    /// `frames` frames from `start`: forwards for a positive count, backwards (from
    /// `start - 1` down) for a negative one. `None` when no run is found. Reads through
    /// the range: not real-time safe.
    ///
    /// # Errors
    ///
    /// As [`read_range`](Self::read_range).
    pub fn search_for_level(
        &mut self,
        start: u64,
        frames: i64,
        min_magnitude: f32,
        max_magnitude: f32,
        min_consecutive: usize,
    ) -> Result<Option<u64>, AudioIoError> {
        let channels = self.channels.max(1);
        let needed = min_consecutive.max(1);
        let mut block = vec![vec![0.0_f32; LEVEL_BLOCK]; channels];
        let mut position = start;
        let mut left = frames.unsigned_abs();
        let backwards = frames < 0;
        let mut consecutive = 0usize;
        let mut first_match = None;
        while left > 0 {
            let count = left.min(LEVEL_BLOCK as u64) as usize;
            let block_start = if backwards {
                let Some(block_start) = position.checked_sub(count as u64) else {
                    // Nothing before the start of the file.
                    if position == 0 {
                        break;
                    }
                    left = position;
                    continue;
                };
                block_start
            } else {
                position
            };
            if self.frames().is_some_and(|end| block_start >= end) {
                break;
            }
            let mut views: Vec<&mut [f32]> = block.iter_mut().map(|c| &mut c[..count]).collect();
            let got = self.read_range(block_start, &mut views)?;
            for step in 0..count {
                let index = if backwards { count - 1 - step } else { step };
                let frame = block_start + index as u64;
                let matches = index < got
                    && block.iter().any(|channel| {
                        let magnitude = channel[index].abs();
                        min_magnitude <= magnitude && magnitude <= max_magnitude
                    });
                if matches {
                    let first = *first_match.get_or_insert(frame);
                    consecutive += 1;
                    if consecutive >= needed {
                        return Ok(Some(first));
                    }
                } else {
                    consecutive = 0;
                    first_match = None;
                }
            }
            if !backwards && got < count {
                break;
            }
            position = if backwards {
                block_start
            } else {
                block_start + count as u64
            };
            left -= count as u64;
        }
        Ok(None)
    }
}

/// Frames [`AudioStream::read_max_levels`] and [`AudioStream::search_for_level`] read
/// at a time.
const LEVEL_BLOCK: usize = 4096;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioFile, WavFormat, write_wav};

    fn wav_of(path: &Path, value: f32) {
        let file = AudioFile {
            channels: vec![vec![value; 4_096]],
            sample_rate: 48_000,
        };
        write_wav(path, &file, WavFormat::Float32).unwrap();
    }

    fn first_sample(stream: &mut AudioStream) -> f32 {
        let mut out = [[0.0_f32; 16]];
        assert_eq!(stream.read(&mut out).unwrap(), 16);
        out[0][0]
    }

    #[test]
    fn a_seek_after_a_decoder_failed_opens_the_file_again() {
        let dir = nova_files::PrivateTempDir::new("nova-audio-io-poisoned").unwrap();
        let path = dir.path().join("tone.wav");
        wav_of(&path, 0.25);
        let mut stream = AudioStream::open(&path).unwrap();
        assert_eq!(first_sample(&mut stream), 0.25);

        // Another file under the same name: the open reader still holds the first one,
        // and a PCM reader seeks back in place, so only a reader opened anew sees it.
        let next = dir.path().join("next.wav");
        wav_of(&next, 0.5);
        std::fs::rename(&next, &path).unwrap();
        stream.seek(0).unwrap();
        assert_eq!(first_sample(&mut stream), 0.25, "the same reader");

        // What a decoder's panic leaves behind.
        stream.finished = true;
        stream.poisoned = true;
        stream.seek(0).unwrap();
        assert!(!stream.poisoned);
        assert_eq!(first_sample(&mut stream), 0.5, "a reader opened anew");
        stream.seek(1_000).unwrap();
        assert_eq!(stream.position, 1_000);
        assert_eq!(first_sample(&mut stream), 0.5);
    }
}
