//! Envelopes: an ADSR for voices, and an envelope follower for dynamics and meters.

use crate::limits::STATE_FLOOR;

/// Attack is linear (snappy and predictable); decay and release are exponential
/// (natural), reaching their targets within the set times (to about -80 dB).
#[derive(Debug, Clone, Copy)]
pub struct Adsr {
    stage: Stage,
    level: f32,
    attack_step: f32,
    decay_coefficient: f32,
    release_coefficient: f32,
    sustain: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Idle,
    Attack,
    Decay,
    Sustain,
    Release,
}

/// How far an exponential segment gets in its time: 1 - e^-9.2 is about -80 dB of the
/// distance left.
const SEGMENT: f32 = 9.2;

fn coefficient(ms: f32, sample_rate: f64) -> f32 {
    let samples = (f64::from(ms) * 0.001 * sample_rate).max(1.0) as f32;
    1.0 - (-SEGMENT / samples).exp()
}

impl Default for Adsr {
    fn default() -> Self {
        Self {
            stage: Stage::Idle,
            level: 0.0,
            attack_step: 1.0,
            decay_coefficient: 1.0,
            release_coefficient: 1.0,
            sustain: 1.0,
        }
    }
}

impl Adsr {
    /// Times in milliseconds, sustain 0..=1.
    pub fn set(
        &mut self,
        attack_ms: f32,
        decay_ms: f32,
        sustain: f32,
        release_ms: f32,
        sample_rate: f64,
    ) {
        self.attack_step = 1.0 / (f64::from(attack_ms) * 0.001 * sample_rate).max(1.0) as f32;
        self.decay_coefficient = coefficient(decay_ms, sample_rate);
        self.release_coefficient = coefficient(release_ms, sample_rate);
        self.sustain = crate::limits::clamp(sustain, 0.0, 1.0);
    }

    /// Starts (or retriggers from the current level, without a click).
    pub fn note_on(&mut self) {
        self.stage = Stage::Attack;
    }

    /// Starts the release from the current level. Does nothing to an idle envelope.
    pub fn note_off(&mut self) {
        if self.stage != Stage::Idle {
            self.stage = Stage::Release;
        }
    }

    /// Silence now (voice stealing, choke).
    pub fn reset(&mut self) {
        self.stage = Stage::Idle;
        self.level = 0.0;
    }

    /// Still sounding (attack through release). A finished voice can be freed.
    pub fn is_active(&self) -> bool {
        self.stage != Stage::Idle
    }

    /// In the release stage: a voice that has been let go but still sounds.
    pub fn is_releasing(&self) -> bool {
        self.stage == Stage::Release
    }

    /// Advances one sample and returns the level, 0..=1.
    #[inline]
    pub fn next_sample(&mut self) -> f32 {
        match self.stage {
            Stage::Idle => {}
            Stage::Attack => {
                self.level += self.attack_step;
                if self.level >= 1.0 {
                    self.level = 1.0;
                    self.stage = Stage::Decay;
                }
            }
            Stage::Decay => {
                self.level += (self.sustain - self.level) * self.decay_coefficient;
                if (self.level - self.sustain).abs() < 1.0e-4 {
                    self.level = self.sustain;
                    self.stage = Stage::Sustain;
                }
            }
            Stage::Sustain => self.level = self.sustain,
            Stage::Release => {
                self.level -= self.level * self.release_coefficient;
                if self.level < 1.0e-4 {
                    self.reset();
                }
            }
        }
        self.level
    }

    /// Fills `out` with the next envelope values.
    pub fn fill(&mut self, out: &mut [f32]) {
        for sample in out {
            *sample = self.next_sample();
        }
    }

    /// Multiplies every channel by the envelope over the next frames (as many as the
    /// shortest channel holds). One envelope value per frame, shared by all channels.
    pub fn apply<C: AsMut<[f32]>>(&mut self, channels: &mut [C]) {
        let frames = channels
            .iter_mut()
            .map(|channel| channel.as_mut().len())
            .min()
            .unwrap_or(0);
        for frame in 0..frames {
            let gain = self.next_sample();
            for channel in channels.iter_mut() {
                channel.as_mut()[frame] *= gain;
            }
        }
    }
}

/// Follows a signal's level with separate attack and release times. Peak mode tracks
/// |x|; RMS mode tracks the mean square and returns its root. Call
/// [`snap_to_zero`](Self::snap_to_zero) once per block.
#[derive(Debug, Clone, Copy)]
pub struct EnvelopeFollower {
    attack: f32,
    release: f32,
    state: f32,
    rms: bool,
}

impl EnvelopeFollower {
    /// A follower of the peak level `|x|`.
    pub fn peak(attack_ms: f32, release_ms: f32, sample_rate: f64) -> Self {
        Self {
            attack: one_pole(attack_ms, sample_rate),
            release: one_pole(release_ms, sample_rate),
            state: 0.0,
            rms: false,
        }
    }

