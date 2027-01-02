//! Algorithmic reverb as a primitive: Jezar's Freeverb, eight damped feedback combs in
//! parallel into four series allpasses per channel, the right channel's delays slightly
//! longer for stereo width. Cheap and smooth; for a specific room, convolve with its IR
//! instead ([`crate::Convolver`]).
//!
//! [`FdnReverb`] is a denser feedback delay network, set by decay time, for halls, plates and
//! long tails.

mod fdn;

pub use fdn::FdnReverb;

use crate::limits::snap;
use crate::smooth::LinearRamp;

/// What goes into the tanks: a NaN or infinity would recirculate through the combs until
/// the next reset (the loop gain is just under 1, and exactly 1 when frozen), so it goes
/// in as silence.
#[inline]
fn finite_or_silence(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

/// The slot after `index` in a ring of `len` (a compare instead of a division: the tanks
/// step twelve delays per channel per sample).
#[inline]
fn next_index(index: usize, len: usize) -> usize {
    if index + 1 == len { 0 } else { index + 1 }
}

/// Comb delays in samples at 44.1 kHz (scaled to the sample rate).
const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASSES: [usize; 4] = [556, 441, 341, 225];
/// Extra samples on the right channel's delays.
const STEREO_SPREAD: usize = 23;
const INPUT_GAIN: f32 = 0.015;
/// Freeverb's wet scaling: the combs' output is quiet.
const WET_SCALE: f32 = 3.0;

/// A feedback comb with a one-pole low-pass in the loop (high frequencies die first).
#[derive(Debug, Clone)]
struct Comb {
    buffer: Vec<f32>,
    index: usize,
    filtered: f32,
}

impl Comb {
    #[inline]
    fn process(&mut self, x: f32, feedback: f32, damping: f32) -> f32 {
        let out = self.buffer[self.index];
        // Snapped per sample: the loop decays for seconds, far longer than a block.
        self.filtered = snap(out * (1.0 - damping) + self.filtered * damping);
        self.buffer[self.index] = x + self.filtered * feedback;
        self.index = next_index(self.index, self.buffer.len());
        out
    }
}

/// Schroeder allpass (feedback 0.5): diffuses without colouring.
#[derive(Debug, Clone)]
struct Allpass {
    buffer: Vec<f32>,
    index: usize,
}

impl Allpass {
    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let delayed = self.buffer[self.index];
        self.buffer[self.index] = snap(x + delayed * 0.5);
        self.index = next_index(self.index, self.buffer.len());
        delayed - x
    }
}

#[derive(Debug, Clone)]
struct Tank {
    combs: Vec<Comb>,
    allpasses: Vec<Allpass>,
}

impl Tank {
    fn new(scale: f32, spread: usize) -> Self {
        let length = |samples: usize| (((samples + spread) as f32 * scale) as usize).max(1);
        Self {
            combs: COMBS
                .iter()
                .map(|&n| Comb {
                    buffer: vec![0.0; length(n)],
                    index: 0,
                    filtered: 0.0,
                })
                .collect(),
            allpasses: ALLPASSES
                .iter()
                .map(|&n| Allpass {
                    buffer: vec![0.0; length(n)],
                    index: 0,
                })
                .collect(),
        }
    }

    #[inline]
    fn process(&mut self, x: f32, feedback: f32, damping: f32) -> f32 {
        let mut out = 0.0;
        for comb in &mut self.combs {
            out += comb.process(x, feedback, damping);
        }
        for allpass in &mut self.allpasses {
            out = allpass.process(out);
        }
        out
    }

    fn reset(&mut self) {
        for comb in &mut self.combs {
            comb.buffer.fill(0.0);
            comb.filtered = 0.0;
        }
        for allpass in &mut self.allpasses {
            allpass.buffer.fill(0.0);
        }
    }
}

/// Freeverb. Levels are linear gains: `dry` 1 is the input unchanged, `wet` 1 the full
/// reverb. All setters are smoothed over about 10 ms. Allocates in `new` only.
#[derive(Debug, Clone)]
pub struct Reverb {
    tanks: [Tank; 2],
    room_size: f32,
    damping_amount: f32,
    wet_level: f32,
    width: f32,
    frozen: bool,
    /// How long a setting takes to arrive (10 ms).
    ramp_samples: usize,
    feedback: LinearRamp,
    damping: LinearRamp,
    input_gain: LinearRamp,
    wet_same: LinearRamp,
    wet_cross: LinearRamp,
    dry: LinearRamp,
}

