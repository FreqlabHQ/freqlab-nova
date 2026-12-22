//! Modulation effects as primitives: a modulated-delay [`Chorus`] and an allpass-chain
//! [`Phaser`]. Each handles mono or a stereo pair (the right channel's LFO a quarter
//! cycle ahead, for width), has its own dry/wet mix, and allocates only in `new`.

use std::f32::consts::{PI, TAU};

use crate::delay::DelayLine;
use crate::limits::{clamp, snap};
use crate::smooth::OnePoleSmoother;

/// Longest centre delay the chorus accepts; depth can swing up to twice it.
const MAX_CENTER_MS: f32 = 100.0;

const STEREO_OFFSET: f32 = 0.25;

/// The sine LFO both effects sweep with: one phase, read a quarter cycle ahead for the
/// right channel. (Not [`crate::Lfo`], whose step is rounded differently and which has
/// no second read.)
#[derive(Debug, Clone, Copy)]
struct SweepLfo {
    // f64: an f32 phase drifts at LFO rates (see `Lfo`).
    phase: f64,
    step: f64,
}

impl SweepLfo {
    const fn new() -> Self {
        Self {
            phase: 0.0,
            step: 0.0,
        }
    }

    /// The rate in Hz, limited to 0 (NaN too) ..= Nyquist.
    fn set_rate(&mut self, hz: f32, sample_rate: f32) {
        self.step = f64::from(clamp(hz / sample_rate, 0.0, 0.5));
    }

    /// The sine for `channel` (0 or 1) at the current phase, in -1..=1.
    #[inline]
    fn value(&self, channel: usize) -> f32 {
        let offset = channel as f32 * STEREO_OFFSET;
        (TAU * (self.phase as f32 + offset)).sin()
    }

    #[inline]
    fn advance(&mut self) {
        self.phase += self.step;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
    }

    fn reset(&mut self) {
        self.phase = 0.0;
    }
}

/// Chorus/flanger: the input mixed with copies read from a delay whose time a sine LFO
/// sweeps. Short centre delays (1–5 ms) with feedback flange; longer ones (7–30 ms)
/// chorus.
#[derive(Debug, Clone)]
pub struct Chorus {
    lines: [DelayLine; 2],
    feedback_state: [f32; 2],
    lfo: SweepLfo,
    depth: f32,
    center: OnePoleSmoother,
    feedback: f32,
    mix: OnePoleSmoother,
    sample_rate: f32,
}

impl Chorus {
    /// Defaults: 1 Hz, depth 0.25, 7 ms centre, no feedback, mix 0.5. A non-positive or
    /// NaN sample rate (before activation) is taken as 48 kHz.
    pub fn new(sample_rate: f64) -> Self {
        let sample_rate = crate::limits::usable_rate_or_default(sample_rate);
        let capacity = (2.0 * f64::from(MAX_CENTER_MS) * 0.001 * sample_rate).ceil() as usize + 4;
        let mut chorus = Self {
            lines: [DelayLine::new(capacity), DelayLine::new(capacity)],
            feedback_state: [0.0; 2],
            lfo: SweepLfo::new(),
            depth: 0.25,
            center: OnePoleSmoother::new((7.0 * 0.001 * sample_rate) as f32, 50.0, sample_rate),
            feedback: 0.0,
            mix: OnePoleSmoother::new(0.5, 10.0, sample_rate),
            sample_rate: sample_rate as f32,
        };
        chorus.set_rate(1.0);
        chorus
    }

    /// LFO rate in Hz.
    pub fn set_rate(&mut self, hz: f32) {
        self.lfo.set_rate(hz, self.sample_rate);
    }

    /// 0..=1: how far the delay swings around the centre (1 sweeps 0 to twice it).
    pub fn set_depth(&mut self, depth: f32) {
        self.depth = clamp(depth, 0.0, 1.0);
    }

    /// Centre delay in ms, 1..=100 (smoothed).
    pub fn set_center_delay_ms(&mut self, ms: f32) {
        self.center
            .set(clamp(ms, 1.0, MAX_CENTER_MS) * 0.001 * self.sample_rate);
    }

