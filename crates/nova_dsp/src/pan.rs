//! Stereo panning with seven pan rules: [`pan_gains`] for the gains, [`Panner`] to apply
//! them to a block with a click-free ramp.

use crate::limits::clamp;
use crate::mixer::{MixCurve, crossfade_equal_power};
use crate::smooth::LinearRamp;
use std::f32::consts::{FRAC_PI_2, SQRT_2};

/// How the left and right gains follow the pan position. The gains include a boost that
/// cancels each law's centre attenuation, so every rule is at unity (0 dB) in each
/// channel at the centre.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum PanRule {
    /// Unity in the centre; panning only turns the far side down (a balance control).
    #[default]
    Balanced,
    /// Linear gains: each side rises to +6 dB at its extreme.
    Linear,
    /// Sine law: constant power, -3 dB in the centre before the boost.
    Sine,
    /// Sine law to the 1.5th power: -4.5 dB in the centre before the boost.
    SineThreeHalves,
    /// Sine squared: -6 dB in the centre before the boost (constant amplitude).
    SineSquared,
    /// Square-root law: constant power.
    SquareRoot,
    /// Square root to the 1.5th power.
    SquareRootThreeHalves,
}

/// Left and right gains for `pan` in -1 (left) ..= 1 (right) (NaN pans to the left; out
/// of range is clamped).
pub fn pan_gains(rule: PanRule, pan: f32) -> (f32, f32) {
    let right = right_share(pan);
    let left = 1.0 - right;
    let sine = |x: f32| (FRAC_PI_2 * x).sin();
    let boost_4p5 = 2.0_f32.powf(0.75);
    let (l, r, boost) = match rule {
        PanRule::Balanced => (left.min(0.5), right.min(0.5), 2.0),
        PanRule::Linear => (left, right, 2.0),
        PanRule::Sine => (sine(left), sine(right), SQRT_2),
        PanRule::SineThreeHalves => (sine(left).powf(1.5), sine(right).powf(1.5), boost_4p5),
        PanRule::SineSquared => (sine(left).powi(2), sine(right).powi(2), 2.0),
        PanRule::SquareRoot => (left.sqrt(), right.sqrt(), SQRT_2),
        PanRule::SquareRootThreeHalves => {
            (left.sqrt().powf(1.5), right.sqrt().powf(1.5), boost_4p5)
        }
    };
    (l * boost, r * boost)
}

/// A stereo panner: pan position and rule, with the gains ramped over 50 ms so moving the
/// pan doesn't click. Allocation-free.
#[derive(Debug, Clone)]
pub struct Panner {
    rule: PanRule,
    pan: f32,
    ramp_samples: usize,
    left: LinearRamp,
    right: LinearRamp,
}

impl Panner {
    /// Centred, ramping over 50 ms at `sample_rate` (48 kHz if it isn't usable).
    pub fn new(rule: PanRule, sample_rate: f64) -> Self {
        let mut panner = Self {
            rule,
            pan: 0.0,
            ramp_samples: 0,
            left: LinearRamp::new(1.0),
            right: LinearRamp::new(1.0),
        };
        panner.set_sample_rate(sample_rate);
        panner.update(true);
        panner
    }

    /// Recomputes the ramp length (50 ms); unusable rates are ignored.
    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        if crate::limits::is_usable_rate(sample_rate) {
            self.ramp_samples = (0.05 * sample_rate).round() as usize;
        } else if self.ramp_samples == 0 {
            self.ramp_samples = 2_400;
        }
    }

    /// Changes the pan rule; the gains ramp to it.
    pub fn set_rule(&mut self, rule: PanRule) {
        self.rule = rule;
        self.update(false);
    }

    /// -1 (left) ..= 1 (right); ramps from the current gains.
    pub fn set_pan(&mut self, pan: f32) {
        self.pan = clamp(pan, -1.0, 1.0);
        self.update(false);
    }

    /// The pan position, -1 (left) ..= 1 (right).
    pub fn pan(&self) -> f32 {
        self.pan
    }

    /// The pan rule in use.
    pub fn rule(&self) -> PanRule {
        self.rule
    }

    /// Jumps to the target gains (no ramp), e.g. before the first block.
    pub fn reset(&mut self) {
        self.update(true);
    }

    fn update(&mut self, jump: bool) {
        let (left, right) = pan_gains(self.rule, self.pan);
        let samples = if jump { 0 } else { self.ramp_samples };
        self.left.retarget(left, samples);
        self.right.retarget(right, samples);
    }

    /// Pans one stereo frame.
    #[inline]
    pub fn process_sample(&mut self, left: f32, right: f32) -> (f32, f32) {
        (left * self.left.next(), right * self.right.next())
    }

    /// Pans a stereo block in place (each channel scaled by its gain).
    pub fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            (*l, *r) = self.process_sample(*l, *r);
        }
    }

    /// Pans a mono source into a stereo pair (the input feeds both sides).
    pub fn process_mono(&mut self, input: &[f32], left: &mut [f32], right: &mut [f32]) {
        for ((x, l), r) in input.iter().zip(left.iter_mut()).zip(right.iter_mut()) {
            (*l, *r) = self.process_sample(*x, *x);
        }
    }
}

