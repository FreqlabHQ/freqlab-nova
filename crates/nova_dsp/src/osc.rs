//! Oscillators. [`Oscillator`] is band-limited (polyBLEP for the saw and square,
//! polyBLAMP for the triangle), so it doesn't alias the way a naive saw does. [`Lfo`] is
//! for modulation (no band-limiting needed). [`Noise`] is a fast white-noise source.
//! [`FnOscillator`] runs any function of phase, over a [`Phase`] accumulator.

use std::f32::consts::TAU;

use crate::smooth::LinearRamp;

/// The shape an [`Oscillator`] plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Waveform {
    /// A pure tone.
    Sine,
    /// A rising ramp: every harmonic, falling 6 dB per octave.
    Saw,
    /// A 50% pulse: odd harmonics, falling 6 dB per octave.
    Square,
    /// Odd harmonics, falling 12 dB per octave.
    Triangle,
}

/// PolyBLAMP residual for a corner (a step in slope) at phase 0: `(1 - |x|)³ / 3`, where
/// `x` is the distance to the corner in samples (Esqueda, Välimäki and Bilbao 2016). Scaled
/// by the slope change and `dt` at the call site.
#[inline]
fn poly_blamp(t: f32, dt: f32) -> f32 {
    let x = if t < dt {
        t / dt
    } else if t > 1.0 - dt {
        (1.0 - t) / dt
    } else {
        return 0.0;
    };
    let y = 1.0 - x;
    y * y * y / 3.0
}

/// The polyBLEP residual around a discontinuity at phase 0 (phase in 0..1, step `dt`).
#[inline]
fn poly_blep(t: f32, dt: f32) -> f32 {
    if t < dt {
        let t = t / dt;
        t + t - t * t - 1.0
    } else if t > 1.0 - dt {
        let t = (t - 1.0) / dt;
        t * t + t + t + 1.0
    } else {
        0.0
    }
}

/// The phase step per sample for `hz` at `sample_rate`, in cycles: 0 ..= 0.5 (Nyquist),
/// and 0 for a NaN frequency or an unusable sample rate.
#[inline]
pub(crate) fn phase_step(hz: f32, sample_rate: f64) -> f64 {
    if crate::limits::is_usable_rate(sample_rate) {
        crate::limits::clamp64(f64::from(hz) / sample_rate, 0.0, 0.5)
    } else {
        0.0
    }
}

/// A band-limited oscillator, output in -1..=1.
#[derive(Debug, Clone, Copy)]
pub struct Oscillator {
    phase: f32,
    dt: f32,
    waveform: Waveform,
}

impl Oscillator {
    /// Silent (0 Hz) until [`set_frequency`](Self::set_frequency).
    pub fn new(waveform: Waveform) -> Self {
        Self {
            phase: 0.0,
            dt: 0.0,
            waveform,
        }
    }

    /// Changes the shape; the phase carries on.
    pub fn set_waveform(&mut self, waveform: Waveform) {
        self.waveform = waveform;
    }

    /// The shape in use.
    pub fn waveform(&self) -> Waveform {
        self.waveform
    }

    /// 0 Hz ..= Nyquist. A NaN frequency or an unusable sample rate (0, NaN, before
    /// activation) stops the oscillator rather than poisoning it.
    #[inline]
    pub fn set_frequency(&mut self, hz: f32, sample_rate: f64) {
        self.dt = phase_step(hz, sample_rate) as f32;
    }

    /// Phase in 0..1 (hard sync: `set_phase(0.0)` on the master's wrap).
    pub fn set_phase(&mut self, phase: f32) {
        // NaN or infinity (a hard sync dividing by a zero step) would stick: start over.
        self.phase = if phase.is_finite() {
            phase.rem_euclid(1.0)
        } else {
            0.0
        };
    }

    /// The phase in 0..1.
    pub fn phase(&self) -> f32 {
        self.phase
    }