    /// -0.95..=0.95: delayed signal fed back into the delay (flanger resonance).
    pub fn set_feedback(&mut self, feedback: f32) {
        self.feedback = clamp(feedback, -0.95, 0.95);
    }

    /// 0 (dry) ..= 1 (wet only), smoothed.
    pub fn set_mix(&mut self, mix: f32) {
        self.mix.set(clamp(mix, 0.0, 1.0));
    }

    #[inline]
    fn tick(&mut self, channel: usize, x: f32, center: f32, mix: f32) -> f32 {
        let lfo = self.lfo.value(channel);
        let delay = center * (1.0 + self.depth * lfo);
        let line = &mut self.lines[channel];
        // A NaN or infinite input would circulate through the feedback for good (even at
        // zero feedback, 0 × NaN is NaN): it goes into the line as silence. So does a
        // tail that has decayed to nothing, before the feedback takes it to subnormals.
        let input = x + self.feedback * self.feedback_state[channel];
        line.push(if input.is_finite() { snap(input) } else { 0.0 });
        let wet = line.read_hermite(delay);
        self.feedback_state[channel] = if wet.is_finite() { wet } else { 0.0 };
        x * (1.0 - mix) + wet * mix
    }

    /// One channel in place.
    pub fn process_block(&mut self, samples: &mut [f32]) {
        for sample in samples {
            let (center, mix) = (self.center.next(), self.mix.next());
            *sample = self.tick(0, *sample, center, mix);
            self.lfo.advance();
        }
    }

    /// A stereo pair in place, with the LFO offset between channels.
    pub fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let (center, mix) = (self.center.next(), self.mix.next());
            *l = self.tick(0, *l, center, mix);
            *r = self.tick(1, *r, center, mix);
            self.lfo.advance();
        }
    }

    /// Clears the delay lines, restarts the LFO and jumps the smoothed settings to their
    /// targets.
    pub fn reset(&mut self) {
        for line in &mut self.lines {
            line.reset();
        }
        self.feedback_state = [0.0; 2];
        self.lfo.reset();
        self.center.snap();
        self.mix.snap();
    }
}

const PHASER_STAGES: usize = 6;

/// Phaser: six first-order allpasses whose corner an LFO sweeps around a centre frequency,
/// mixed with the dry signal so the phase shift becomes moving notches.
#[derive(Debug, Clone)]
pub struct Phaser {
    states: [[f32; PHASER_STAGES]; 2],
    last: [f32; 2],
    lfo: SweepLfo,
    depth: f32,
    center: OnePoleSmoother,
    feedback: f32,
    mix: OnePoleSmoother,
    sample_rate: f32,
}

impl Phaser {
    /// Defaults: 1 Hz, depth 0.5, 1 kHz centre, no feedback, mix 0.5. A non-positive or
    /// NaN sample rate (before activation) is taken as 48 kHz.
    pub fn new(sample_rate: f64) -> Self {
        let sample_rate = crate::limits::usable_rate_or_default(sample_rate);
        let mut phaser = Self {
            states: [[0.0; PHASER_STAGES]; 2],
            last: [0.0; 2],
            lfo: SweepLfo::new(),
            depth: 0.5,
            center: OnePoleSmoother::new(1_000.0, 50.0, sample_rate),
            feedback: 0.0,
            mix: OnePoleSmoother::new(0.5, 10.0, sample_rate),
            sample_rate: sample_rate as f32,
        };
        phaser.set_rate(1.0);
        phaser
    }

    /// LFO rate in Hz.
    pub fn set_rate(&mut self, hz: f32) {
        self.lfo.set_rate(hz, self.sample_rate);
    }

    /// 0..=1: the sweep, up to ±2 octaves around the centre.
    pub fn set_depth(&mut self, depth: f32) {
        self.depth = clamp(depth, 0.0, 1.0);
    }

    /// Centre of the sweep in Hz (smoothed). With depth 0 the notch sits here.
    pub fn set_center_frequency(&mut self, hz: f32) {
        self.center.set(clamp(hz, 20.0, self.sample_rate * 0.45));
    }

    /// -0.95..=0.95: deepens and sharpens the notches.
    pub fn set_feedback(&mut self, feedback: f32) {
        self.feedback = clamp(feedback, -0.95, 0.95);
    }