/// Constant-power pan: `pan` in -1 (left) ..= 1 (right) → (left gain, right gain), both
/// 1/√2 in the centre.
#[inline]
pub fn pan_constant_power(pan: f32) -> (f32, f32) {
    crossfade_equal_power(right_share(pan))
}

/// Linear pan (−6 dB in the centre).
#[inline]
pub fn pan_linear(pan: f32) -> (f32, f32) {
    MixCurve::Linear.gains(right_share(pan))
}

/// Where `pan` (-1 ..= 1, clamped; NaN is the left) sits from the left, 0 ..= 1.
#[inline]
fn right_share(pan: f32) -> f32 {
    0.5 * (clamp(pan, -1.0, 1.0) + 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::level::gain_to_db;

    #[test]
    fn every_pan_rule_is_unity_at_the_centre_and_silences_the_far_side() {
        let rules = [
            PanRule::Balanced,
            PanRule::Linear,
            PanRule::Sine,
            PanRule::SineThreeHalves,
            PanRule::SineSquared,
            PanRule::SquareRoot,
            PanRule::SquareRootThreeHalves,
        ];
        // Every rule is unity in both channels at the centre (the boost cancels the law).
        for rule in rules {
            let (l, r) = pan_gains(rule, 0.0);
            assert!((l - 1.0).abs() < 1e-6 && (r - 1.0).abs() < 1e-6, "{rule:?}");
            let (l, r) = pan_gains(rule, 1.0);
            assert!(l.abs() < 1e-6, "{rule:?} hard right silences the left");
            let (ml, mr) = pan_gains(rule, -1.0);
            assert!(
                (ml - r).abs() < 1e-6 && mr.abs() < 1e-6,
                "{rule:?} mirrored"
            );
        }
        // The hard-side gain shows each law's centre attenuation (before the boost).
        let side_db = |rule| gain_to_db(pan_gains(rule, 1.0).1);
        assert!((side_db(PanRule::Balanced) - 0.0).abs() < 1e-4);
        assert!((side_db(PanRule::Linear) - 6.02).abs() < 0.01);
        assert!((side_db(PanRule::Sine) - 3.01).abs() < 0.01);
        assert!((side_db(PanRule::SineThreeHalves) - 4.52).abs() < 0.01);
        assert!((side_db(PanRule::SineSquared) - 6.02).abs() < 0.01);
        assert!((side_db(PanRule::SquareRoot) - 3.01).abs() < 0.01);
        assert!((side_db(PanRule::SquareRootThreeHalves) - 4.52).abs() < 0.01);
        let (l, r) = pan_gains(PanRule::Sine, 0.5);
        assert!((l - SQRT_2 * (FRAC_PI_2 * 0.25).sin()).abs() < 1e-6);
        assert!((r - SQRT_2 * (FRAC_PI_2 * 0.75).sin()).abs() < 1e-6);
        let (l, r) = pan_gains(PanRule::Balanced, 0.5);
        assert_eq!((l, r), (0.5, 1.0));
        let (l, r) = pan_gains(PanRule::SquareRootThreeHalves, 0.5);
        assert!((l - 0.25_f32.sqrt().powf(1.5) * 2.0_f32.powf(0.75)).abs() < 1e-6);
        assert!((r - 0.75_f32.sqrt().powf(1.5) * 2.0_f32.powf(0.75)).abs() < 1e-6);
        assert_eq!(pan_gains(PanRule::Linear, f32::NAN), (2.0, 0.0));
    }

    #[test]
    fn the_panner_ramps_to_new_positions() {
        let mut panner = Panner::new(PanRule::Linear, 1_000.0); // 50-sample ramp
        let mut left = [1.0_f32; 60];
        let mut right = [1.0_f32; 60];
        panner.process_stereo(&mut left, &mut right);
        assert!(
            left.iter().chain(&right).all(|&x| x == 1.0),
            "centred is unity"
        );
        panner.set_pan(1.0);
        let mut left = [1.0_f32; 60];
        let mut right = [1.0_f32; 60];
        panner.process_stereo(&mut left, &mut right);
        assert!((left[0] - (1.0 - 1.0 / 50.0)).abs() < 1e-6 && (right[0] - 1.02).abs() < 1e-6);
        assert!(left.windows(2).all(|w| w[1] <= w[0]));
        assert_eq!((left[49], right[49]), (0.0, 2.0));
        assert_eq!((left[59], right[59]), (0.0, 2.0));
        panner.set_rule(PanRule::Balanced);
        panner.reset();
        let mut out = [[0.0_f32; 2]; 2];
        let [l, r] = &mut out;
        panner.process_mono(&[0.5, 0.5], l, r);
        assert_eq!(out, [[0.0; 2], [0.5; 2]]);
        // Unusable rates fall back to a 50 ms ramp at 48 kHz.
        let mut fallback = Panner::new(PanRule::Sine, f64::NAN);
        fallback.set_sample_rate(0.0);
        assert_eq!(fallback.ramp_samples, 2_400);
        assert_eq!((fallback.pan(), fallback.rule()), (0.0, PanRule::Sine));
    }

    #[test]
    fn the_two_pan_laws_meet_their_centre_and_edge_gains() {
        let (l, r) = pan_constant_power(0.0);
        assert!((l - r).abs() < 1e-6 && (l * l + r * r - 1.0).abs() < 1e-6);
        assert_eq!(pan_linear(1.0), (0.0, 1.0));
    }
}