impl Reverb {
    /// Defaults: room 0.5, damping 0.5, wet 0.33, dry 0.4, width 1, not frozen. An
    /// unusable sample rate (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(sample_rate: f64) -> Self {
        let sample_rate = crate::limits::usable_rate_or_default(sample_rate);
        let scale = (sample_rate / 44_100.0) as f32;
        let ramp_samples = ((0.01 * sample_rate) as usize).max(1);
        let mut reverb = Self {
            tanks: [Tank::new(scale, 0), Tank::new(scale, STEREO_SPREAD)],
            room_size: 0.5,
            damping_amount: 0.5,
            wet_level: 0.33,
            width: 1.0,
            frozen: false,
            ramp_samples,
            feedback: LinearRamp::new(0.0),
            damping: LinearRamp::new(0.0),
            input_gain: LinearRamp::new(0.0),
            wet_same: LinearRamp::new(0.0),
            wet_cross: LinearRamp::new(0.0),
            dry: LinearRamp::new(0.4),
        };
        reverb.update();
        reverb.snap();
        reverb
    }

    /// 0..=1: decay time (comb feedback 0.7..0.98).
    pub fn set_room_size(&mut self, size: f32) {
        self.room_size = crate::limits::clamp(size, 0.0, 1.0);
        self.update();
    }

    /// 0..=1: how fast high frequencies decay.
    pub fn set_damping(&mut self, damping: f32) {
        self.damping_amount = crate::limits::clamp(damping, 0.0, 1.0);
        self.update();
    }

    /// Reverb level, linear.
    pub fn set_wet(&mut self, wet: f32) {
        self.wet_level = wet.max(0.0);
        self.update();
    }

    /// Unprocessed input level, linear.
    pub fn set_dry(&mut self, dry: f32) {
        self.dry.set(dry.max(0.0), self.ramp_samples);
    }

    /// 0 (mono reverb) ..= 1 (full stereo).
    pub fn set_width(&mut self, width: f32) {
        self.width = crate::limits::clamp(width, 0.0, 1.0);
        self.update();
    }

    /// Freeze: the tail sustains forever and new input is ignored.
    pub fn set_freeze(&mut self, frozen: bool) {
        self.frozen = frozen;
        self.update();
    }

    fn update(&mut self) {
        let wet = self.wet_level * WET_SCALE;
        let (feedback, damping, input_gain) = if self.frozen {
            (1.0, 0.0, 0.0)
        } else {
            (
                0.7 + 0.28 * self.room_size,
                0.4 * self.damping_amount,
                INPUT_GAIN,
            )
        };
        for (ramp, target) in [
            (&mut self.wet_same, wet * (0.5 + self.width / 2.0)),
            (&mut self.wet_cross, wet * (1.0 - self.width) / 2.0),
            (&mut self.feedback, feedback),
            (&mut self.damping, damping),
            (&mut self.input_gain, input_gain),
        ] {
            ramp.set(target, self.ramp_samples);
        }
    }

    fn snap(&mut self) {
        for ramp in [
            &mut self.feedback,
            &mut self.damping,
            &mut self.input_gain,
            &mut self.wet_same,
            &mut self.wet_cross,
            &mut self.dry,
        ] {
            ramp.snap();
        }
    }

    /// One channel in place (the left tank only).
    pub fn process_block(&mut self, samples: &mut [f32]) {
        for sample in samples {
            let (feedback, damping) = (self.feedback.next(), self.damping.next());
            let input = finite_or_silence(*sample) * self.input_gain.next();
            let wet = self.tanks[0].process(input, feedback, damping);
            // Unused in mono, but kept in step for a later stereo call.
            self.wet_cross.next();
            *sample = wet * self.wet_same.next() + *sample * self.dry.next();
        }
    }

    /// A stereo pair in place; both channels feed both tanks.
    pub fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let (feedback, damping) = (self.feedback.next(), self.damping.next());
            let input = finite_or_silence(*l + *r) * self.input_gain.next();
            let wet_l = self.tanks[0].process(input, feedback, damping);
            let wet_r = self.tanks[1].process(input, feedback, damping);
            let (same, cross, dry) = (self.wet_same.next(), self.wet_cross.next(), self.dry.next());
            *l = wet_l * same + wet_r * cross + *l * dry;
            *r = wet_r * same + wet_l * cross + *r * dry;
        }
    }

    /// Clears the tail and jumps every smoothed setting to its target.
    pub fn reset(&mut self) {
        for tank in &mut self.tanks {
            tank.reset();
        }
        self.snap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_only_is_the_input() {
        let mut reverb = Reverb::new(48_000.0);
        reverb.set_wet(0.0);
        reverb.set_dry(1.0);
        reverb.reset();
        let input: Vec<f32> = (0..4_800).map(|n| (n as f32 * 0.01).sin()).collect();
        let (mut left, mut right) = (input.clone(), input.clone());
        reverb.process_stereo(&mut left, &mut right);
        assert_eq!(left, input);
        assert_eq!(right, input);
    }

    #[test]
    fn an_impulse_rings_then_decays_to_silence() {
        let mut reverb = Reverb::new(48_000.0);
        reverb.set_dry(0.0);
        reverb.set_wet(1.0);
        reverb.set_room_size(0.8);
        reverb.reset();
        let mut left = vec![0.0_f32; 48_000 * 8];
        let mut right = left.clone();
        left[0] = 1.0;
        right[0] = 1.0;
        reverb.process_stereo(&mut left, &mut right);
        assert!(left.iter().chain(&right).all(|x| x.is_finite()));
        let energy = |s: &[f32]| s.iter().map(|x| x * x).sum::<f32>();
        assert!(energy(&left[..48_000]) > 1e-3, "it rings");
        assert!(left[..4_800] != right[..4_800], "stereo");
        let tail = left[left.len() - 4_800..]
            .iter()
            .chain(&right[right.len() - 4_800..])
            .fold(0.0, |m: f32, x| m.max(x.abs()));
        assert!(tail < 1e-5, "{tail}");
        let mut mono = vec![0.0_f32; 48_000];
        mono[0] = 1.0;
        reverb.reset();
        reverb.process_block(&mut mono);
        assert!(mono.iter().all(|x| x.is_finite()) && energy(&mono) > 1e-4);
    }

    #[test]
    fn a_non_finite_input_doesnt_recirculate() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut reverb = Reverb::new(48_000.0);
            reverb.set_room_size(1.0);
            let mut left: Vec<f32> = (0..4_800).map(|n| (n as f32 * 0.05).sin()).collect();
            let mut right = left.clone();
            left[100] = bad;
            right[200] = bad;
            reverb.process_stereo(&mut left, &mut right);
            let mut mono = left.clone();
            mono[..300].fill(0.0);
            mono[300] = bad;
            reverb.process_block(&mut mono);
            // The bad samples themselves pass through the dry path; nothing after them
            // (the longest comb is 0.04 s) is touched.
            let (mut left, mut right) = (vec![0.25_f32; 9_600], vec![0.25_f32; 9_600]);
            reverb.process_stereo(&mut left, &mut right);
            assert!(left.iter().chain(&right).all(|x| x.is_finite()), "{bad}");
        }
    }

    #[test]
    fn freeze_sustains_the_tail() {
        let mut reverb = Reverb::new(48_000.0);
        reverb.set_dry(0.0);
        let mut block: Vec<f32> = (0..9_600).map(|n| (n as f32 * 0.05).sin()).collect();
        reverb.process_block(&mut block);
        reverb.set_freeze(true);
        let mut later = vec![0.0; 48_000 * 3];
        reverb.process_block(&mut later);
        let energy: f32 = later[later.len() - 4_800..].iter().map(|x| x * x).sum();
        assert!(energy > 1e-3, "{energy}");
    }

    #[test]
    fn width_zero_is_mono_and_full_width_decorrelates() {
        let run = |width: f32| {
            let mut reverb = Reverb::new(48_000.0);
            reverb.set_dry(0.0);
            reverb.set_width(width);
            reverb.reset();
            let mut left: Vec<f32> = (0..9_600).map(|n| (n as f32 * 0.05).sin()).collect();
            let mut right = vec![0.0; left.len()];
            reverb.process_stereo(&mut left, &mut right);
            (left, right)
        };
        // Freeverb's width: same = (1 + w) / 2, cross = (1 − w) / 2; at 0 both sides get
        // the same mix of the two tanks.
        let (left, right) = run(0.0);
        assert!(left.iter().zip(&right).all(|(l, r)| (l - r).abs() < 1e-6));
        assert!(left.iter().any(|x| x.abs() > 1e-3), "there is a tail");
        let (left, right) = run(1.0);
        let dot: f32 = left.iter().zip(&right).map(|(l, r)| l * r).sum();
        let energy = |x: &[f32]| x.iter().map(|v| v * v).sum::<f32>().sqrt();
        let correlation = dot / (energy(&left) * energy(&right));
        assert!(
            correlation.abs() < 0.5,
            "full width decorrelates: {correlation}"
        );
    }
}