    /// The next sample.
    #[inline]
    pub fn next_sample(&mut self) -> f32 {
        let (t, dt) = (self.phase, self.dt);
        let out = match self.waveform {
            Waveform::Sine => (TAU * t).sin(),
            Waveform::Saw => 2.0 * t - 1.0 - poly_blep(t, dt),
            Waveform::Square => {
                let mut square = if t < 0.5 { 1.0 } else { -1.0 };
                square += poly_blep(t, dt);
                square -= poly_blep((t + 0.5).fract(), dt);
                square
            }
            Waveform::Triangle => {
                // From the phase, with polyBLAMP at the two corners: -1 at 0 (slope -4 to
                // +4) and +1 at 0.5 (+4 to -4). No state, so no DC can build up (an
                // integrated square drifts to +36 dBFS at some exact frequencies).
                let naive = 1.0 - 4.0 * (t - 0.5).abs();
                naive + 4.0 * dt * (poly_blamp(t, dt) - poly_blamp((t + 0.5).fract(), dt))
            }
        };
        self.phase += dt;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        out
    }

    /// Fills `out` with the next samples.
    pub fn fill(&mut self, out: &mut [f32]) {
        for sample in out {
            *sample = self.next_sample();
        }
    }
}

/// The shape an [`Lfo`] makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LfoShape {
    /// Starts at 0, rising.
    Sine,
    /// Starts at -1, rising to 1 at half the cycle.
    Triangle,
    /// Rises from -1 to 1 over the cycle, then jumps back.
    Saw,
    /// 1 for the first half of the cycle, -1 for the second.
    Square,
    /// A new random value each cycle.
    SampleAndHold,
}

/// A low-frequency oscillator, output in -1..=1. Tempo sync: set the rate from
/// `Transport::samples_per_beat`.
#[derive(Debug, Clone, Copy)]
pub struct Lfo {
    // f64: at LFO rates the per-sample step is tiny, and an f32 phase drifts (0.01 Hz runs
    // 7.5% slow).
    phase: f64,
    dt: f64,
    held: f32,
    noise: Noise,
    shape: LfoShape,
}

impl Lfo {
    /// At rest (0 Hz) until [`set_rate`](Self::set_rate).
    pub fn new(shape: LfoShape) -> Self {
        Self {
            phase: 0.0,
            dt: 0.0,
            held: 0.0,
            noise: Noise::new(0x1234_5678),
            shape,
        }
    }

    /// Changes the shape; the phase carries on.
    pub fn set_shape(&mut self, shape: LfoShape) {
        self.shape = shape;
    }

    /// The shape in use.
    pub fn shape(&self) -> LfoShape {
        self.shape
    }

    /// 0 Hz ..= Nyquist. A NaN rate or an unusable sample rate stops the LFO.
    pub fn set_rate(&mut self, hz: f32, sample_rate: f64) {
        self.dt = phase_step(hz, sample_rate);
    }

    /// Phase in 0..1, e.g. from the host's song position for tempo-locked LFOs.
    pub fn set_phase(&mut self, phase: f32) {
        self.phase = if phase.is_finite() {
            (phase as f64).rem_euclid(1.0)
        } else {
            0.0
        };
    }

    /// The phase in 0..1.
    pub fn phase(&self) -> f32 {
        self.phase as f32
    }

    /// The next value.
    #[inline]
    pub fn next_sample(&mut self) -> f32 {
        let t = self.phase as f32;
        let out = match self.shape {
            LfoShape::Sine => (TAU * t).sin(),
            LfoShape::Triangle => 1.0 - 4.0 * (t - 0.5).abs(),
            LfoShape::Saw => 2.0 * t - 1.0,
            LfoShape::Square => {
                if t < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
            LfoShape::SampleAndHold => self.held,
        };
        self.phase += self.dt;
        if self.phase >= 1.0 {
            self.phase -= self.phase.floor();
            self.held = self.noise.next_sample();
        }
        out
    }

    /// Fills `out` with the next samples.
    pub fn fill(&mut self, out: &mut [f32]) {
        for sample in out {
            *sample = self.next_sample();
        }
    }
}

/// White noise in -1..=1 (xorshift32): no allocation, deterministic for a seed.
#[derive(Debug, Clone, Copy)]
pub struct Noise {
    state: u32,
}

impl Noise {
    /// The same `seed` gives the same sequence (0 is taken as 1).
    pub fn new(seed: u32) -> Self {
        Self { state: seed.max(1) }
    }

    /// The next sample.
    #[inline]
    pub fn next_sample(&mut self) -> f32 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.state = x;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }

    /// Fills `out` with the next samples.
    pub fn fill(&mut self, out: &mut [f32]) {
        for sample in out {
            *sample = self.next_sample();
        }
    }
}

