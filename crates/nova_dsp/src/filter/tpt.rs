//! First-order topology-preserving-transform filter.

use super::{FirstOrder, bilinear_s};
use crate::fft::Complex64;
use crate::limits::{TPT_CUTOFF_CEILING, clamp_cutoff, snap};
use std::f64::consts::PI;

/// A one-pole TPT (zero-delay feedback) filter with low-, high- and all-pass outputs. Like
/// [`Svf`](super::Svf) it is safe to modulate every sample; unlike
/// [`OnePole`](super::OnePole) its cutoff is exact (bilinear with prewarping: -3 dB at the
/// cutoff for low- and high-pass, -90° for the all-pass).
#[derive(Debug, Clone, Copy)]
pub struct FirstOrderTpt {
    /// `g / (1 + g)`, `g = tan(π fc / fs)`.
    big_g: f32,
    state: f32,
    mode: FirstOrder,
}

impl FirstOrderTpt {
    /// An unusable sample rate (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(mode: FirstOrder, cutoff: f32, sample_rate: f64) -> Self {
        let mut filter = Self {
            big_g: 0.0,
            state: 0.0,
            mode,
        };
        filter.set(cutoff, crate::limits::usable_rate_or_default(sample_rate));
        filter
    }

    /// Which output [`process_sample`](Self::process_sample) gives; the state carries
    /// over.
    pub fn set_mode(&mut self, mode: FirstOrder) {
        self.mode = mode;
    }

    /// The output in use.
    pub fn mode(&self) -> FirstOrder {
        self.mode
    }

    /// The cutoff, clamped to 1 Hz ..= 0.49 × the rate. An unusable sample rate leaves
    /// the filter as it was.
    #[inline]
    pub fn set(&mut self, cutoff: f32, sample_rate: f64) {
        if !crate::limits::is_usable_rate(sample_rate) {
            return;
        }
        let cutoff = clamp_cutoff(cutoff, sample_rate, TPT_CUTOFF_CEILING);
        let g = (PI * cutoff / sample_rate).tan() as f32;
        self.big_g = g / (1.0 + g);
    }

    /// Every output at once: (low, high, all).
    #[inline]
    pub fn tick(&mut self, x: f32) -> (f32, f32, f32) {
        let v = self.big_g * (x - self.state);
        let low = v + self.state;
        self.state = low + v;
        (low, x - low, 2.0 * low - x)
    }

    /// One sample through the filter, taking the output the mode names.
    #[inline]
    pub fn process_sample(&mut self, x: f32) -> f32 {
        let (low, high, all) = self.tick(x);
        match self.mode {
            FirstOrder::LowPass => low,
            FirstOrder::HighPass => high,
            FirstOrder::AllPass => all,
        }
    }

    /// In place; snaps a tiny state to zero at the end.
    pub fn process_block(&mut self, samples: &mut [f32]) {
        for sample in samples.iter_mut() {
            *sample = self.process_sample(*sample);
        }
        self.snap_to_zero();
    }

    /// Sets a tiny (or NaN) state to zero; call once per block when running
    /// [`process_sample`](Self::process_sample) or [`tick`](Self::tick) yourself.
    pub fn snap_to_zero(&mut self) {
        self.state = snap(self.state);
    }

    /// The complex response of the current mode at `frequency`: the analog one-pole at
    /// the prewarped frequency (low-pass `1 / (1 + s)`, high-pass `s / (1 + s)`,
    /// all-pass `(1 - s) / (1 + s)`), which the TPT structure matches exactly.
    pub fn response(&self, frequency: f32, sample_rate: f64) -> Complex64 {
        let big_g = f64::from(self.big_g);
        let s = bilinear_s(frequency, sample_rate) * ((1.0 - big_g) / big_g);
        let numerator = match self.mode {
            FirstOrder::LowPass => Complex64::new(1.0, 0.0),
            FirstOrder::HighPass => s,
            FirstOrder::AllPass => 1.0 - s,
        };
        numerator / (1.0 + s)
    }

    /// Clears the filter memory; the cutoff and mode stay.
    pub fn reset(&mut self) {
        self.state = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Steady-state gain and phase (radians, output relative to input) at `hz`, by
    /// correlating with a sine and a cosine after the transient.
    fn response(filter: &mut FirstOrderTpt, hz: f32, rate: f64) -> (f32, f32) {
        filter.reset();
        let w = std::f64::consts::TAU * hz as f64 / rate;
        let (mut re, mut im) = (0.0_f64, 0.0_f64);
        let settle = 20_000;
        let count = 48_000;
        for n in 0..settle + count {
            let y = filter.process_sample((w * n as f64).sin() as f32) as f64;
            if n >= settle {
                re += y * (w * n as f64).sin();
                im += y * (w * n as f64).cos();
            }
        }
        let scale = 2.0 / count as f64;
        (
            ((re * re + im * im).sqrt() * scale) as f32,
            im.atan2(re) as f32,
        )
    }

    #[test]
    fn tpt_first_order_cutoffs_are_exact_and_modulation_is_stable() {
        let rate = 48_000.0;
        let db = |gain: f32| 20.0 * gain.log10();
        let mut low = FirstOrderTpt::new(FirstOrder::LowPass, 1_000.0, rate);
        let (gain, phase) = response(&mut low, 1_000.0, rate);
        assert!((db(gain) + 3.01).abs() < 0.02, "{}", db(gain));
        assert!((phase + std::f32::consts::PI / 4.0).abs() < 0.01);
        assert!(db(response(&mut low, 10_000.0, rate).0) < -18.0);
        let mut high = FirstOrderTpt::new(FirstOrder::HighPass, 1_000.0, rate);
        assert!((db(response(&mut high, 1_000.0, rate).0) + 3.01).abs() < 0.02);
        assert!(db(response(&mut high, 100.0, rate).0) < -19.0);
        assert!(db(response(&mut high, 15_000.0, rate).0).abs() < 0.1);
        let mut all = FirstOrderTpt::new(FirstOrder::AllPass, 1_000.0, rate);
        for hz in [50.0, 1_000.0, 12_000.0] {
            assert!(
                db(response(&mut all, hz, rate).0).abs() < 0.02,
                "flat at {hz}"
            );
        }
        let (_, phase) = response(&mut all, 1_000.0, rate);
        assert!((phase + std::f32::consts::PI / 2.0).abs() < 0.01, "{phase}");
        // Sweeping the cutoff every sample stays bounded; NaN state recovers per block.
        let mut swept = FirstOrderTpt::new(FirstOrder::LowPass, 100.0, rate);
        let mut block = [0.0_f32; 4_800];
        for (n, sample) in block.iter_mut().enumerate() {
            swept.set(20.0 + (n % 480) as f32 * 40.0, rate);
            *sample = swept.process_sample(if n % 7 < 3 { 1.0 } else { -1.0 });
        }
        let worst = block.iter().fold(0.0_f32, |m, y| m.max(y.abs()));
        // (Near Nyquist the bilinear pole is negative, so steps overshoot a little.)
        assert!(worst.is_finite() && worst < 4.0, "{worst}");
        swept.set(1_000.0, 0.0);
        swept.set(1_000.0, f64::NAN);
        swept.state = f32::NAN;
        let mut block = [0.5_f32; 8];
        swept.process_block(&mut block);
        block = [0.5; 8];
        swept.process_block(&mut block);
        assert!(block.iter().all(|y| y.is_finite()));
        let fallback = FirstOrderTpt::new(FirstOrder::HighPass, 1_000.0, 0.0);
        assert!(fallback.big_g > 0.0 && fallback.big_g.is_finite());
    }
}
