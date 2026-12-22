//! Pull-model audio sources: a [`Source`] renders its next block into the buffer it is
//! given.
//!
//! Sources wrap sources, so players, previews and offline renders compose. For example, a
//! [`MemorySource`] (positionable, looping) feeds a [`ResamplingSource`], which feeds a
//! [`ProcessorSource`] (any [`Processor`] per channel: a filter, a reverb, a chain), which
//! is mixed with a [`ToneSource`] in a [`MixerSource`] and remapped by a
//! [`ChannelRemapSource`].
//!
//! [`Source::prepare`] (and the constructors) may allocate; [`Source::render`] never does.

use crate::chain::{Duplicator, Processor};
use crate::interpolate::Interpolation;
use crate::resample::Interpolator;
use crate::{AudioBlockMut, AudioBuffer};

/// Output for one render call: the channels and frames to fill.
pub type Output<'a> = AudioBlockMut<'a, Vec<f32>>;

/// Something that produces audio on demand.
pub trait Source {
    /// Called before rendering and whenever the rate or largest block changes. May
    /// allocate.
    fn prepare(&mut self, sample_rate: f64, max_block: usize);

    /// Overwrites every channel and frame of `out` with the next block. Must not
    /// allocate, lock or block.
    fn render(&mut self, out: &mut Output<'_>);
}

/// A source with a read position.
pub trait Positionable: Source {
    /// The next frame [`render`](Source::render) will produce.
    fn position(&self) -> u64;
    /// Moves the read position to `frame`.
    fn set_position(&mut self, frame: u64);
    /// Total frames (`None` if endless).
    fn len(&self) -> Option<u64>;
    /// No frames at all.
    fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }
    /// Whether playback wraps to the start at the end.
    fn is_looping(&self) -> bool;
}

impl<S: Source + ?Sized> Source for Box<S> {
    fn prepare(&mut self, sample_rate: f64, max_block: usize) {
        (**self).prepare(sample_rate, max_block);
    }

    fn render(&mut self, out: &mut Output<'_>) {
        (**self).render(out);
    }
}

/// Plays an [`AudioBuffer`]: output channel `c` reads buffer channel `c % channels`,
/// silence after the end unless looping.
#[derive(Debug, Clone)]
pub struct MemorySource {
    buffer: AudioBuffer,
    position: u64,
    looping: bool,
}

impl MemorySource {
    /// Plays `buffer` from its start, again and again if `looping`.
    pub fn new(buffer: AudioBuffer, looping: bool) -> Self {
        Self {
            buffer,
            position: 0,
            looping,
        }
    }

    /// Whether playback wraps to the start at the end of the buffer.
    pub fn set_looping(&mut self, looping: bool) {
        self.looping = looping;
    }
}

impl Source for MemorySource {
    fn prepare(&mut self, _sample_rate: f64, _max_block: usize) {}

    fn render(&mut self, out: &mut Output<'_>) {
        let len = self.buffer.len() as u64;
        let channels = self.buffer.channel_count();
        let frames = out.len();
        if len == 0 || channels == 0 {
            out.clear();
            self.position += frames as u64;
            return;
        }
        let start = self.position;
        out.for_each_channel(|index, target| {
            let source = self.buffer.channel(index % channels);
            let mut position = start;
            let mut written = 0;
            while written < target.len() {
                if position >= len {
                    if !self.looping {
                        target[written..].fill(0.0);
                        break;
                    }
                    position %= len;
                }
                let count = ((len - position) as usize).min(target.len() - written);
                let from = position as usize;
                target[written..written + count].copy_from_slice(&source[from..from + count]);
                written += count;
                position += count as u64;
            }
        });
        self.position = if self.looping {
            (start + frames as u64) % len
        } else {
            start + frames as u64
        };
    }
}

impl Positionable for MemorySource {
    fn position(&self) -> u64 {
        self.position
    }

    fn set_position(&mut self, frame: u64) {
        self.position = frame;
    }

    fn len(&self) -> Option<u64> {
        Some(self.buffer.len() as u64)
    }

    fn is_looping(&self) -> bool {
        self.looping
    }
}

/// A sine on every channel.
#[derive(Debug, Clone)]
pub struct ToneSource {
    /// The tone's frequency in Hz.
    pub frequency: f32,
    /// The tone's peak level, linear.
    pub amplitude: f32,
    phase: f64,
    sample_rate: f64,
}

impl ToneSource {
    /// A sine of `frequency` Hz at peak level `amplitude`.
    pub fn new(frequency: f32, amplitude: f32) -> Self {
        Self {
            frequency,
            amplitude,
            phase: 0.0,
            sample_rate: 48_000.0,
        }
    }
}

