//! Streaming resampling at any ratio, in real time.
//!
//! [`Interpolator`] converts a continuous stream block by block. Each call is given the
//! ratio (input samples per output sample: 2.0 plays an octave up, `44_100 / 48_000`
//! converts 44.1 kHz to 48 kHz), the input available and the output to fill, and reports
//! how much it consumed and produced. It keeps its history between calls, so block
//! boundaries don't show. It reads with any [`Interpolation`]: zero-order hold, linear,
//! Hermite (Catmull–Rom), 5-point Lagrange, and windowed sinc
//! ([`Sinc`](crate::interpolate::Sinc), band-limited, which lowers its cutoff when reading
//! faster than 1.0 so nothing aliases). [`resample_adding`] mixes into the output at a
//! gain.
//!
//! [`Resampler`] wraps it with an input FIFO for push/pull use: push what arrives (a
//! device at one rate, a network stream, a sidechain), pull what the other side needs.
//!
//! Output sample `n` is the input at position `n × ratio − latency` for a constant ratio,
//! where [`latency`](Interpolator::latency) is in input samples (0 for zero-order hold, 1
//! for linear, 2 for Hermite and Lagrange, the kernel's reach for sinc). Constructors
//! allocate; the processing calls never do. One per channel.
//!
//! [`resample_adding`]: Interpolator::resample_adding

use crate::audio_block::AudioBlockMut;
use crate::interpolate::{Interpolation, catmull_rom, lagrange_weights};
use crate::limits::{is_usable_rate, usable_rate_or_default};

/// Input consumed and output produced by one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Processed {
    /// Input samples used up.
    pub consumed: usize,
    /// Output samples written.
    pub produced: usize,
}

/// Highest ratio accepted (higher values act as this).
const MAX_RATIO: f64 = 1024.0;

/// A ratio usable for stepping: finite and positive, else 1.
#[inline]
fn usable_ratio(ratio: f64) -> f64 {
    if ratio.is_finite() && ratio > 0.0 {
        ratio.clamp(1.0 / MAX_RATIO, MAX_RATIO)
    } else {
        1.0
    }
}

/// A stateful resampling interpolator for one channel.
#[derive(Debug, Clone)]
pub struct Interpolator {
    interpolation: Interpolation,
    /// The last `window` inputs, stored twice so `history[write..write + window]` is
    /// always the window in order (oldest first) without wrapping.
    history: Vec<f32>,
    window: usize,
    /// Index in the window of the sample at or before the read position.
    centre: usize,
    write: usize,
    /// Distance past `centre` of the next read; ≥ 1 means inputs must come in first.
    position: f64,
}

impl Interpolator {
    /// Allocates the history.
    pub fn new(interpolation: Interpolation) -> Self {
        let (window, centre) = match &interpolation {
            Interpolation::ZeroOrderHold => (1, 0),
            Interpolation::Linear => (2, 0),
            Interpolation::Hermite => (4, 1),
            Interpolation::Lagrange => (5, 2),
            Interpolation::Sinc(sinc) => {
                let reach = (sinc.taps() as f64 / 2.0 * f64::from(sinc.max_ratio())).ceil();
                let reach = reach as usize + 1;
                (2 * reach + 1, reach)
            }
        };
        Self {
            interpolation,
            history: vec![0.0; 2 * window],
            window,
            centre,
            write: 0,
            position: 1.0,
        }
    }

    /// Input samples of delay (the output lags the input by this much).
    pub fn latency(&self) -> u32 {
        (self.window - 1 - self.centre) as u32
    }

    /// Clears the history: call when the input stream jumps.
    pub fn reset(&mut self) {
        self.history.fill(0.0);
        self.write = 0;
        self.position = 1.0;
    }

    /// Input samples needed to produce `outputs` samples at `ratio` from the current
    /// state.
    pub fn input_needed(&self, ratio: f64, outputs: usize) -> usize {
        if outputs == 0 {
            return 0;
        }
        let ratio = usable_ratio(ratio);
        (self.position + (outputs - 1) as f64 * ratio).floor() as usize
    }

    #[inline]
    fn push(&mut self, sample: f32) {
        // A NaN or infinite input would stay in the window for `window` samples and
        // spread to every output: read it as silence.
        let sample = if sample.is_finite() { sample } else { 0.0 };
        self.history[self.write] = sample;
        self.history[self.write + self.window] = sample;
        self.write = (self.write + 1) % self.window;
    }

