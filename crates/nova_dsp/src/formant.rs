//! Vowel formants: a talk-box or "vowel" filter morphing between A, E, I, O and U.

use crate::filter::{Svf, SvfMode};
use crate::smooth::LinearRamp;

/// A vowel's three formants: centre frequency (Hz), bandwidth (Hz) and level (dB), for a
/// tenor voice (the classic table from Csound's formant manual).
const VOWELS: [[(f32, f32, f32); 3]; 5] = [
    [
        (650.0, 80.0, 0.0),
        (1080.0, 90.0, -6.0),
        (2650.0, 120.0, -7.0),
    ],
    [
        (400.0, 70.0, 0.0),
        (1700.0, 80.0, -14.0),
        (2600.0, 100.0, -12.0),
    ],
    [
        (290.0, 40.0, 0.0),
        (1870.0, 90.0, -15.0),
        (2800.0, 100.0, -18.0),
    ],
    [
        (400.0, 40.0, 0.0),
        (800.0, 80.0, -10.0),
        (2600.0, 100.0, -12.0),
    ],
    [
        (350.0, 40.0, 0.0),
        (600.0, 60.0, -20.0),
        (2700.0, 100.0, -17.0),
    ],
];

/// Samples between coefficient updates while the vowel moves.
const UPDATE_EVERY: usize = 16;

/// A vowel filter: three resonant band-passes at a vowel's formants, in parallel, for
/// talk-box, "vowel" and wah-like effects. [`set_vowel`](Self::set_vowel) morphs smoothly
/// between A (0), E (1), I (2), O (3) and U (4). Mono; use one per channel. Allocates
/// nothing.
#[derive(Debug, Clone)]
pub struct FormantFilter {
    sample_rate: f64,
    formants: [Svf; 3],
    /// Each formant's level, as a linear gain over its band-pass's peak.
    gains: [f32; 3],
    vowel: LinearRamp,
    sharpness: f32,
    mix: LinearRamp,
    ramp: usize,
    until_update: usize,
}

impl FormantFilter {
    /// At vowel A, sharpness 1, fully wet. An unusable sample rate (0, NaN, before
    /// activation) is taken as 48 kHz.
    pub fn new(sample_rate: f64) -> Self {
        let sample_rate = crate::limits::usable_rate_or_default(sample_rate);
        let mut filter = Self {
            sample_rate,
            formants: std::array::from_fn(|_| Svf::new(1000.0, 1.0, sample_rate)),
            gains: [1.0; 3],
            vowel: LinearRamp::new(0.0),
            sharpness: 1.0,
            mix: LinearRamp::new(1.0),
            ramp: (0.02 * sample_rate) as usize,
            until_update: 0,
        };
        filter.update(0.0);
        filter
    }

    /// The vowel, 0 (A) to 4 (U); between two vowels morphs between them. Smoothed over
    /// about 20 ms.
    pub fn set_vowel(&mut self, vowel: f32) {
        if vowel.is_finite() {
            self.vowel.retarget(vowel.clamp(0.0, 4.0), self.ramp);
        }
    }

    /// How narrow the formants are, 0.25 (broad, subtle) to 4 (narrow, ringing); 1 is the
    /// voice's own.
    pub fn set_sharpness(&mut self, sharpness: f32) {
        if sharpness.is_finite() {
            self.sharpness = sharpness.clamp(0.25, 4.0);
            self.until_update = 0;
        }
    }

    /// The filtered signal's share, 0 (dry) to 1 (wet). Smoothed.
    pub fn set_mix(&mut self, mix: f32) {
        if mix.is_finite() {
            self.mix.retarget(mix.clamp(0.0, 1.0), self.ramp);
        }
    }

    /// One sample in, one out.
    pub fn process_sample(&mut self, input: f32) -> f32 {
        let input = if input.is_finite() { input } else { 0.0 };
        let vowel = self.vowel.next();
        if self.until_update == 0 {
            self.update(vowel);
            self.until_update = UPDATE_EVERY;
        }
        self.until_update -= 1;
        let mut wet = 0.0;
        for (formant, gain) in self.formants.iter_mut().zip(self.gains) {
            wet += gain * formant.process_sample(input, SvfMode::BandPass);
        }
        let mix = self.mix.next();
        crate::limits::snap(input + (wet - input) * mix)
    }

    /// Filters `samples` in place.
    pub fn process(&mut self, samples: &mut [f32]) {
        for sample in samples {
            *sample = self.process_sample(*sample);
        }
    }

    /// Clears the filters' state.
    pub fn reset(&mut self) {
        for formant in &mut self.formants {
            formant.reset();
        }
        self.vowel.snap();
        self.mix.snap();
        self.until_update = 0;
    }

    fn update(&mut self, vowel: f32) {
        let low = (vowel.floor() as usize).min(3);
        let along = (vowel - low as f32).clamp(0.0, 1.0);
        for (index, (formant, gain)) in self.formants.iter_mut().zip(&mut self.gains).enumerate() {
            let (f0, b0, l0) = VOWELS[low][index];
            let (f1, b1, l1) = VOWELS[low + 1][index];
            let hz = f0 + (f1 - f0) * along;
            let bandwidth = (b0 + (b1 - b0) * along) / self.sharpness;
            let q = hz / bandwidth.max(1.0);
            formant.set(hz, q, self.sample_rate);
            // The band-pass peaks at `q`: scaled back to the formant's level.
            *gain = crate::level::db_to_gain(l0 + (l1 - l0) * along) / q;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(length: usize) -> Vec<f32> {
        let mut seed = 99u32;
        (0..length)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1 << 24) as f32 * 2.0 - 1.0
            })
            .collect()
    }

    fn energy_at(signal: &[f32], hz: f32) -> f32 {
        let (mut re, mut im) = (0.0f32, 0.0f32);
        for (n, x) in signal.iter().enumerate() {
            let angle = std::f32::consts::TAU * hz / 48_000.0 * n as f32;
            re += x * angle.cos();
            im -= x * angle.sin();
        }
        re * re + im * im
    }

    #[test]
    fn each_vowel_lets_its_own_first_formant_through() {
        let filtered = |vowel: f32| {
            let mut filter = FormantFilter::new(48_000.0);
            filter.set_vowel(vowel);
            filter.reset();
            let mut signal = noise(24_000);
            filter.process(&mut signal);
            signal
        };
        let a = filtered(0.0);
        let i = filtered(2.0);
        // A's first formant is at 650 Hz and I's at 290 Hz.
        assert!(energy_at(&a, 650.0) > 4.0 * energy_at(&i, 650.0));
        assert!(energy_at(&i, 290.0) > 4.0 * energy_at(&a, 290.0));
    }

    #[test]
    fn it_stays_bounded_and_dry_passes_the_input() {
        let mut filter = FormantFilter::new(48_000.0);
        filter.set_sharpness(4.0);
        filter.set_vowel(3.5);
        let mut signal = noise(48_000);
        filter.process(&mut signal);
        assert!(signal.iter().all(|x| x.is_finite() && x.abs() < 8.0));
        filter.set_mix(0.0);
        filter.reset();
        assert_eq!(filter.process_sample(0.25), 0.25);
        assert_eq!(filter.process_sample(f32::NAN), 0.0);
    }
}