    /// A follower of the RMS level: it tracks the mean square and returns its root.
    pub fn rms(attack_ms: f32, release_ms: f32, sample_rate: f64) -> Self {
        Self {
            rms: true,
            ..Self::peak(attack_ms, release_ms, sample_rate)
        }
    }

    /// New attack and release times; the current level is kept.
    pub fn set(&mut self, attack_ms: f32, release_ms: f32, sample_rate: f64) {
        self.attack = one_pole(attack_ms, sample_rate);
        self.release = one_pole(release_ms, sample_rate);
    }

    /// Follows one sample and returns the level.
    #[inline]
    pub fn process_sample(&mut self, x: f32) -> f32 {
        let input = if self.rms { x * x } else { x.abs() };
        // A NaN or infinite sample (or one whose square overflows, in RMS mode) would stick
        // in the state for good: skip it.
        let input = if input.is_finite() { input } else { self.state };
        let coefficient = if input > self.state {
            self.attack
        } else {
            self.release
        };
        self.state += (input - self.state) * coefficient;
        if self.rms {
            self.state.sqrt()
        } else {
            self.state
        }
    }

    /// Sets a level below about -160 dB to zero. Call it once per block: after the
    /// input goes silent the level otherwise decays into the subnormal range and stays
    /// there.
    pub fn snap_to_zero(&mut self) {
        // The RMS state is a mean square: the same level is the floor squared.
        let floor = if self.rms {
            STATE_FLOOR * STATE_FLOOR
        } else {
            STATE_FLOOR
        };
        if self.state < floor {
            self.state = 0.0;
        }
    }

    /// Drops the level to zero; the times stay.
    pub fn reset(&mut self) {
        self.state = 0.0;
    }
}

/// One-pole coefficient with a time constant of `ms` (63 % of a step). 0 ms (or less, or
/// no sample rate) is instant: the follower jumps to its input.
pub(crate) fn one_pole(ms: f32, sample_rate: f64) -> f32 {
    let samples = (f64::from(ms) * 0.001 * sample_rate) as f32;
    if samples.is_nan() || samples <= 0.0 {
        return 1.0;
    }
    -(-1.0 / samples.max(1.0)).exp_m1()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nan_sample_doesnt_stick_in_the_follower() {
        for mut follower in [
            EnvelopeFollower::peak(1.0, 50.0, 48_000.0),
            EnvelopeFollower::rms(1.0, 50.0, 48_000.0),
        ] {
            follower.process_sample(0.5);
            follower.process_sample(f32::NAN);
            follower.process_sample(f32::INFINITY);
            // Finite, but its square overflows f32.
            follower.process_sample(1e20);
            assert!(follower.process_sample(0.5).is_finite());
        }
    }

    #[test]
    fn zero_time_is_instant() {
        assert_eq!(one_pole(0.0, 48_000.0), 1.0);
        assert_eq!(one_pole(10.0, 0.0), 1.0);
        assert!((one_pole(10.0, 48_000.0) - (1.0 - (-1.0_f32 / 480.0).exp())).abs() < 1e-6);
    }

    #[test]
    fn adsr_runs_its_stages() {
        let mut env = Adsr::default();
        env.set(1.0, 10.0, 0.5, 10.0, 48_000.0);
        env.note_on();
        let peak = (0..48).map(|_| env.next_sample()).fold(0.0, f32::max);
        assert!((peak - 1.0).abs() < 1e-5, "attack reaches 1 in 1 ms");
        for _ in 0..2_000 {
            env.next_sample();
        }
        assert!((env.next_sample() - 0.5).abs() < 1e-3, "sustain");
        env.note_off();
        for _ in 0..1_000 {
            env.next_sample();
        }
        assert!(!env.is_active(), "release finished within its time");
        // Applied to a buffer: the same values as sample by sample, on every channel.
        let mut by_sample = Adsr::default();
        by_sample.set(1.0, 10.0, 0.5, 10.0, 48_000.0);
        by_sample.note_on();
        env.note_on();
        let mut channels = vec![vec![2.0_f32; 300]; 2];
        env.apply(&mut channels);
        for (left, right) in channels[0].iter().zip(&channels[1]) {
            let expected = 2.0 * by_sample.next_sample();
            assert_eq!((*left, *right), (expected, expected));
        }
    }

    #[test]
    fn follower_tracks_level() {
        let mut follower = EnvelopeFollower::peak(1.0, 50.0, 48_000.0);
        let mut level = 0.0;
        for n in 0..4_800 {
            level = follower.process_sample(if n % 2 == 0 { 0.5 } else { -0.5 });
        }
        assert!((level - 0.5).abs() < 0.01);
        let mut rms = EnvelopeFollower::rms(10.0, 10.0, 48_000.0);
        for n in 0..48_000 {
            level = rms.process_sample((n as f32 * 0.05).sin());
        }
        assert!((level - 0.707).abs() < 0.03, "{level}");
    }
}