/// A phase accumulator in radians, wrapping at 2π.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Phase {
    phase: f32,
}

impl Phase {
    /// The current phase (0..2π), then advances by `increment` radians (NaN or infinite
    /// increments don't move it; negative ones run backwards).
    #[inline]
    pub fn advance(&mut self, increment: f32) -> f32 {
        let current = self.phase;
        if increment.is_finite() {
            let next = self.phase + increment;
            self.phase = if (0.0..TAU).contains(&next) {
                next
            } else {
                next.rem_euclid(TAU)
            };
        }
        current
    }

    /// The current phase, 0..2π.
    pub fn get(&self) -> f32 {
        self.phase
    }

    /// Back to phase 0.
    pub fn reset(&mut self) {
        self.phase = 0.0;
    }
}

/// An oscillator running any function of phase: the function gets -π..π, so
/// `FnOscillator::new(f32::sin)` is a sine. With [`with_table`](Self::with_table) it
/// reads a lookup table of the function instead. Frequency changes glide linearly over a
/// ramp (50 ms by default). Not band-limited: use [`Oscillator`] or a wavetable for bright
/// waveforms.
#[derive(Debug, Clone)]
pub struct FnOscillator<F> {
    function: F,
    table: Option<crate::LookupTable>,
    phase: Phase,
    /// The last usable rate passed in (f32: only per-sample math uses it).
    sample_rate: f32,
    /// The frequency in Hz, gliding to the last one set.
    frequency: LinearRamp,
    ramp_seconds: f32,
}

impl<F: Fn(f32) -> f32> FnOscillator<F> {
    /// Silent (0 Hz) until [`set_frequency`](Self::set_frequency) or
    /// [`jump_to_frequency`](Self::jump_to_frequency).
    pub fn new(function: F) -> Self {
        Self {
            function,
            table: None,
            phase: Phase::default(),
            sample_rate: 48_000.0,
            frequency: LinearRamp::new(0.0),
            ramp_seconds: 0.05,
        }
    }

    /// Reads `points` samples of the function over -π..π, linearly interpolated, instead
    /// of calling it (for costly functions). Allocates the table.
    pub fn with_table(function: F, points: usize) -> Self {
        let mut oscillator = Self::new(function);
        let f = &oscillator.function;
        oscillator.table = Some(crate::LookupTable::new(
            f,
            -std::f32::consts::PI,
            std::f32::consts::PI,
            points,
        ));
        oscillator
    }

    /// The glide length for frequency changes (0 jumps).
    pub fn set_ramp(&mut self, seconds: f32) {
        self.ramp_seconds = if seconds.is_finite() {
            seconds.max(0.0)
        } else {
            0.0
        };
    }

    /// Glides to `hz` over the ramp. A NaN or infinite `hz` is ignored, an unusable
    /// `sample_rate` (0, NaN, before activation) keeps the last one; the frequency is
    /// limited to ±Nyquist.
    pub fn set_frequency(&mut self, hz: f32, sample_rate: f64) {
        self.retune(hz, sample_rate, false);
    }

    /// As [`set_frequency`](Self::set_frequency), without the glide.
    pub fn jump_to_frequency(&mut self, hz: f32, sample_rate: f64) {
        self.retune(hz, sample_rate, true);
    }

    fn retune(&mut self, hz: f32, sample_rate: f64, jump: bool) {
        if crate::limits::is_usable_rate(sample_rate) {
            self.sample_rate = sample_rate as f32;
        }
        if !hz.is_finite() {
            return;
        }
        let nyquist = self.sample_rate * 0.5;
        let hz = hz.clamp(-nyquist, nyquist);
        let samples = if jump {
            0
        } else {
            (self.ramp_seconds * self.sample_rate) as usize
        };
        self.frequency.retarget(hz, samples);
    }

    /// The frequency now (mid-glide, the current value).
    pub fn frequency(&self) -> f32 {
        self.frequency.value()
    }

    /// Restarts the phase and ends a glide at its target.
    pub fn reset(&mut self) {
        self.phase.reset();
        self.frequency.snap();
    }

    /// The next sample.
    #[inline]
    pub fn next_sample(&mut self) -> f32 {
        let increment = TAU * self.frequency.next() / self.sample_rate;
        let x = self.phase.advance(increment) - std::f32::consts::PI;
        match &self.table {
            Some(table) => table.get(x),
            None => (self.function)(x),
        }
    }

