//! Reading a sample buffer at fractional positions, for samplers, varispeed and pitch
//! shifting: [`linear`] (cheapest, dull and aliasing), [`hermite`] (4-point Catmull–Rom,
//! the usual sampler default), and [`Sinc`] (windowed-sinc from a precomputed table,
//! band-limited and anti-aliased when reading faster than 1.0). [`SamplePlayer`] plays
//! a mono or multichannel buffer with any of them at a pitch ratio, with loop points and
//! a loop crossfade.
//!
//! Positions are `f64` frames (an `f32` position loses sub-sample precision after about
//! six minutes at 48 kHz). Samples outside the buffer read as zero. None of these
//! allocate; [`Sinc::new`] builds its table and should run in `Dsp::new`.

use crate::window::{Window, kaiser_beta};

/// `samples[index]`, or zero outside the buffer.
#[inline]
fn at(samples: &[f32], index: i64) -> f32 {
    if index < 0 {
        0.0
    } else {
        samples.get(index as usize).copied().unwrap_or(0.0)
    }
}

/// Splits a position into the index at or before it and the fraction past it. `None`
/// when no sample within `reach` of it is in a buffer of `len` (NaN, infinite or far-off
/// positions read silence), so index arithmetic can't overflow.
#[inline]
fn split(position: f64, len: usize, reach: f64) -> Option<(i64, f32)> {
    if !(position > -reach && position < len as f64 + reach) {
        return None;
    }
    let floor = position.floor();
    Some((floor as i64, (position - floor) as f32))
}

/// Linear interpolation between the two samples around `position`.
#[inline]
pub fn linear(samples: &[f32], position: f64) -> f32 {
    let Some((index, t)) = split(position, samples.len(), 4.0) else {
        return 0.0;
    };
    let a = at(samples, index);
    let b = at(samples, index + 1);
    a + (b - a) * t
}

/// 4-point, 3rd-order Hermite (Catmull–Rom) interpolation: passes through the samples,
/// continuous slope, much less high-frequency loss than [`linear`] for four reads.
#[inline]
pub fn hermite(samples: &[f32], position: f64) -> f32 {
    let Some((index, t)) = split(position, samples.len(), 4.0) else {
        return 0.0;
    };
    let (xm1, x0, x1, x2) = if index >= 1 && index + 2 < samples.len() as i64 {
        let i = index as usize;
        (samples[i - 1], samples[i], samples[i + 1], samples[i + 2])
    } else {
        (
            at(samples, index - 1),
            at(samples, index),
            at(samples, index + 1),
            at(samples, index + 2),
        )
    };
    catmull_rom(xm1, x0, x1, x2, t)
}

/// The Catmull–Rom (4-point, 3rd-order Hermite) polynomial through four evenly spaced
/// samples, at fraction `t` of the way from `x0` to `x1`.
#[inline]
pub(crate) fn catmull_rom(xm1: f32, x0: f32, x1: f32, x2: f32, t: f32) -> f32 {
    let c1 = 0.5 * (x1 - xm1);
    let c2 = xm1 - 2.5 * x0 + 2.0 * x1 - 0.5 * x2;
    let c3 = 0.5 * (x2 - xm1) + 1.5 * (x0 - x1);
    ((c3 * t + c2) * t + c1) * t + x0
}

/// The sample at or before `position` (zero-order hold: no interpolation, the stepped
/// sound of old samplers).
#[inline]
pub fn zero_order_hold(samples: &[f32], position: f64) -> f32 {
    split(position, samples.len(), 4.0).map_or(0.0, |(index, _)| at(samples, index))
}

/// The weights of 5-point (4th-order) Lagrange interpolation at fraction `t` past the
/// middle point, nodes at -2..=2.
#[inline]
pub(crate) fn lagrange_weights(t: f32) -> [f32; 5] {
    let x = t + 2.0;
    let mut weights = [1.0_f32; 5];
    for (k, weight) in weights.iter_mut().enumerate() {
        for j in 0..5 {
            if j != k {
                *weight *= (x - j as f32) / (k as f32 - j as f32);
            }
        }
    }
    weights
}

