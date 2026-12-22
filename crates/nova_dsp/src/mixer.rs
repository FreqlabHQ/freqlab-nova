//! Dry/wet mixing with latency compensation. When the wet path adds latency (an
//! oversampler, a lookahead limiter, a convolver, linear-phase FIR), the dry signal has
//! to be delayed by the same amount or the mix comb-filters.
//!
//! Per block: [`DryWetMixer::push_dry`] with the input before processing, process the
//! block (the wet path), then [`DryWetMixer::mix_wet`] on the processed block.

use crate::delay::DelayLine;

/// Equal-power crossfade gains for `mix` in 0 (all `a`) ..= 1 (all `b`).
#[inline]
pub fn crossfade_equal_power(mix: f32) -> (f32, f32) {
    let angle = crate::limits::clamp(mix, 0.0, 1.0) * std::f32::consts::FRAC_PI_2;
    (angle.cos(), angle.sin())
}

/// How the mix control maps to the dry and wet gains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MixCurve {
    /// `dry = 1 - mix`, `wet = mix`: sums to unity for correlated signals (-6 dB each
    /// in the middle). Right for parallel processing of the same material.
    Linear,
    /// `dry = cos`, `wet = sin`: constant power (-3 dB each in the middle). Right when the
    /// wet signal is decorrelated from the dry (reverbs, delays).
    EqualPower,
    /// Both at full level up to the middle, then the other fades: `dry = 2·min(½, 1 −
    /// mix)`, `wet = 2·min(½, mix)` (0 dB each in the middle).
    Balanced,
    /// Sine curves raised to 1.5: -4.5 dB each in the middle.
    SineThreeHalves,
    /// Sine curves squared: -6 dB each in the middle, sums to unity like `Linear`.
    SineSquared,
    /// `dry = √(1 − mix)`, `wet = √mix`: constant power, -3 dB in the middle.
    SquareRoot,
    /// The square-root curves raised to 1.5: -4.5 dB in the middle.
    SquareRootThreeHalves,
}

impl MixCurve {
    /// (dry, wet) gains for `mix` in 0..=1.
    #[inline]
    pub fn gains(self, mix: f32) -> (f32, f32) {
        let mix = crate::limits::clamp(mix, 0.0, 1.0);
        match self {
            MixCurve::Linear => (1.0 - mix, mix),
            MixCurve::EqualPower => crossfade_equal_power(mix),
            MixCurve::Balanced => (2.0 * (1.0 - mix).min(0.5), 2.0 * mix.min(0.5)),
            MixCurve::SineThreeHalves => {
                // cos(π/2) is a hair below zero in f32: clamp before the power (NaN).
                let (dry, wet) = crossfade_equal_power(mix);
                (dry.max(0.0).powf(1.5), wet.max(0.0).powf(1.5))
            }
            MixCurve::SineSquared => {
                let (dry, wet) = crossfade_equal_power(mix);
                (dry * dry, wet * wet)
            }
            MixCurve::SquareRoot => ((1.0 - mix).sqrt(), mix.sqrt()),
            MixCurve::SquareRootThreeHalves => ((1.0 - mix).sqrt().powf(1.5), mix.sqrt().powf(1.5)),
        }
    }
}

/// One channel's dry/wet mixer. Allocates in [`DryWetMixer::new`] only.
#[derive(Debug, Clone)]
pub struct DryWetMixer {
    delay: DelayLine,
    /// The delayed dry block waiting for its wet block.
    dry: Vec<f32>,
    pending: usize,
    latency: usize,
    curve: MixCurve,
    mix: f32,
    /// Gains at the end of the last mixed block (ramped from, so changes don't click).
    gains: (f32, f32),
}

impl DryWetMixer {
    /// `max_latency` samples of dry delay at most; `max_block` the largest host block.
    pub fn new(max_latency: u32, max_block: usize, curve: MixCurve) -> Self {
        let mix = 1.0;
        Self {
            delay: DelayLine::new(max_latency.max(1) as usize),
            dry: vec![0.0; max_block.max(1)],
            pending: 0,
            latency: 0,
            curve,
            mix,
            gains: curve.gains(mix),
        }
    }

    /// The wet path's latency in samples (e.g.
    /// [`Oversampler::latency`](crate::Oversampler::latency)).
    pub fn set_latency(&mut self, samples: u32) {
        self.latency = (samples as usize).min(self.delay.capacity());
    }

    /// 0 (dry) ..= 1 (wet); ramped across the next block.
    pub fn set_mix(&mut self, mix: f32) {
        self.mix = crate::limits::clamp(mix, 0.0, 1.0);
    }

    /// Changes the mix curve; the gains ramp to it across the next block.
    pub fn set_curve(&mut self, curve: MixCurve) {
        self.curve = curve;
    }

    /// Mixes `samples` with what `wet` makes of them, in place: stores the dry signal,
    /// runs `wet` on the block, and mixes the two. A block longer than `max_block` is
    /// processed in pieces of `max_block`, with `wet` called once per piece.
    pub fn process_block(&mut self, samples: &mut [f32], mut wet: impl FnMut(&mut [f32])) {
        for chunk in samples.chunks_mut(self.dry.len()) {
            self.push_dry(chunk);
            wet(chunk);
            self.mix_wet(chunk);
        }
    }