    #[inline]
    fn value(&self, t: f32, ratio: f64) -> f32 {
        let window = &self.history[self.write..self.write + self.window];
        let c = self.centre;
        match &self.interpolation {
            Interpolation::ZeroOrderHold => window[0],
            Interpolation::Linear => window[0] + (window[1] - window[0]) * t,
            Interpolation::Hermite => catmull_rom(window[0], window[1], window[2], window[3], t),
            Interpolation::Lagrange => lagrange_weights(t)
                .iter()
                .zip(window)
                .map(|(w, y)| w * y)
                .sum(),
            Interpolation::Sinc(sinc) => sinc.read(window, c as f64 + f64::from(t), ratio as f32),
        }
    }

    /// Runs until `output` is full or `input` runs out, calling `write(index, value)`.
    #[inline]
    fn run(
        &mut self,
        ratio: f64,
        input: &[f32],
        outputs: usize,
        mut write: impl FnMut(usize, f32),
    ) -> Processed {
        let ratio = usable_ratio(ratio);
        let mut consumed = 0;
        for produced in 0..outputs {
            while self.position >= 1.0 {
                let Some(&sample) = input.get(consumed) else {
                    return Processed { consumed, produced };
                };
                self.push(sample);
                consumed += 1;
                self.position -= 1.0;
            }
            write(produced, self.value(self.position as f32, ratio));
            self.position += ratio;
        }
        Processed {
            consumed,
            produced: outputs,
        }
    }

    /// Fills `output` from `input` at `ratio` (input samples per output sample; clamped
    /// to 1/1024..=1024, NaN reads as 1), stopping early if `input` runs out. Pass the
    /// unconsumed input again next time.
    pub fn resample(&mut self, ratio: f64, input: &[f32], output: &mut [f32]) -> Processed {
        let len = output.len();
        self.run(ratio, input, len, |index, value| output[index] = value)
    }

    /// Like [`resample`](Self::resample), adding `value × gain` to `output`.
    pub fn resample_adding(
        &mut self,
        ratio: f64,
        input: &[f32],
        output: &mut [f32],
        gain: f32,
    ) -> Processed {
        let len = output.len();
        self.run(ratio, input, len, |index, value| {
            output[index] += value * gain
        })
    }
}

/// A push/pull resampler for one channel: an [`Interpolator`] behind an input FIFO.
#[derive(Debug, Clone)]
pub struct Resampler {
    interpolator: Interpolator,
    fifo: Vec<f32>,
    read: usize,
    filled: usize,
    ratio: f64,
}

impl Resampler {
    /// Holds up to `capacity` input samples (at least one block of input plus what the
    /// output side may not yet have pulled). Allocates.
    pub fn new(interpolation: Interpolation, capacity: usize) -> Self {
        Self {
            interpolator: Interpolator::new(interpolation),
            fifo: vec![0.0; capacity.max(1)],
            read: 0,
            filled: 0,
            ratio: 1.0,
        }
    }

    /// Input samples per output sample (ignored unless finite and positive).
    pub fn set_ratio(&mut self, ratio: f64) {
        if ratio.is_finite() && ratio > 0.0 {
            self.ratio = usable_ratio(ratio);
        }
    }

    /// Converts from `input_rate` to `output_rate` (ignored unless both are usable).
    pub fn set_rates(&mut self, input_rate: f64, output_rate: f64) {
        if is_usable_rate(input_rate) && is_usable_rate(output_rate) {
            self.set_ratio(input_rate / output_rate);
        }
    }

    /// Input samples per output sample.
    pub fn ratio(&self) -> f64 {
        self.ratio
    }

    /// Delay in input samples (see [`Interpolator::latency`]).
    pub fn latency(&self) -> u32 {
        self.interpolator.latency()
    }

    /// Input samples waiting.
    pub fn buffered(&self) -> usize {
        self.filled - self.read
    }

    /// Output samples a [`pull`](Self::pull) can produce now.
    pub fn available(&self) -> usize {
        let position = self.interpolator.position;
        let input = self.buffered() as f64;
        if position > input + 1.0 - 1e-12 {
            0
        } else {
            ((input + 1.0 - position) / self.ratio).ceil().max(0.0) as usize
        }
    }