    /// Fills `out` with the next samples.
    pub fn fill(&mut self, out: &mut [f32]) {
        for sample in out {
            *sample = self.next_sample();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_wraps_and_function_oscillators_glide() {
        let mut phase = Phase::default();
        assert_eq!(phase.advance(4.0), 0.0);
        assert_eq!(phase.advance(4.0), 4.0);
        assert!((phase.get() - (8.0 - TAU)).abs() < 1e-6);
        phase.advance(f32::NAN);
        phase.advance(-10.0);
        assert!((0.0..TAU).contains(&phase.get()));
        // 1 kHz at 8 kHz: sin(-π + 2πn/8) = -sin(2πn/8).
        let mut sine = FnOscillator::new(f32::sin);
        sine.jump_to_frequency(1_000.0, 8_000.0);
        for n in 0..16 {
            let expected = -(TAU * n as f32 / 8.0).sin();
            assert!((sine.next_sample() - expected).abs() < 1e-5, "{n}");
        }
        let mut table = FnOscillator::with_table(f32::sin, 4_096);
        table.jump_to_frequency(1_000.0, 8_000.0);
        sine.reset();
        for _ in 0..64 {
            assert!((table.next_sample() - sine.next_sample()).abs() < 1e-5);
        }
        // A 0.01 s glide at 8 kHz takes 80 samples, linearly.
        sine.set_ramp(0.01);
        sine.set_frequency(2_000.0, 8_000.0);
        let mut out = [0.0; 40];
        sine.fill(&mut out);
        assert!((sine.frequency() - 1_500.0).abs() < 1e-2);
        sine.fill(&mut out);
        sine.fill(&mut out);
        assert_eq!(sine.frequency(), 2_000.0);
        sine.set_frequency(f32::NAN, 8_000.0);
        sine.jump_to_frequency(1e9, 8_000.0);
        assert_eq!(sine.frequency(), 4_000.0);
        sine.jump_to_frequency(1_000.0, 0.0);
        assert!(sine.next_sample().is_finite());
        assert_eq!(
            sine.frequency(),
            1_000.0,
            "an unusable rate keeps the last one"
        );
    }

    #[test]
    fn a_non_finite_phase_restarts_instead_of_poisoning() {
        let mut osc = Oscillator::new(Waveform::Saw);
        osc.set_frequency(440.0, 48_000.0);
        osc.set_phase(f32::INFINITY);
        assert!((0..64).all(|_| osc.next_sample().is_finite()));
        let mut lfo = Lfo::new(LfoShape::Square);
        lfo.set_rate(5.0, 48_000.0);
        lfo.set_phase(f32::NAN);
        let values: Vec<f32> = (0..48_000).map(|_| lfo.next_sample()).collect();
        assert!(
            values.iter().any(|&v| v > 0.0) && values.iter().any(|&v| v < 0.0),
            "it moves"
        );
    }

    #[test]
    fn nan_frequency_or_no_sample_rate_stops_rather_than_poisons() {
        let mut osc = Oscillator::new(Waveform::Saw);
        osc.set_frequency(f32::NAN, 48_000.0);
        assert!((0..64).all(|_| osc.next_sample().is_finite()));
        osc.set_frequency(440.0, 0.0);
        assert!((0..64).all(|_| osc.next_sample().is_finite()));
        let mut lfo = Lfo::new(LfoShape::Sine);
        lfo.set_rate(f32::NAN, 48_000.0);
        assert!((0..64).all(|_| lfo.next_sample().is_finite()));
    }

    #[test]
    fn the_triangle_has_no_dc_at_any_frequency() {
        // Frequencies whose period is a whole number of samples, where an integrated-square
        // triangle goes to +36 dBFS (4000 Hz at 48 kHz).
        for (hz, rate) in [
            (4_000.0, 48_000.0),
            (3_200.0, 48_000.0),
            (3_675.0, 44_100.0),
            (8_000.0, 96_000.0),
            (440.0, 48_000.0),
            (12_000.0, 48_000.0),
        ] {
            let mut osc = Oscillator::new(Waveform::Triangle);
            osc.set_frequency(hz, rate);
            let samples: Vec<f32> = (0..rate as usize).map(|_| osc.next_sample()).collect();
            let mean = samples.iter().sum::<f32>() / samples.len() as f32;
            let peak = samples.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()));
            assert!(mean.abs() < 1e-3, "{hz} Hz at {rate}: DC {mean}");
            assert!(peak <= 1.01, "{hz} Hz at {rate}: peak {peak}");
        }
        // Band-limited: at a low pitch it's the naive triangle except right at the corners.
        let mut osc = Oscillator::new(Waveform::Triangle);
        osc.set_frequency(100.0, 48_000.0);
        for n in 0..480 {
            let sample = osc.next_sample();
            let t = n as f32 / 480.0;
            let naive = 1.0 - 4.0 * (t - 0.5).abs();
            assert!((sample - naive).abs() < 0.01, "{n}: {sample} vs {naive}");
        }
    }