impl Source for ToneSource {
    fn prepare(&mut self, sample_rate: f64, _max_block: usize) {
        if crate::limits::is_usable_rate(sample_rate) {
            self.sample_rate = sample_rate;
        }
    }

    fn render(&mut self, out: &mut Output<'_>) {
        let step = if self.frequency.is_finite() {
            f64::from(self.frequency) / self.sample_rate
        } else {
            0.0
        };
        let amplitude = if self.amplitude.is_finite() {
            self.amplitude
        } else {
            0.0
        };
        let start = self.phase;
        out.for_each_channel(|_, target| {
            let mut phase = start;
            for sample in target {
                *sample = amplitude * (std::f64::consts::TAU * phase).sin() as f32;
                phase = (phase + step).rem_euclid(1.0);
            }
        });
        self.phase = (start + step * out.len() as f64).rem_euclid(1.0);
    }
}

/// Sums several sources. Add inputs before rendering (adding allocates).
pub struct MixerSource {
    inputs: Vec<Box<dyn Source + Send>>,
    scratch: AudioBuffer,
    channels: usize,
}

impl std::fmt::Debug for MixerSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MixerSource")
            .field("inputs", &self.inputs.len())
            .field("channels", &self.channels)
            .finish_non_exhaustive()
    }
}

impl MixerSource {
    /// Mixes into `channels` channels.
    pub fn new(channels: usize) -> Self {
        Self {
            inputs: Vec::new(),
            scratch: AudioBuffer::default(),
            channels,
        }
    }

    /// Adds an input to the mix. Allocates: call it off the audio thread.
    pub fn add(&mut self, input: Box<dyn Source + Send>) {
        self.inputs.push(input);
    }

    /// Removes and returns every input (call off the audio thread: it frees).
    pub fn take_inputs(&mut self) -> Vec<Box<dyn Source + Send>> {
        std::mem::take(&mut self.inputs)
    }
}

impl Source for MixerSource {
    fn prepare(&mut self, sample_rate: f64, max_block: usize) {
        self.scratch.set_size(self.channels, max_block);
        for input in &mut self.inputs {
            input.prepare(sample_rate, max_block);
        }
    }

    fn render(&mut self, out: &mut Output<'_>) {
        out.clear();
        let step = self.scratch.len().max(1);
        let total = out.len();
        let mut start = 0;
        while start < total {
            let len = step.min(total - start);
            for input in &mut self.inputs {
                let mut scratch = self.scratch.block_mut();
                let mut chunk = scratch.sub_block(0, len);
                input.render(&mut chunk);
                out.sub_block(start, len).add_from(&chunk.as_block());
            }
            start += len;
        }
    }
}

/// Plays a source at a ratio: `ratio` source samples per output sample (2.0 an octave up;
/// source rate / output rate to convert). One [`Interpolator`] per channel.
pub struct ResamplingSource<S> {
    input: S,
    ratio: f64,
    max_ratio: f64,
    interpolators: Vec<Interpolator>,
    scratch: AudioBuffer,
}

impl<S> std::fmt::Debug for ResamplingSource<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResamplingSource")
            .field("ratio", &self.ratio)
            .finish_non_exhaustive()
    }
}

impl<S: Source> ResamplingSource<S> {
    /// `channels` channels with `interpolation`; ratios up to `max_ratio` (at least 1) are
    /// rendered in full, higher ones are clamped to it. Allocates.
    pub fn new(input: S, channels: usize, interpolation: Interpolation, max_ratio: f64) -> Self {
        let max_ratio = if max_ratio.is_finite() {
            max_ratio.clamp(1.0, 64.0)
        } else {
            4.0
        };
        Self {
            input,
            ratio: 1.0,
            max_ratio,
            interpolators: vec![Interpolator::new(interpolation); channels],
            scratch: AudioBuffer::default(),
        }
    }

    /// Ignored unless finite and positive; clamped to `max_ratio`.
    pub fn set_ratio(&mut self, ratio: f64) {
        if ratio.is_finite() && ratio > 0.0 {
            self.ratio = ratio.min(self.max_ratio);
        }
    }

    /// The wrapped source, e.g. to seek it.
    pub fn input_mut(&mut self) -> &mut S {
        &mut self.input
    }

    /// Clears the interpolators' history (after the input jumps).
    pub fn reset(&mut self) {
        self.interpolators.iter_mut().for_each(Interpolator::reset);
    }
}

impl<S: Source> Source for ResamplingSource<S> {
    fn prepare(&mut self, sample_rate: f64, max_block: usize) {
        let input_block = (max_block as f64 * self.max_ratio).ceil() as usize + 2;
        self.scratch.set_size(self.interpolators.len(), input_block);
        self.input.prepare(sample_rate, input_block);
    }