    /// Queues input; returns how many samples fit (the rest is dropped: pull more often
    /// or make the FIFO larger).
    pub fn push(&mut self, input: &[f32]) -> usize {
        self.compact_for(input.len());
        let count = input.len().min(self.fifo.len() - self.filled);
        self.fifo[self.filled..self.filled + count].copy_from_slice(&input[..count]);
        self.filled += count;
        count
    }

    /// Queues `count` samples of silence, as [`push`](Self::push) would.
    fn push_silence(&mut self, count: usize) {
        self.compact_for(count);
        let count = count.min(self.fifo.len() - self.filled);
        self.fifo[self.filled..self.filled + count].fill(0.0);
        self.filled += count;
    }

    /// Moves what is queued to the front when `incoming` samples wouldn't fit behind it.
    fn compact_for(&mut self, incoming: usize) {
        if self.fifo.len() - self.filled < incoming && self.read > 0 {
            self.fifo.copy_within(self.read..self.filled, 0);
            self.filled -= self.read;
            self.read = 0;
        }
    }

    /// Fills `output` as far as the queued input allows; returns the samples written.
    pub fn pull(&mut self, output: &mut [f32]) -> usize {
        let done =
            self.interpolator
                .resample(self.ratio, &self.fifo[self.read..self.filled], output);
        self.read += done.consumed;
        if self.read == self.filled {
            self.read = 0;
            self.filled = 0;
        }
        done.produced
    }

    /// Clears the queue and the history.
    pub fn reset(&mut self) {
        self.interpolator.reset();
        self.read = 0;
        self.filled = 0;
    }
}

/// Runs a block process at a fixed inner rate whatever the host's rate: each host block
/// is resampled to the inner rate, handed to the callback as an [`AudioBlockMut`] (a
/// varying number of frames: about `frames × inner / host`), and resampled back, so the
/// host gets exactly as many frames as it gave.
///
/// For DSP designed or trained at one rate (neural amp models, filters tuned for 48 kHz,
/// legacy code with fixed coefficients). Adds [`latency`](Self::latency) host samples;
/// report it. Allocates in [`new`](Self::new) only.
#[derive(Debug, Clone)]
pub struct FixedRate {
    up: Vec<Resampler>,
    down: Vec<Resampler>,
    inner: Vec<Vec<f32>>,
    /// Inner frames per host frame.
    ratio: f64,
    /// Inner frames of silence the way back starts with.
    prime: usize,
    latency: f64,
    max_block: usize,
    underruns: u64,
}

impl FixedRate {
    /// `channels` channels, the host at `host_rate`, the callback at `inner_rate`, host
    /// blocks of up to `max_block` frames, resampled with `interpolation` both ways (a
    /// [`Interpolation::Sinc`] keeps the band below both Nyquists clean; it must allow the
    /// ratio of the two rates). Unusable rates run at the host's.
    pub fn new(
        channels: usize,
        host_rate: f64,
        inner_rate: f64,
        max_block: usize,
        interpolation: Interpolation,
    ) -> Self {
        let host_rate = usable_rate_or_default(host_rate);
        let inner_rate = if is_usable_rate(inner_rate) {
            inner_rate
        } else {
            host_rate
        };
        let ratio = usable_ratio(inner_rate / host_rate);
        let max_block = max_block.max(1);
        let inner_block = (max_block as f64 * ratio).ceil() as usize + 4;
        let mut up = Resampler::new(interpolation.clone(), 2 * max_block + 64);
        up.set_rates(host_rate, inner_rate);
        // The way back starts with `prime` frames of silence, so every host block can be
        // filled however the inner frame counts round: the interpolator's reach plus a
        // few frames more than one block can come up short. Its FIFO holds that silence
        // and two blocks on top. Both ways use the same interpolation, so each adds its
        // reach to the latency.
        let reach = up.latency() as usize;
        let prime = reach + (ratio.ceil() as usize) * 2 + 4;
        let mut down = Resampler::new(interpolation, prime + 2 * inner_block);
        down.set_rates(inner_rate, host_rate);
        down.push_silence(prime);
        let latency = f64::from(up.latency()) + (reach + prime) as f64 / ratio;
        Self {
            up: vec![up; channels],
            down: vec![down; channels],
            inner: vec![vec![0.0; inner_block]; channels],
            ratio,
            prime,
            latency,
            max_block,
            underruns: 0,
        }
    }