    /// 0 (dry) ..= 1 (allpassed only, no notches), smoothed; 0.5 gives the deepest notches.
    pub fn set_mix(&mut self, mix: f32) {
        self.mix.set(clamp(mix, 0.0, 1.0));
    }

    #[inline]
    fn tick(&mut self, channel: usize, x: f32, center: f32, mix: f32) -> f32 {
        let lfo = self.lfo.value(channel);
        let frequency = clamp(
            center * (2.0 * self.depth * lfo).exp2(),
            20.0,
            self.sample_rate * 0.45,
        );
        let g = (PI * frequency / self.sample_rate).tan();
        let big_g = g / (1.0 + g);
        let mut signal = x + self.feedback * self.last[channel];
        for state in &mut self.states[channel] {
            // TPT one-pole low-pass; allpass = 2·low - input.
            let v = (signal - *state) * big_g;
            let low = v + *state;
            *state = low + v;
            signal = 2.0 * low - signal;
        }
        if !signal.is_finite() {
            // A NaN or infinite input: clear this channel rather than keep it in the
            // allpass states and the feedback for good.
            self.states[channel] = [0.0; PHASER_STAGES];
            self.last[channel] = 0.0;
            return x * (1.0 - mix);
        }
        self.last[channel] = signal;
        x * (1.0 - mix) + signal * mix
    }

    /// One channel in place.
    pub fn process_block(&mut self, samples: &mut [f32]) {
        for sample in samples {
            let (center, mix) = (self.center.next(), self.mix.next());
            *sample = self.tick(0, *sample, center, mix);
            self.lfo.advance();
        }
        self.snap_to_zero();
    }