    fn render(&mut self, out: &mut Output<'_>) {
        let capacity = self.scratch.len();
        // No channels, or not prepared yet (no scratch block to pull the input into).
        if self.interpolators.is_empty() || capacity == 0 {
            out.clear();
            return;
        }
        let total = out.len();
        let mut start = 0;
        while start < total {
            // As many outputs as one scratch block of input can make.
            let mut len = total - start;
            let first = &self.interpolators[0];
            let mut needed = first.input_needed(self.ratio, len);
            while needed > capacity && len > 1 {
                len /= 2;
                needed = first.input_needed(self.ratio, len);
            }
            let mut scratch = self.scratch.block_mut();
            let mut input = scratch.sub_block(0, needed);
            self.input.render(&mut input);
            let ratio = self.ratio;
            let mut chunk = out.sub_block(start, len);
            let interpolators = &mut self.interpolators;
            chunk.for_each_channel(|index, target| match interpolators.get_mut(index) {
                Some(interpolator) => {
                    // `needed` inputs are what `len` outputs take; if the scratch block
                    // couldn't hold that many, the rest is silence.
                    let done = interpolator.resample(ratio, input.channel(index), target);
                    target[done.produced..].fill(0.0);
                }
                None => target.fill(0.0),
            });
            start += len;
        }
    }
}

/// Runs a mono [`Processor`] (or a chain of them) on each channel of a source.
pub struct ProcessorSource<S, P> {
    /// The source being processed.
    pub input: S,
    /// One processor per channel.
    pub processors: Duplicator<P>,
}

impl<S, P> std::fmt::Debug for ProcessorSource<S, P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessorSource").finish_non_exhaustive()
    }
}

impl<S: Source, P: Processor + Clone> ProcessorSource<S, P> {
    /// One copy of `processor` per channel.
    pub fn new(input: S, processor: P, channels: usize) -> Self {
        Self {
            input,
            processors: Duplicator::new(processor, channels),
        }
    }
}

impl<S: Source, P: Processor + Clone> Source for ProcessorSource<S, P> {
    fn prepare(&mut self, sample_rate: f64, max_block: usize) {
        self.input.prepare(sample_rate, max_block);
    }

    fn render(&mut self, out: &mut Output<'_>) {
        self.input.render(out);
        let processors = &mut self.processors;
        out.for_each_channel(|index, channel| {
            if let Some(processor) = processors.channel_mut(index) {
                processor.process_block(channel);
            }
        });
    }
}

/// Reorders, duplicates or drops a source's channels: output channel `i` is input channel
/// `map[i]` (silent if `None` or out of range).
pub struct ChannelRemapSource<S> {
    input: S,
    map: Vec<Option<usize>>,
    scratch: AudioBuffer,
    input_channels: usize,
}

impl<S> std::fmt::Debug for ChannelRemapSource<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelRemapSource")
            .field("map", &self.map)
            .finish_non_exhaustive()
    }
}

impl<S: Source> ChannelRemapSource<S> {
    /// Output channel `c` plays input channel `map[c]`, or silence for `None`;
    /// `input_channels` is how many the input renders.
    pub fn new(input: S, input_channels: usize, map: Vec<Option<usize>>) -> Self {
        Self {
            input,
            map,
            scratch: AudioBuffer::default(),
            input_channels,
        }
    }
}

impl<S: Source> Source for ChannelRemapSource<S> {
    fn prepare(&mut self, sample_rate: f64, max_block: usize) {
        self.scratch.set_size(self.input_channels, max_block);
        self.input.prepare(sample_rate, max_block);
    }