    /// Host samples of delay, rounded (the exact figure is fractional:
    /// [`latency_exact`](Self::latency_exact)).
    pub fn latency(&self) -> u32 {
        self.latency.round() as u32
    }

    /// Host samples of delay, as a fraction.
    pub fn latency_exact(&self) -> f64 {
        self.latency
    }

    /// Inner frames per host frame.
    pub fn ratio(&self) -> f64 {
        self.ratio
    }

    /// Host blocks that couldn't be filled completely (should stay 0).
    pub fn underruns(&self) -> u64 {
        self.underruns
    }

    /// Resamples `channels` (one buffer per channel, as many frames as the shortest
    /// holds; channels past those given to `new` are left alone) to the inner rate, runs
    /// `process` on them there, and writes the result back in place. A block longer than
    /// `max_block` is processed in pieces of `max_block`, with `process` called once per
    /// piece. `[audio-thread]`
    pub fn process_channels<C: AsMut<[f32]>>(
        &mut self,
        channels: &mut [C],
        mut process: impl FnMut(&mut AudioBlockMut<'_, Vec<f32>>),
    ) {
        let frames = channels
            .iter_mut()
            .map(|channel| channel.as_mut().len())
            .min()
            .unwrap_or(0);
        let count = channels.len().min(self.up.len());
        if count == 0 {
            return;
        }
        let channels = &mut channels[..count];
        let mut start = 0;
        while start < frames {
            let end = (start + self.max_block).min(frames);
            self.process_piece(channels, start..end, &mut process);
            start = end;
        }
    }

    /// `range` of every channel (at most `max_block` frames, what the buffers hold).
    fn process_piece<C: AsMut<[f32]>>(
        &mut self,
        channels: &mut [C],
        range: std::ops::Range<usize>,
        process: &mut impl FnMut(&mut AudioBlockMut<'_, Vec<f32>>),
    ) {
        let count = channels.len();
        let frames = range.len();
        // Up: the same number of inner frames for every channel (they advance together).
        let mut inner_frames = usize::MAX;
        for (c, channel) in channels.iter_mut().enumerate() {
            self.up[c].push(&channel.as_mut()[range.clone()]);
            inner_frames = inner_frames.min(self.up[c].available());
        }
        let inner_frames = inner_frames.min(self.inner[0].len());
        for c in 0..count {
            self.up[c].pull(&mut self.inner[c][..inner_frames]);
        }
        process(&mut AudioBlockMut::with_range(
            &mut self.inner[..count],
            0,
            inner_frames,
        ));
        // Down, exactly `frames` back.
        let mut short = false;
        for (c, channel) in channels.iter_mut().enumerate() {
            self.down[c].push(&self.inner[c][..inner_frames]);
            let out = &mut channel.as_mut()[range.clone()];
            let produced = self.down[c].pull(out);
            if produced < frames {
                out[produced..].fill(0.0);
                short = true;
            }
        }
        if short {
            self.underruns += 1;
        }
    }

    /// Clears every resampler (and primes the way back again).
    pub fn reset(&mut self) {
        for resampler in &mut self.up {
            resampler.reset();
        }
        for resampler in &mut self.down {
            resampler.reset();
            resampler.push_silence(self.prime);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpolate::Sinc;

    fn interpolations() -> [(&'static str, Interpolation); 4] {
        [
            ("linear", Interpolation::Linear),
            ("hermite", Interpolation::Hermite),
            ("lagrange", Interpolation::Lagrange),
            ("sinc", Interpolation::Sinc(Sinc::default())),
        ]
    }

    /// A wide Gaussian resampled at several ratios, in one block and in five, comes out
    /// as the Gaussian stretched by the ratio and moved by the latency.
    #[test]
    fn a_gaussian_comes_out_stretched_and_delayed_by_the_latency() {
        const SIZE: usize = 1_001;
        let mid = (SIZE - 1) as f64 / 2.0;
        let width = (-(1e-6_f64).ln()).sqrt() / mid;
        let gaussian = |x: f64, centre: f64, width: f64| (-((x - centre) * width).powi(2)).exp();
        let input: Vec<f32> = (0..SIZE)
            .map(|n| gaussian(n as f64, mid, width) as f32)
            .collect();
        for (name, interpolation) in interpolations() {
            for ratio in [0.4, 0.8263, 1.0, 1.05, 1.2384, 1.6] {
                for blocks in [1, 5] {
                    let mut interpolator = Interpolator::new(interpolation.clone());
                    let latency = interpolator.latency() as f64;
                    let out_len = (SIZE as f64 / ratio).floor() as usize;
                    let block = ((SIZE as f64 / blocks as f64) / ratio).floor() as usize;
                    let mut output = vec![0.0_f32; out_len];
                    let mut offset = 0;
                    for chunk in output.chunks_mut(block) {
                        let done = interpolator.resample(ratio, &input[offset..], chunk);
                        assert_eq!(done.produced, chunk.len());
                        offset += done.consumed;
                    }
                    let centre = (mid + latency) / ratio;
                    for (n, &y) in output.iter().enumerate() {
                        let expected = gaussian(n as f64, centre, width * ratio) as f32;
                        assert!(
                            (y - expected).abs() < 0.01,
                            "{name} ratio {ratio} blocks {blocks} n {n}: {y} vs {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn zero_order_hold_repeats_and_adding_mixes() {
        let mut hold = Interpolator::new(Interpolation::ZeroOrderHold);
        assert_eq!(hold.latency(), 0);
        let mut out = [0.0_f32; 6];
        let done = hold.resample(0.5, &[1.0, 2.0, 3.0], &mut out);
        assert_eq!(
            done,
            Processed {
                consumed: 3,
                produced: 6
            }
        );
        assert_eq!(out, [1.0, 1.0, 2.0, 2.0, 3.0, 3.0]);
        // Running out of input stops early; the rest comes next call.
        let mut out = [9.0_f32; 4];
        let done = hold.resample(2.0, &[4.0, 5.0, 6.0], &mut out);
        assert_eq!(
            done,
            Processed {
                consumed: 3,
                produced: 2
            }
        );
        assert_eq!(out[..2], [4.0, 6.0]);
        let mut mix = [1.0_f32; 2];
        let mut linear = Interpolator::new(Interpolation::Linear);
        assert_eq!(linear.input_needed(1.0, 2), 2);
        let done = linear.resample_adding(1.0, &[2.0, 4.0], &mut mix, 0.5);
        assert_eq!(done.produced, 2);
        assert_eq!(
            mix,
            [1.0, 2.0],
            "linear lags one sample: 0 then 2, halved, added"
        );
        // Garbage ratios step at 1; NaN input reads as silence.
        let mut out = [0.0_f32; 3];
        let mut lagrange = Interpolator::new(Interpolation::Lagrange);
        lagrange.resample(f64::NAN, &[f32::NAN, 1.0, 1.0, 1.0], &mut out);
        assert!(out.iter().all(|x| x.is_finite()));
        lagrange.reset();
        assert_eq!(lagrange.input_needed(-3.0, 3), 3);
    }

    #[test]
    fn push_pull_converts_rates_continuously() {
        // 44.1 kHz in, 48 kHz out, a 1 kHz sine pushed in odd-sized blocks and pulled in
        // others: the output is the sine at 48 kHz, delayed by the latency.
        let (input_rate, output_rate) = (44_100.0, 48_000.0);
        let mut resampler = Resampler::new(Interpolation::Sinc(Sinc::default()), 4_096);
        resampler.set_rates(input_rate, output_rate);
        resampler.set_rates(1.0, 0.0); // ignored
        assert!((resampler.ratio() - input_rate / output_rate).abs() < 1e-12);
        let tone = |n: f64, rate: f64| (std::f64::consts::TAU * 1_000.0 * n / rate).sin();
        let input: Vec<f32> = (0..20_000)
            .map(|n| tone(n as f64, input_rate) as f32)
            .collect();
        let mut output = Vec::new();
        let mut block = [0.0_f32; 300];
        for chunk in input.chunks(173) {
            assert_eq!(resampler.push(chunk), chunk.len());
            let available = resampler.available();
            let produced = resampler.pull(&mut block);
            assert_eq!(produced, available.min(block.len()), "available is exact");
            output.extend_from_slice(&block[..produced]);
        }
        let expected_len = (input.len() as f64 / resampler.ratio()) as usize;
        assert!(output.len().abs_diff(expected_len) <= 2);
        let latency = resampler.latency() as f64 / input_rate;
        let mut worst = 0.0_f64;
        for (n, &y) in output.iter().enumerate().skip(200).take(20_000) {
            let expected = tone(
                n as f64 / output_rate * input_rate - latency * input_rate,
                input_rate,
            );
            worst = worst.max((f64::from(y) - expected).abs());
        }
        assert!(worst < 1e-3, "worst error {worst}");
        // A full FIFO takes what fits.
        let mut small = Resampler::new(Interpolation::Linear, 4);
        assert_eq!(small.push(&[1.0; 6]), 4);
        assert_eq!(small.buffered(), 4);
        small.reset();
        assert_eq!((small.buffered(), small.available()), (0, 0));
    }

    #[test]
    fn fixed_rate_processes_a_block_longer_than_max_block_whole_in_pieces() {
        let input: Vec<f32> = (0..64 * 3 + 5).map(|n| (n as f32 * 0.21).sin()).collect();
        let halve = |inner: &mut AudioBlockMut<'_, Vec<f32>>| inner.apply_gain(0.5);
        let mut whole = FixedRate::new(1, 44_100.0, 48_000.0, 64, Interpolation::Hermite);
        let mut pieces = whole.clone();
        let mut expected = input.clone();
        for block in expected.chunks_mut(64) {
            pieces.process_channels(&mut [block], halve);
        }
        let mut output = input;
        whole.process_channels(&mut [&mut output[..]], halve);
        assert_eq!(output, expected);
        assert_eq!(whole.underruns(), 0);
    }

    #[test]
    fn fixed_rate_processing_returns_every_frame_delayed_by_its_latency() {
        for (host, inner) in [
            (44_100.0, 48_000.0),
            (96_000.0, 48_000.0),
            (48_000.0, 48_000.0),
        ] {
            let mut fixed =
                FixedRate::new(2, host, inner, 256, Interpolation::Sinc(Sinc::default()));
            assert!((fixed.ratio() - inner / host).abs() < 1e-9);
            let tone = |n: f64| (std::f64::consts::TAU * 1_000.0 * n / host).sin();
            let input: Vec<f32> = (0..20_000).map(|n| tone(n as f64) as f32).collect();
            let mut left = input.clone();
            let mut right = input.clone();
            let mut seen_inner = 0usize;
            let mut start = 0;
            for size in [256, 1, 100, 255, 7].iter().cycle() {
                if start >= input.len() {
                    break;
                }
                let end = (start + size).min(input.len());
                let mut block = [&mut left[start..end], &mut right[start..end]];
                fixed.process_channels(&mut block, |inner| {
                    seen_inner += inner.len();
                    // Halve the right channel at the inner rate.
                    inner.single_channel(1).apply_gain(0.5);
                });
                start = end;
            }
            assert_eq!(fixed.underruns(), 0, "{host} -> {inner}");
            let expected_inner = input.len() as f64 * inner / host;
            assert!(
                (seen_inner as f64 - expected_inner).abs() < 64.0,
                "{seen_inner} vs {expected_inner}"
            );
            let latency = fixed.latency_exact();
            let mut worst = 0.0_f64;
            for n in 2_000..19_000 {
                let expected = tone(n as f64 - latency);
                worst = worst.max((f64::from(left[n]) - expected).abs());
                worst = worst.max((f64::from(right[n]) - 0.5 * expected).abs());
            }
            assert!(
                worst < 2e-3,
                "{host} -> {inner}: worst error {worst}, latency {latency}"
            );
            fixed.reset();
            let mut silence = [vec![0.0_f32; 64], vec![0.0; 64]];
            fixed.process_channels(&mut silence, |_| {});
            assert!(silence.iter().flatten().all(|&x| x == 0.0));
            assert_eq!(fixed.underruns(), 0);
        }
    }

    #[test]
    fn fixed_rate_falls_back_on_unusable_rates() {
        let mut odd = FixedRate::new(1, f64::NAN, -1.0, 16, Interpolation::Linear);
        assert_eq!(odd.ratio(), 1.0);
        odd.process_channels(&mut [] as &mut [Vec<f32>], |_| {});
    }
}