/// 5-point Lagrange interpolation (exact for polynomials up to 4th order): smoother
/// than [`hermite`], a little more ringing.
#[inline]
pub fn lagrange(samples: &[f32], position: f64) -> f32 {
    let Some((index, t)) = split(position, samples.len(), 4.0) else {
        return 0.0;
    };
    lagrange_weights(t)
        .iter()
        .enumerate()
        .map(|(k, w)| w * at(samples, index - 2 + k as i64))
        .sum()
}

/// Table points per sample of the sinc kernel (linearly interpolated between them).
const PHASES: usize = 512;
/// The kernel's cutoff as a fraction of Nyquist at ratio 1 (leaves room for the
/// window's transition band).
const CUTOFF: f32 = 0.9;

/// Windowed-sinc interpolation from a precomputed kernel table.
///
/// At a read ratio (playback speed) above 1.0 the kernel is stretched by the ratio,
/// lowering its cutoff to the output's Nyquist so content that would fold back is
/// removed; that also multiplies the taps read per sample by the ratio, up to the
/// `max_ratio` given to [`Sinc::new`] (beyond it the cutoff stops falling and the
/// highest content aliases). At ratios of 1.0 and below it reads `taps` samples.
#[derive(Debug, Clone)]
pub struct Sinc {
    half: usize,
    max_ratio: f32,
    /// One side of the symmetric kernel, `PHASES` points per sample, plus guard zeros.
    table: Vec<f32>,
}

impl Default for Sinc {
    /// 32 taps, Kaiser window for about 90 dB of stopband, ratios up to 4.
    fn default() -> Self {
        Self::new(
            32,
            Window::Kaiser {
                beta: kaiser_beta(90.0),
            },
            4.0,
        )
    }
}

impl Sinc {
    /// A kernel `taps` samples wide (rounded up to even, 4..=64; 8 is cheap, 32 is
    /// transparent) shaped by `window` (Kaiser or Blackman–Harris suit this), stretched
    /// for anti-aliasing up to `max_ratio` (1..=16). Allocates the table.
    pub fn new(taps: usize, window: Window, max_ratio: f32) -> Self {
        let half = taps.clamp(4, 64).div_ceil(2);
        let points = half * PHASES;
        let mut table = Vec::with_capacity(points + 2);
        for i in 0..=points {
            let t = i as f64 / PHASES as f64;
            let x = std::f64::consts::PI * CUTOFF as f64 * t;
            let sinc = if i == 0 { 1.0 } else { x.sin() / x };
            let shape = window.at(0.5 + (t / (2.0 * half as f64)) as f32);
            table.push((CUTOFF as f64 * sinc) as f32 * shape);
        }
        table.push(0.0);
        // The window's ends may not be exactly zero (Kaiser): normalize the DC gain at
        // the worst-case fraction 0 so a constant reads back as itself.
        let dc: f32 = (-(half as i64)..=half as i64)
            .map(|k| table[(k.unsigned_abs() as usize * PHASES).min(points)])
            .sum();
        if dc > 0.0 {
            for value in &mut table {
                *value /= dc;
            }
        }
        Self {
            half,
            max_ratio: crate::limits::clamp(max_ratio, 1.0, 16.0),
            table,
        }
    }

    /// Samples read per output sample at ratios ≤ 1.
    pub fn taps(&self) -> usize {
        self.half * 2
    }

    /// The highest read ratio the kernel stretches for.
    pub fn max_ratio(&self) -> f32 {
        self.max_ratio
    }

    /// The kernel at distance `t` samples (≥ 0), linearly interpolated from the table.
    #[inline]
    fn kernel(&self, t: f32) -> f32 {
        let x = t * PHASES as f32;
        let i = x as usize;
        if i + 1 >= self.table.len() {
            return 0.0;
        }
        let frac = x - i as f32;
        self.table[i] + (self.table[i + 1] - self.table[i]) * frac
    }