    #[test]
    fn oscillators_stay_in_range_and_have_the_right_pitch() {
        for waveform in [
            Waveform::Sine,
            Waveform::Saw,
            Waveform::Square,
            Waveform::Triangle,
        ] {
            let mut osc = Oscillator::new(waveform);
            osc.set_frequency(440.0, 48_000.0);
            let mut crossings = 0_i32;
            let mut previous = osc.next_sample();
            for n in 0..48_000 {
                let sample = osc.next_sample();
                assert!(sample.abs() <= 1.2, "{waveform:?} at {n}: {sample}");
                if previous < 0.0 && sample >= 0.0 {
                    crossings += 1;
                }
                previous = sample;
            }
            assert!(
                (crossings - 440_i32).abs() <= 2,
                "{waveform:?}: {crossings}"
            );
        }
    }

    #[test]
    fn slow_lfos_keep_their_rate() {
        // 0.01 Hz at 48 kHz: exactly one cycle in 100 s (an f32 phase runs 7.5% slow).
        let mut lfo = Lfo::new(LfoShape::Saw);
        lfo.set_rate(0.01, 48_000.0);
        for _ in 0..(48_000 * 100 - 1) {
            lfo.next_sample();
        }
        let phase = lfo.phase();
        assert!(
            !(0.0001..=0.9999).contains(&phase),
            "phase after 100 s: {phase}"
        );
    }

    #[test]
    fn every_lfo_shape_has_its_shape() {
        // 100 samples per cycle: sample n is at phase n / 100.
        let cycle = |shape| {
            let mut lfo = Lfo::new(shape);
            lfo.set_rate(1.0, 100.0);
            (0..300).map(|_| lfo.next_sample()).collect::<Vec<f32>>()
        };
        let sine = cycle(LfoShape::Sine);
        assert!(
            sine[0].abs() < 1e-6 && (sine[25] - 1.0).abs() < 1e-5 && (sine[75] + 1.0).abs() < 1e-5
        );
        let saw = cycle(LfoShape::Saw);
        assert!((saw[0] + 1.0).abs() < 1e-6 && saw[50].abs() < 1e-5 && saw[99] > 0.97);
        assert!(
            saw.windows(2).take(99).all(|pair| pair[1] > pair[0]),
            "rises through a cycle"
        );
        let square = cycle(LfoShape::Square);
        assert!(
            square[..50].iter().all(|&x| x == 1.0) && square[50..100].iter().all(|&x| x == -1.0)
        );
        // Sample and hold: constant within a cycle, a new value at each wrap.
        let held = cycle(LfoShape::SampleAndHold);
        for range in [100..200, 200..300] {
            assert!(held[range.clone()].iter().all(|&x| x == held[range.start]));
        }
        assert_ne!(held[100], held[200]);
        assert!(held[100..].iter().all(|x| (-1.0..=1.0).contains(x)));
    }

    #[test]
    fn lfo_and_noise() {
        let mut lfo = Lfo::new(LfoShape::Triangle);
        lfo.set_rate(1.0, 100.0);
        let values: Vec<f32> = (0..100).map(|_| lfo.next_sample()).collect();
        assert!((values[0] + 1.0).abs() < 1e-5 && (values[50] - 1.0).abs() < 1e-5);
        let mut noise = Noise::new(7);
        let mean: f32 = (0..10_000).map(|_| noise.next_sample()).sum::<f32>() / 10_000.0;
        assert!(mean.abs() < 0.05);
    }
}
