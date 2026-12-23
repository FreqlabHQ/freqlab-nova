//! Waveform overviews: the minimum and maximum of every few hundred frames, built once
//! (streaming, so long files stay cheap) and drawn at any zoom.

use crate::error::AudioIoError;
use std::path::Path;

use crate::AudioStream;

/// Per-channel `(min, max)` of every `frames_per_bucket` frames. Building one reads or
/// decodes the whole file: do it on a background thread, then hand the result to the
/// editor (`Block::set_data`, say) and draw [`view`](Self::view)s of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Thumbnail {
    frames_per_bucket: usize,
    frames: u64,
    sample_rate: u32,
    channels: Vec<Vec<(f32, f32)>>,
}

impl Thumbnail {
    /// From samples in memory (one slice per channel; the shortest sets the length).
    pub fn from_channels<C: AsRef<[f32]>>(
        channels: &[C],
        sample_rate: u32,
        frames_per_bucket: usize,
    ) -> Self {
        let frames_per_bucket = frames_per_bucket.max(1);
        let frames = channels
            .iter()
            .map(|channel| channel.as_ref().len())
            .min()
            .unwrap_or(0);
        let channels = channels
            .iter()
            .map(|channel| {
                channel.as_ref()[..frames]
                    .chunks(frames_per_bucket)
                    .map(min_max)
                    .collect()
            })
            .collect();
        Self {
            frames_per_bucket,
            frames: frames as u64,
            sample_rate,
            channels,
        }
    }

    /// From a file, decoded a chunk at a time (memory stays at one bucket per
    /// `frames_per_bucket` frames).
    ///
    /// # Errors
    ///
    /// As [`AudioStream::open`] and [`AudioStream::read`].
    pub fn from_file(
        path: impl AsRef<Path>,
        frames_per_bucket: usize,
    ) -> Result<Self, AudioIoError> {
        let frames_per_bucket = frames_per_bucket.max(1);
        let mut stream = AudioStream::open(path)?;
        let count = stream.channel_count();
        let mut chunk = vec![vec![0.0_f32; frames_per_bucket]; count];
        let mut channels = vec![Vec::new(); count];
        let mut frames = 0_u64;
        loop {
            let read = stream.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            for (buckets, samples) in channels.iter_mut().zip(&chunk) {
                buckets.push(min_max(&samples[..read]));
            }
            frames += read as u64;
            if read < frames_per_bucket {
                break;
            }
        }
        Ok(Self {
            frames_per_bucket,
            frames,
            sample_rate: stream.sample_rate(),
            channels,
        })
    }

    /// Channels covered.
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// Frames of audio covered.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// The source's sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Frames each `(min, max)` bucket covers (the last may cover fewer).
    pub fn frames_per_bucket(&self) -> usize {
        self.frames_per_bucket
    }

    /// The buckets of one channel, from the start of the file.
    pub fn buckets(&self, channel: usize) -> &[(f32, f32)] {
        self.channels.get(channel).map_or(&[], Vec::as_slice)
    }

    /// `width` columns of `(min, max)` covering frames `start..end` of `channel`: one per
    /// pixel of a waveform drawing. Zoomed in past one bucket per column, a column shows
    /// the bucket it falls in. Columns past the end of the file are `(0, 0)`.
    pub fn view(&self, channel: usize, start: u64, end: u64, width: usize) -> Vec<(f32, f32)> {
        let buckets = self.buckets(channel);
        let span = end.saturating_sub(start) as f64;
        let per_bucket = self.frames_per_bucket as f64;
        (0..width)
            .map(|column| {
                let from = start as f64 + span * column as f64 / width as f64;
                let to = start as f64 + span * (column + 1) as f64 / width as f64;
                let first = (from / per_bucket) as usize;
                // At least one bucket, even when a column is narrower than a bucket.
                let last = ((to / per_bucket).ceil() as usize).max(first + 1);
                if first >= buckets.len() {
                    return (0.0, 0.0);
                }
                buckets[first..last.min(buckets.len())].iter().fold(
                    (f32::INFINITY, f32::NEG_INFINITY),
                    |(low, high), &(min, max)| (low.min(min), high.max(max)),
                )
            })
            .collect()
    }
}

fn min_max(samples: &[f32]) -> (f32, f32) {
    let (low, high) = samples.iter().filter(|sample| sample.is_finite()).fold(
        (f32::INFINITY, f32::NEG_INFINITY),
        |(low, high), &sample| (low.min(sample), high.max(sample)),
    );
    if low > high { (0.0, 0.0) } else { (low, high) }
}