    /// The band-limited value at `position`, for reading at `ratio` input samples per
    /// output sample (1.0 for a plain fractional read).
    pub fn read(&self, samples: &[f32], position: f64, ratio: f32) -> f32 {
        let ratio = crate::limits::clamp(ratio, 1.0, self.max_ratio);
        let scale = 1.0 / ratio;
        let support = self.half as f64 * ratio as f64;
        // Far outside the buffer (or NaN/infinite) is silence; inside, the loop below
        // runs at most 2·support + 1 times.
        if split(position, samples.len(), support + 1.0).is_none() {
            return 0.0;
        }
        let first = (position - support).floor() as i64 + 1;
        let last = (position + support).floor() as i64;
        let mut sum = 0.0;
        if first >= 0 && last < samples.len() as i64 {
            let offset = position - first as f64;
            for (k, sample) in samples[first as usize..=last as usize].iter().enumerate() {
                let t = (offset - k as f64).abs() as f32 * scale;
                sum += self.kernel(t) * sample;
            }
        } else {
            for index in first..=last {
                let t = (position - index as f64).abs() as f32 * scale;
                sum += self.kernel(t) * at(samples, index);
            }
        }
        sum * scale
    }
}

/// How a [`SamplePlayer`] or an [`Interpolator`](crate::Interpolator) reads between
/// samples. The random-access functions of the same names do the same reads.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Interpolation {
    /// The sample at or before the position (stepped; no latency).
    ZeroOrderHold,
    /// Between the two nearest samples: cheap, with some high-frequency loss.
    Linear,
    /// 4-point, 3rd-order Hermite (Catmull–Rom).
    Hermite,
    /// 5-point Lagrange.
    Lagrange,
    /// Windowed sinc: band-limited, anti-aliased up to the kernel's `max_ratio`.
    Sinc(Sinc),
}

/// A loop region in source frames: playback that reaches `end` jumps back to `start`.
/// With a `crossfade` of n frames, the n frames before `end` fade into the n frames
/// before `start`, so a loop whose ends don't match doesn't click (the fade is clamped
/// to the room before `start` and to the loop's length).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loop {
    /// First frame of the loop.
    pub start: usize,
    /// One past the loop's last frame.
    pub end: usize,
    /// Frames faded from the end of the loop into the frames before `start`.
    pub crossfade: usize,
}

/// Plays a sample buffer at a pitch ratio: one-shots and looped sampler voices.
///
/// The buffer isn't owned: pass it to every call as channels (`&[Vec<f32>]`, e.g.
/// `AudioFile::channels`, or `&[&[f32]]`; a mono `&[f32]` with [`next_mono`]). Output
/// channel `c` reads source channel `c % channels`, so a mono sample fills a stereo
/// output. Allocation-free per frame and per block.
///
/// [`next_mono`]: SamplePlayer::next_mono
#[derive(Debug, Clone)]
pub struct SamplePlayer {
    interpolation: Interpolation,
    position: f64,
    ratio: f64,
    looping: Option<Loop>,
    playing: bool,
}

impl SamplePlayer {
    /// A stopped player at ratio 1.0.
    pub fn new(interpolation: Interpolation) -> Self {
        Self {
            interpolation,
            position: 0.0,
            ratio: 1.0,
            looping: None,
            playing: false,
        }
    }

    /// The playback ratio for `note` from a sample recorded at `root_note`, recorded at
    /// `source_rate` and played at `output_rate`: `2^((note − root) / 12) · source /
    /// output`.
    pub fn pitch_ratio(note: f32, root_note: f32, source_rate: f64, output_rate: f64) -> f32 {
        let rates = (source_rate / output_rate) as f32;
        let rates = if rates.is_finite() && rates > 0.0 {
            rates
        } else {
            1.0
        };
        2.0_f32.powf((note - root_note) / 12.0) * rates
    }