    /// A stereo pair in place, with the LFO offset between channels.
    pub fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let (center, mix) = (self.center.next(), self.mix.next());
            *l = self.tick(0, *l, center, mix);
            *r = self.tick(1, *r, center, mix);
            self.lfo.advance();
        }
        self.snap_to_zero();
    }

    /// Zeroes tiny allpass and feedback state at the end of a block, so the tail ends
    /// in silence instead of on subnormals.
    fn snap_to_zero(&mut self) {
        for value in self.states.iter_mut().flatten().chain(&mut self.last) {
            *value = snap(*value);
        }
    }

    /// Clears the allpasses, restarts the LFO and jumps the smoothed settings to their
    /// targets.
    pub fn reset(&mut self) {
        self.states = [[0.0; PHASER_STAGES]; 2];
        self.last = [0.0; 2];
        self.lfo.reset();
        self.center.snap();
        self.mix.snap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;

    fn noise(len: usize) -> Vec<f32> {
        let mut noise = crate::osc::Noise::new(9);
        (0..len).map(|_| noise.next_sample()).collect()
    }

    #[test]
    fn a_nan_input_doesnt_stick_in_the_feedback() {
        let mut chorus = Chorus::new(SR);
        let mut phaser = Phaser::new(SR);
        phaser.set_feedback(0.5);
        let mut left = noise(256);
        let mut right = noise(256);
        left[10] = f32::NAN;
        right[20] = f32::INFINITY;
        chorus.process_stereo(&mut left, &mut right);
        phaser.process_stereo(&mut left, &mut right);
        // Once the bad sample has left the delay line, the output is clean again.
        let mut left = noise(SR as usize / 2);
        let mut right = noise(SR as usize / 2);
        chorus.process_stereo(&mut left, &mut right);
        phaser.process_stereo(&mut left, &mut right);
        let tail = left.len() - 1_000;
        assert!(
            left[tail..]
                .iter()
                .chain(&right[tail..])
                .all(|x| x.is_finite())
        );
    }

    #[test]
    fn nan_settings_dont_poison_the_output() {
        let mut chorus = Chorus::new(SR);
        let mut phaser = Phaser::new(SR);
        chorus.set_rate(f32::NAN);
        chorus.set_depth(f32::NAN);
        chorus.set_center_delay_ms(f32::NAN);
        chorus.set_feedback(f32::NAN);
        chorus.set_mix(f32::NAN);
        phaser.set_rate(f32::NAN);
        phaser.set_depth(f32::NAN);
        phaser.set_center_frequency(f32::NAN);
        phaser.set_feedback(f32::NAN);
        phaser.set_mix(f32::NAN);
        let mut a = noise(4_096);
        let mut b = a.clone();
        chorus.process_block(&mut a);
        phaser.process_block(&mut b);
        assert!(a.iter().chain(&b).all(|x| x.is_finite()));
    }

    #[test]
    fn chorus_is_dry_at_mix_zero_and_decays() {
        let mut chorus = Chorus::new(SR);
        chorus.set_mix(0.0);
        chorus.set_feedback(0.7);
        chorus.reset();
        let input = noise(4_800);
        let mut output = input.clone();
        chorus.process_block(&mut output);
        assert_eq!(input, output);

        chorus.set_mix(0.5);
        chorus.set_depth(0.5);
        chorus.set_center_delay_ms(3.0);
        chorus.reset();
        let mut left = noise(48_000);
        left[24_000..].fill(0.0);
        let mut right = left.clone();
        chorus.process_stereo(&mut left, &mut right);
        assert!(left.iter().chain(&right).all(|x| x.is_finite()));
        assert!(left != right, "the channels' LFOs differ");
        let tail = left[47_000..].iter().fold(0.0, |m: f32, x| m.max(x.abs()));
        assert!(tail < 1e-4, "feedback dies away: {tail}");
    }

    #[test]
    fn the_chorus_delay_moves_with_its_lfo() {
        // An impulse train through a wet-only chorus: each impulse comes out after the
        // current delay, so the delays differ over an LFO cycle.
        let mut chorus = Chorus::new(SR);
        chorus.set_mix(1.0);
        chorus.set_rate(2.0);
        chorus.set_depth(0.5);
        chorus.set_center_delay_ms(10.0);
        chorus.reset();
        let period = 4_800; // 10 per second, 5 per LFO cycle
        let mut signal = vec![0.0; SR as usize];
        for at in (0..signal.len()).step_by(period) {
            signal[at] = 1.0;
        }
        chorus.process_block(&mut signal);
        let delays: Vec<usize> = signal
            .chunks(period)
            .map(|chunk| {
                (0..chunk.len())
                    .max_by(|&a, &b| chunk[a].abs().total_cmp(&chunk[b].abs()))
                    .unwrap()
            })
            .collect();
        let (low, high) = (delays.iter().min().unwrap(), delays.iter().max().unwrap());
        // 10 ms ± 50%: 240 to 720 samples at 48 kHz.
        assert!(*low >= 230 && *high <= 730, "{delays:?}");
        assert!(high - low > 200, "the delay swings: {delays:?}");
    }

    #[test]
    fn phaser_notches_at_its_centre_and_decays() {
        let mut phaser = Phaser::new(SR);
        phaser.set_depth(0.0);
        phaser.set_center_frequency(1_000.0);
        phaser.reset();
        let gain = |phaser: &mut Phaser, f: f32| {
            phaser.reset();
            let mut block: Vec<f32> = (0..24_000)
                .map(|n| (TAU * f * n as f32 / SR as f32).sin())
                .collect();
            phaser.process_block(&mut block);
            block[12_000..].iter().fold(0.0, |m: f32, x| m.max(x.abs()))
        };
        assert!(gain(&mut phaser, 1_000.0) < 0.01, "notch at the centre");
        assert!(gain(&mut phaser, 30.0) > 0.95);
        phaser.set_mix(0.0);
        assert!(
            (gain(&mut phaser, 1_000.0) - 1.0).abs() < 1e-3,
            "dry at mix 0"
        );

        let mut phaser = Phaser::new(SR);
        phaser.set_feedback(0.9);
        phaser.set_depth(1.0);
        let mut left = noise(48_000);
        left[24_000..].fill(0.0);
        let mut right = left.clone();
        phaser.process_stereo(&mut left, &mut right);
        assert!(left.iter().chain(&right).all(|x| x.is_finite()));
        let tail = right[47_000..].iter().fold(0.0, |m: f32, x| m.max(x.abs()));
        assert!(tail < 1e-4, "{tail}");
    }
}