    /// Stores the unprocessed block, delayed by the latency, for the next
    /// [`mix_wet`](Self::mix_wet): the two-call form of
    /// [`process_block`](Self::process_block), for wet paths that can't run inside a
    /// callback (a stereo effect between two mixers, say). It holds one block of at
    /// most `max_block` samples: of a longer one only the first `max_block` are mixed,
    /// so split longer blocks before calling.
    pub fn push_dry(&mut self, dry: &[f32]) {
        debug_assert!(
            dry.len() <= self.dry.len(),
            "DryWetMixer::push_dry: {} samples, but it was built for blocks of at most {} \
             (use process_block, or split the block)",
            dry.len(),
            self.dry.len()
        );
        let n = dry.len().min(self.dry.len());
        for (stored, &x) in self.dry.iter_mut().zip(&dry[..n]) {
            self.delay.push(x);
            *stored = self.delay.read(self.latency);
        }
        self.pending = n;
    }

    /// Mixes the stored dry block into `wet` (the processed block, same length).
    pub fn mix_wet(&mut self, wet: &mut [f32]) {
        let n = wet.len().min(self.pending);
        let (start_dry, start_wet) = self.gains;
        let (end_dry, end_wet) = self.curve.gains(self.mix);
        let step = 1.0 / n.max(1) as f32;
        for (i, (out, dry)) in wet[..n].iter_mut().zip(&self.dry).enumerate() {
            let t = (i + 1) as f32 * step;
            let dry_gain = start_dry + (end_dry - start_dry) * t;
            let wet_gain = start_wet + (end_wet - start_wet) * t;
            *out = *out * wet_gain + dry * dry_gain;
        }
        self.gains = (end_dry, end_wet);
        self.pending = 0;
    }

    /// Clears the dry delay and jumps to the current mix.
    pub fn reset(&mut self) {
        self.delay.reset();
        self.pending = 0;
        self.gains = self.curve.gains(self.mix);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mixing_rule_has_its_middle_level() {
        let db = |gain: f32| 20.0 * gain.log10();
        for (curve, middle_db) in [
            (MixCurve::Linear, -6.02),
            (MixCurve::EqualPower, -3.01),
            (MixCurve::Balanced, 0.0),
            (MixCurve::SineThreeHalves, -4.52),
            (MixCurve::SineSquared, -6.02),
            (MixCurve::SquareRoot, -3.01),
            (MixCurve::SquareRootThreeHalves, -4.52),
        ] {
            let (dry, wet) = curve.gains(0.5);
            assert!(
                (db(dry) - middle_db).abs() < 0.01 && (db(wet) - middle_db).abs() < 0.01,
                "{curve:?}"
            );
            assert_eq!(curve.gains(0.0), (1.0, 0.0), "{curve:?} all dry");
            let (dry, wet) = curve.gains(1.0);
            assert!(
                dry.abs() < 1e-6 && (wet - 1.0).abs() < 1e-6,
                "{curve:?} all wet"
            );
        }
    }

    #[test]
    fn dry_is_delayed_to_line_up_with_the_wet_path() {
        let mut mixer = DryWetMixer::new(64, 128, MixCurve::Linear);
        mixer.set_latency(10);
        mixer.set_mix(0.5);
        mixer.reset();
        // The "wet path" is a 10-sample delay: the mix must be the impulse at 10, intact.
        let mut input = vec![0.0_f32; 128];
        input[0] = 1.0;
        let mut wet = vec![0.0_f32; 128];
        wet[10] = 1.0;
        mixer.push_dry(&input);
        mixer.mix_wet(&mut wet);
        for (n, &y) in wet.iter().enumerate() {
            let expected = if n == 10 { 1.0 } else { 0.0 };
            assert!((y - expected).abs() < 1e-6, "{n}: {y}");
        }
    }

    #[test]
    fn a_block_longer_than_max_block_is_mixed_whole_in_pieces() {
        let input: Vec<f32> = (0..64 * 3 + 5).map(|n| (n as f32 * 0.37).sin()).collect();
        let shape = |block: &mut [f32]| block.iter_mut().for_each(|x| *x = (*x * 2.0).tanh());
        let mut whole = DryWetMixer::new(16, 64, MixCurve::EqualPower);
        whole.set_latency(7);
        whole.set_mix(0.3);
        let mut pieces = whole.clone();
        let mut expected = input.clone();
        for block in expected.chunks_mut(64) {
            pieces.push_dry(block);
            shape(block);
            pieces.mix_wet(block);
        }
        let mut output = input.clone();
        whole.process_block(&mut output, shape);
        assert_eq!(output, expected);
        assert!(output[64..].iter().zip(&input[64..]).any(|(y, x)| y != x));
    }

    #[test]
    fn curves_and_ramps() {
        let (dry, wet) = MixCurve::EqualPower.gains(0.5);
        assert!((dry - wet).abs() < 1e-6 && (dry * dry + wet * wet - 1.0).abs() < 1e-6);
        assert_eq!(MixCurve::Linear.gains(0.25), (0.75, 0.25));
        let mut mixer = DryWetMixer::new(16, 64, MixCurve::EqualPower);
        mixer.set_mix(0.0);
        mixer.reset();
        let ones = [1.0_f32; 64];
        let mut wet = [0.0_f32; 64];
        mixer.push_dry(&ones);
        mixer.mix_wet(&mut wet);
        assert!(wet.iter().all(|&x| x == 1.0), "dry only at mix 0");
        // A mix change ramps over the block instead of jumping.
        mixer.set_mix(1.0);
        let mut wet = [0.0_f32; 64];
        mixer.push_dry(&ones);
        mixer.mix_wet(&mut wet);
        assert!(wet[0] > 0.9 && wet[63].abs() < 1e-6);
        for pair in wet.windows(2) {
            assert!(pair[1] <= pair[0]);
        }
    }
}