    /// Source frames advanced per output frame (2.0 is an octave up), 0..=64; takes
    /// effect at the next frame, so it can be modulated (vibrato, glide).
    pub fn set_ratio(&mut self, ratio: f32) {
        self.ratio = crate::limits::clamp(ratio, 0.0, 64.0) as f64;
    }

    /// Source frames per output frame.
    pub fn ratio(&self) -> f32 {
        self.ratio as f32
    }

    /// Loop between two points, or `None` to play through to the end. Points past the
    /// end of the buffer are clamped to it while playing.
    pub fn set_loop(&mut self, looping: Option<Loop>) {
        self.looping = looping;
    }

    /// Starts (or restarts) playback `offset` frames into the source.
    pub fn start(&mut self, offset: f64) {
        self.position = if offset.is_finite() {
            offset.max(0.0)
        } else {
            0.0
        };
        self.playing = true;
    }

    /// Stops playing; [`next_frame`](Self::next_frame) then gives silence.
    pub fn stop(&mut self) {
        self.playing = false;
    }

    /// False once a one-shot has played past its last frame (or after [`stop`]).
    ///
    /// [`stop`]: SamplePlayer::stop
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// Current read position in source frames.
    pub fn position(&self) -> f64 {
        self.position
    }

    #[inline]
    fn read(&self, samples: &[f32], position: f64) -> f32 {
        match &self.interpolation {
            Interpolation::ZeroOrderHold => zero_order_hold(samples, position),
            Interpolation::Linear => linear(samples, position),
            Interpolation::Hermite => hermite(samples, position),
            Interpolation::Lagrange => lagrange(samples, position),
            Interpolation::Sinc(sinc) => sinc.read(samples, position, self.ratio as f32),
        }
    }

    /// The loop clamped to a buffer of `frames`: (start, end, crossfade), or `None` if
    /// it is empty.
    #[inline]
    fn active_loop(&self, frames: usize) -> Option<(f64, f64, f64)> {
        let looping = self.looping?;
        let end = looping.end.min(frames);
        if looping.start >= end {
            return None;
        }
        let crossfade = looping
            .crossfade
            .min(looping.start)
            .min(end - looping.start);
        Some((looping.start as f64, end as f64, crossfade as f64))
    }

    /// Writes the next frame into `out` (one value per output channel) and advances.
    /// Returns false (and writes zeros) when not playing.
    pub fn next_frame<C: AsRef<[f32]>>(&mut self, source: &[C], out: &mut [f32]) -> bool {
        let frames = source
            .iter()
            .map(|channel| channel.as_ref().len())
            .min()
            .unwrap_or(0);
        if !self.playing || frames == 0 {
            self.playing = false;
            out.fill(0.0);
            return false;
        }
        let position = self.position;
        let looping = self.active_loop(frames);
        // Inside the crossfade: also read the matching point before the loop start.
        let fade = looping.and_then(|(start, end, crossfade)| {
            let fade_start = end - crossfade;
            (crossfade > 0.0 && position >= fade_start && position < end)
                .then(|| (((position - fade_start) / crossfade) as f32, end - start))
        });
        for (c, value) in out.iter_mut().enumerate() {
            let samples = source[c % source.len()].as_ref();
            *value = self.read(samples, position);
            if let Some((t, length)) = fade {
                let other = self.read(samples, position - length);
                *value += (other - *value) * t;
            }
        }
        let next = position + self.ratio;
        self.position = match looping {
            Some((start, end, _)) if position < end && next >= end => {
                start + (next - start) % (end - start)
            }
            _ => next,
        };
        if looping.is_none_or(|(_, end, _)| position >= end) && self.position >= frames as f64 {
            self.playing = false;
        }
        true
    }

    /// [`next_frame`](SamplePlayer::next_frame) for a mono source and output.
    pub fn next_mono(&mut self, source: &[f32]) -> f32 {
        let mut out = [0.0];
        self.next_frame(std::slice::from_ref(&source), &mut out);
        out[0]
    }