    fn render(&mut self, out: &mut Output<'_>) {
        let step = self.scratch.len().max(1);
        let total = out.len();
        let mut start = 0;
        while start < total {
            let len = step.min(total - start);
            let mut scratch = self.scratch.block_mut();
            let mut input = scratch.sub_block(0, len);
            self.input.render(&mut input);
            let map = &self.map;
            out.sub_block(start, len).for_each_channel(|index, target| {
                match map.get(index).copied().flatten() {
                    Some(from) if from < input.channel_count() => {
                        target.copy_from_slice(input.channel(from));
                    }
                    _ => target.fill(0.0),
                }
            });
            start += len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chain::Gain;

    fn render(source: &mut impl Source, channels: usize, frames: usize) -> Vec<Vec<f32>> {
        let mut out = vec![vec![9.0_f32; frames]; channels];
        source.render(&mut AudioBlockMut::new(&mut out));
        out
    }

    #[test]
    fn memory_sources_play_loop_and_seek() {
        let buffer = AudioBuffer::from_channels(vec![vec![1.0, 2.0, 3.0]]);
        let mut once = MemorySource::new(buffer.clone(), false);
        once.prepare(48_000.0, 8);
        assert_eq!(
            render(&mut once, 2, 5),
            vec![vec![1.0, 2.0, 3.0, 0.0, 0.0]; 2]
        );
        assert_eq!(once.position(), 5);
        once.set_position(1);
        assert_eq!(render(&mut once, 1, 2), [vec![2.0, 3.0]]);
        let mut looped = MemorySource::new(buffer, true);
        assert_eq!(
            render(&mut looped, 1, 7),
            [vec![1.0, 2.0, 3.0, 1.0, 2.0, 3.0, 1.0]]
        );
        assert_eq!(
            (looped.position(), looped.len(), looped.is_looping()),
            (1, Some(3), true)
        );
        let mut empty = MemorySource::new(AudioBuffer::default(), true);
        assert_eq!(render(&mut empty, 1, 2), [vec![0.0; 2]]);
    }

    #[test]
    fn mixers_tones_processors_remapping_and_resampling_compose() {
        let ramp = AudioBuffer::from_channels(vec![(0..64).map(|n| n as f32).collect()]);
        // A mixer of the ramp and a 0-amplitude tone, in blocks smaller than the request.
        let mut mixer = MixerSource::new(2);
        mixer.add(Box::new(MemorySource::new(ramp.clone(), false)));
        mixer.add(Box::new(ToneSource::new(440.0, 0.0)));
        mixer.add(Box::new(MemorySource::new(ramp.clone(), false)));
        mixer.prepare(48_000.0, 16);
        let out = render(&mut mixer, 2, 40);
        assert!(out[1].iter().enumerate().all(|(n, &y)| y == 2.0 * n as f32));
        assert_eq!(mixer.take_inputs().len(), 3);

        let mut tone = ToneSource::new(12_000.0, 0.5);
        tone.prepare(48_000.0, 8);
        let out = render(&mut tone, 1, 8);
        let expected = [0.0, 0.5, 0.0, -0.5, 0.0, 0.5, 0.0, -0.5];
        assert!(
            out[0]
                .iter()
                .zip(expected)
                .all(|(a, b)| (a - b).abs() < 1e-6)
        );

        let mut gained = ProcessorSource::new(MemorySource::new(ramp.clone(), false), Gain(2.0), 2);
        gained.prepare(48_000.0, 8);
        assert_eq!(render(&mut gained, 2, 3), vec![vec![0.0, 2.0, 4.0]; 2]);

        let stereo = AudioBuffer::from_channels(vec![vec![1.0; 4], vec![2.0; 4]]);
        let mut swapped = ChannelRemapSource::new(
            MemorySource::new(stereo, false),
            2,
            vec![Some(1), Some(0), None, Some(7)],
        );
        swapped.prepare(48_000.0, 3);
        let out = render(&mut swapped, 4, 4);
        assert_eq!(
            out,
            [vec![2.0; 4], vec![1.0; 4], vec![0.0; 4], vec![0.0; 4]]
        );

        // Linear resampling of a ramp at ratio 0.5: half steps, one sample of latency.
        let mut slow = ResamplingSource::new(
            MemorySource::new(ramp, false),
            1,
            Interpolation::Linear,
            4.0,
        );
        slow.set_ratio(0.5);
        slow.prepare(48_000.0, 8);
        let mut out = Vec::new();
        for _ in 0..4 {
            out.extend_from_slice(&render(&mut slow, 1, 8)[0]);
        }
        for (n, &y) in out.iter().enumerate().skip(2) {
            assert!((y - (n as f32 * 0.5 - 1.0)).abs() < 1e-5, "{n}: {y}");
        }
        // A ratio above the maximum is clamped, and still fills the whole output.
        slow.set_ratio(100.0);
        let out = render(&mut slow, 1, 8);
        assert!(out[0].iter().all(|y| y.is_finite() && *y != 9.0));
        slow.reset();
        let _ = slow.input_mut();
    }

    #[test]
    fn a_resampling_source_renders_silence_before_it_is_prepared() {
        let ones = AudioBuffer::from_channels(vec![vec![1.0; 64]]);
        let mut source = ResamplingSource::new(
            MemorySource::new(ones, false),
            1,
            Interpolation::Linear,
            4.0,
        );
        assert_eq!(render(&mut source, 1, 8), [vec![0.0; 8]]);
        // Nothing was pulled from the input meanwhile: prepared, it plays from the start.
        source.prepare(48_000.0, 8);
        assert_eq!(render(&mut source, 1, 8)[0][1..], [1.0; 7]);
    }
}
