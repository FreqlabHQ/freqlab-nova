//! [`SubsectionReader`]: part of a file read as if it were the whole file.

use crate::AudioStream;
use crate::error::AudioIoError;

/// The frames `start..start + length` of an [`AudioStream`], seen as a file of their
/// own: positions, seeks, [`frames`](Self::frames) and the level searches are relative
/// to `start`, and reads stop at the end of the section. **Not real-time safe** (it
/// decodes; run it on a background thread, as [`AudioStream`]).
#[derive(Debug)]
pub struct SubsectionReader {
    stream: AudioStream,
    start: u64,
    length: u64,
    /// Relative to `start`.
    position: u64,
}

impl SubsectionReader {
    /// The section of `stream` from `start`, `length` frames long (cut at the file's end
    /// when its length is known). Seeks the stream to `start`.
    ///
    /// # Errors
    ///
    /// As [`AudioStream::seek`] to `start`.
    pub fn new(mut stream: AudioStream, start: u64, length: u64) -> Result<Self, AudioIoError> {
        let length = match stream.frames() {
            Some(frames) => length.min(frames.saturating_sub(start)),
            None => length,
        };
        stream.seek(start)?;
        Ok(Self {
            stream,
            start,
            length,
            position: 0,
        })
    }

    /// Channels in the file.
    pub fn channel_count(&self) -> usize {
        self.stream.channel_count()
    }

    /// Sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.stream.sample_rate()
    }

    /// Frames in the section.
    pub fn frames(&self) -> u64 {
        self.length
    }

    /// Where the section starts in the file.
    pub fn start(&self) -> u64 {
        self.start
    }

    /// The frame (from the section's start) the next read returns.
    pub fn position(&self) -> u64 {
        self.position
    }

    /// True once the section's end has been read (or the file ended first).
    pub fn is_finished(&self) -> bool {
        self.position >= self.length || self.stream.is_finished()
    }

    /// Reads the next frames into `out` (one buffer per channel); stops at the section's
    /// end. Returns the frames read; the rest of `out` is silence.
    ///
    /// # Errors
    ///
    /// As [`AudioStream::read`].
    pub fn read<C: AsMut<[f32]>>(&mut self, out: &mut [C]) -> Result<usize, AudioIoError> {
        let wanted = out
            .iter_mut()
            .map(|channel| channel.as_mut().len())
            .min()
            .unwrap_or(0);
        let left = self.length.saturating_sub(self.position).min(wanted as u64) as usize;
        let mut views: Vec<&mut [f32]> = out.iter_mut().map(|c| &mut c.as_mut()[..left]).collect();
        let got = self.stream.read(&mut views)?;
        for channel in out.iter_mut() {
            channel.as_mut()[got..wanted].fill(0.0);
        }
        self.position += got as u64;
        Ok(got)
    }

    /// Moves to `frame` of the section (at or past its end finishes it).
    ///
    /// # Errors
    ///
    /// As [`AudioStream::seek`].
    pub fn seek(&mut self, frame: u64) -> Result<(), AudioIoError> {
        let frame = frame.min(self.length);
        self.stream.seek(self.start + frame)?;
        self.position = frame;
        Ok(())
    }

    /// [`AudioStream::read_max_levels`] within the section (`start` relative to it;
    /// the range is cut at its end).
    ///
    /// # Errors
    ///
    /// As [`AudioStream::read_max_levels`], or seeking back to the section's position
    /// afterwards.
    pub fn read_max_levels(
        &mut self,
        start: u64,
        frames: u64,
    ) -> Result<Vec<(f32, f32)>, AudioIoError> {
        let start = start.min(self.length);
        let frames = frames.min(self.length - start);
        let levels = self.stream.read_max_levels(self.start + start, frames);
        self.seek(self.position)?;
        levels
    }

    /// [`AudioStream::search_for_level`] within the section: `start` relative to it, the
    /// search cut at its edges, the result relative to it.
    ///
    /// # Errors
    ///
    /// As [`AudioStream::search_for_level`], or seeking back to the section's position
    /// afterwards.
    pub fn search_for_level(
        &mut self,
        start: u64,
        frames: i64,
        min_magnitude: f32,
        max_magnitude: f32,
        min_consecutive: usize,
    ) -> Result<Option<u64>, AudioIoError> {
        let start = start.min(self.length);
        let frames = if frames >= 0 {
            frames.min((self.length - start).min(i64::MAX as u64) as i64)
        } else {
            frames.max(-(start.min(i64::MAX as u64) as i64))
        };
        let found = self.stream.search_for_level(
            self.start + start,
            frames,
            min_magnitude,
            max_magnitude,
            min_consecutive,
        );
        self.seek(self.position)?;
        Ok(found?.map(|frame| frame - self.start))
    }

    /// The stream back.
    pub fn into_inner(self) -> AudioStream {
        self.stream
    }
}