    /// Fills `output` (one slice per channel, all the same length) and returns the
    /// frames played; after a one-shot ends the rest is zeros, as are channels past the
    /// 64th.
    pub fn fill<C: AsRef<[f32]>, O: AsMut<[f32]>>(
        &mut self,
        source: &[C],
        output: &mut [O],
    ) -> usize {
        let length = output
            .iter_mut()
            .map(|channel| channel.as_mut().len())
            .min()
            .unwrap_or(0);
        let mut frame = [0.0_f32; 64];
        let channels = output.len().min(frame.len());
        let mut played = 0;
        for n in 0..length {
            if self.next_frame(source, &mut frame[..channels]) {
                played = n + 1;
            }
            for (channel, value) in output.iter_mut().zip(&frame[..channels]) {
                channel.as_mut()[n] = *value;
            }
        }
        for channel in output.iter_mut().skip(channels) {
            channel.as_mut()[..length].fill(0.0);
        }
        played
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::rms;
    use std::f64::consts::TAU;

    fn sine(frames: usize, cycles_per_sample: f64) -> Vec<f32> {
        (0..frames)
            .map(|n| (TAU * cycles_per_sample * n as f64).sin() as f32)
            .collect()
    }

    /// Cycles per sample from upward zero crossings.
    fn frequency(samples: &[f32]) -> f64 {
        let crossings: Vec<usize> = samples
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| pair[0] < 0.0 && pair[1] >= 0.0)
            .map(|(n, _)| n)
            .collect();
        (crossings.len() - 1) as f64 / (crossings[crossings.len() - 1] - crossings[0]) as f64
    }

    #[test]
    fn absurd_positions_read_silence_promptly() {
        let tone = sine(1_000, 0.01);
        let sinc = Sinc::new(64, Window::BlackmanHarris, 16.0);
        let started = std::time::Instant::now();
        for position in [
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
            f32::INFINITY as f64,
            f32::NAN as f64,
            1e30,
            -1e30,
            i64::MAX as f64,
            i64::MIN as f64,
            -1_000.0,
            1e6,
        ] {
            assert_eq!(linear(&tone, position), 0.0, "{position}");
            assert_eq!(hermite(&tone, position), 0.0, "{position}");
            for ratio in [1.0, 16.0, f32::INFINITY, f32::NAN] {
                assert_eq!(sinc.read(&tone, position, ratio), 0.0, "{position}");
            }
        }
        let mut player = SamplePlayer::new(Interpolation::Sinc(sinc));
        for offset in [1e30, f64::INFINITY, f64::NAN, -1e30] {
            player.set_ratio(f32::INFINITY);
            player.start(offset);
            for _ in 0..4 {
                assert!(player.next_mono(&tone).is_finite());
            }
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn linear_and_hermite_interpolate() {
        let ramp = [0.0, 1.0, 2.0, 3.0];
        assert_eq!(linear(&ramp, 1.25), 1.25);
        assert_eq!(linear(&ramp, 3.5), 1.5); // past the end reads zero
        assert_eq!(linear(&ramp, f64::NAN), 0.0);
        // Catmull–Rom passes through samples and reproduces quadratics.
        let squares: Vec<f32> = (0..8).map(|n| (n * n) as f32).collect();
        assert_eq!(hermite(&squares, 3.0), 9.0);
        assert!((hermite(&squares, 2.5) - 6.25).abs() < 1e-5);
        assert!((hermite(&squares, 4.3) - 18.49).abs() < 1e-4);
        assert_eq!(hermite(&squares, -10.0), 0.0);
        // A low sine at fractional positions: Hermite is far closer than linear.
        let tone = sine(1_000, 0.05);
        let (mut linear_error, mut hermite_error) = (0.0_f32, 0.0_f32);
        for n in 100..900 {
            let position = n as f64 + 0.37;
            let truth = (TAU * 0.05 * position).sin() as f32;
            linear_error = linear_error.max((linear(&tone, position) - truth).abs());
            hermite_error = hermite_error.max((hermite(&tone, position) - truth).abs());
        }
        assert!(
            hermite_error < linear_error / 5.0,
            "{hermite_error} vs {linear_error}"
        );
    }

    #[test]
    fn lagrange_is_exact_for_quartics_and_hold_steps() {
        let quartic = |x: f64| (0.1 * x.powi(4) - 0.5 * x.powi(3) + x - 2.0) as f32;
        let samples: Vec<f32> = (0..10).map(|n| quartic(n as f64)).collect();
        for position in [2.0, 3.25, 4.5, 6.9] {
            let expected = quartic(position);
            let got = lagrange(&samples, position);
            assert!(
                (got - expected).abs() < 2e-3 * expected.abs().max(1.0),
                "{position}"
            );
        }
        let weights = lagrange_weights(0.0);
        assert_eq!(weights, [0.0, 0.0, 1.0, 0.0, 0.0]);
        assert!((lagrange_weights(0.37).iter().sum::<f32>() - 1.0).abs() < 1e-6);
        assert_eq!(zero_order_hold(&[1.0, 2.0, 3.0], 1.99), 2.0);
        assert_eq!(zero_order_hold(&[1.0, 2.0, 3.0], f64::NAN), 0.0);
        assert_eq!(lagrange(&[1.0, 2.0], -100.0), 0.0);
    }

    #[test]
    fn sinc_reads_band_limited_values() {
        let sinc = Sinc::default();
        assert_eq!(sinc.taps(), 32);
        let constant = vec![0.5; 200];
        assert!((sinc.read(&constant, 100.3, 1.0) - 0.5).abs() < 1e-4);
        assert!((sinc.read(&constant, 100.3, 3.0) - 0.5).abs() < 1e-3);
        // A tone at 0.3 of the sample rate, read between samples.
        let tone = sine(2_000, 0.15);
        let mut error = 0.0_f32;
        for n in 100..1_900 {
            let position = n as f64 + 0.61;
            let truth = (TAU * 0.15 * position).sin() as f32;
            error = error.max((sinc.read(&tone, position, 1.0) - truth).abs());
        }
        assert!(error < 1e-4, "sinc error {error}");
        assert_eq!(sinc.read(&tone, f64::INFINITY, 1.0), 0.0);
    }

    /// Reads `input` every `ratio` samples with `read`, skipping the edges.
    fn resample(input: &[f32], ratio: f64, read: impl Fn(f64) -> f32) -> Vec<f32> {
        let mut out = Vec::new();
        let mut position = 200.0;
        while position < input.len() as f64 - 200.0 {
            out.push(read(position));
            position += ratio;
        }
        out
    }

    #[test]
    fn sinc_removes_what_would_alias_when_reading_fast() {
        // A tone at 0.45 of the sample rate read at 1.7× lands at 0.765 of the output
        // rate: above Nyquist, so whatever comes out is aliasing.
        let tone = sine(40_000, 0.45);
        let sinc = Sinc::default();
        let aliased_linear = rms(&resample(&tone, 1.7, |p| linear(&tone, p)));
        let aliased_sinc = rms(&resample(&tone, 1.7, |p| sinc.read(&tone, p, 1.7)));
        let difference = 20.0 * (aliased_sinc / aliased_linear).log10();
        assert!(difference < -60.0, "sinc only {difference} dB below linear");
        // A tone below the output's Nyquist still passes at full level.
        let low = sine(40_000, 0.05);
        let passed = rms(&resample(&low, 1.7, |p| sinc.read(&low, p, 1.7)));
        assert!((passed / rms(&low) - 1.0).abs() < 0.01, "passband {passed}");
    }

    #[test]
    fn ratio_two_halves_the_duration_and_doubles_the_pitch() {
        let tone = sine(48_000, 440.0 / 48_000.0);
        for interpolation in [
            Interpolation::ZeroOrderHold,
            Interpolation::Linear,
            Interpolation::Hermite,
            Interpolation::Lagrange,
            Interpolation::Sinc(Sinc::default()),
        ] {
            let mut player = SamplePlayer::new(interpolation);
            player.set_ratio(SamplePlayer::pitch_ratio(72.0, 60.0, 48_000.0, 48_000.0));
            assert!((player.ratio() - 2.0).abs() < 1e-6);
            player.start(0.0);
            let mut out = Vec::new();
            while player.is_playing() {
                out.push(player.next_mono(&tone));
            }
            assert_eq!(out.len(), 24_000);
            let hz = frequency(&out) * 48_000.0;
            assert!((hz - 880.0).abs() < 0.5, "{hz} Hz");
            assert_eq!(player.next_mono(&tone), 0.0);
        }
        // Rate conversion folds into the ratio: a 44.1 kHz sample at 48 kHz.
        let ratio = SamplePlayer::pitch_ratio(60.0, 60.0, 44_100.0, 48_000.0);
        assert!((ratio - 0.91875).abs() < 1e-6);
    }

    #[test]
    fn loop_crossfade_has_no_discontinuity() {
        let step = 300.0 / 48_000.0;
        let tone = sine(48_000, step);
        // A loop whose length isn't a whole number of cycles: the jump clicks without a
        // crossfade.
        let looping = Loop {
            start: 10_000,
            end: 30_040,
            crossfade: 0,
        };
        let largest_jump = |crossfade: usize| {
            let mut player = SamplePlayer::new(Interpolation::Hermite);
            player.set_loop(Some(Loop {
                crossfade,
                ..looping
            }));
            player.set_ratio(1.3);
            player.start(5_000.0);
            let mut previous = player.next_mono(&tone);
            let mut jump = 0.0_f32;
            for _ in 0..200_000 {
                let value = player.next_mono(&tone);
                jump = jump.max((value - previous).abs());
                previous = value;
            }
            assert!(player.is_playing());
            assert!(player.position() < 30_040.0);
            jump
        };
        let natural = (TAU * step * 1.3) as f32;
        let clicking = largest_jump(0);
        assert!(clicking > 0.5, "no click without a crossfade ({clicking})");
        let smooth = largest_jump(2_000);
        assert!(
            smooth < natural * 1.05 + 2.0 * 1.3 / 2_000.0,
            "{smooth} vs {natural}"
        );
    }

    #[test]
    fn multichannel_and_block_processing() {
        let left = vec![1.0_f32; 100];
        let right = vec![-1.0_f32; 100];
        let mut player = SamplePlayer::new(Interpolation::Linear);
        player.start(10.0);
        let mut output = vec![vec![0.0; 128]; 2];
        let played = player.fill(&[left.as_slice(), right.as_slice()], &mut output);
        assert_eq!(played, 90);
        assert_eq!(output[0][0], 1.0);
        assert_eq!(output[1][0], -1.0);
        assert_eq!(output[0][89], 1.0);
        assert!(output[0][90..].iter().all(|x| *x == 0.0));
        assert!(!player.is_playing());
        // Mono source into stereo output.
        player.start(0.0);
        let mut stereo = [0.0; 2];
        assert!(player.next_frame(&[&left], &mut stereo));
        assert_eq!(stereo, [1.0, 1.0]);
        // Channels past the 64 a frame holds are silence, not left as they were.
        player.start(0.0);
        let mut wide = vec![vec![9.0; 8]; 66];
        assert_eq!(player.fill(&[left.as_slice()], &mut wide), 8);
        assert_eq!(
            (&wide[63], &wide[64], &wide[65]),
            (&vec![1.0; 8], &vec![0.0; 8], &vec![0.0; 8])
        );
        // Degenerate input: nothing to play.
        let empty: [&[f32]; 0] = [];
        assert!(!player.next_frame(&empty, &mut stereo));
        player.set_ratio(f32::NAN);
        assert_eq!(player.ratio(), 0.0);
    }
}
