//! Window functions, for FIR design ([`crate::fir`]) and spectral analysis
//! ([`crate::fft::Stft`]).
//!
//! [`Window::fill`] writes a symmetric window (both ends equal: what FIR design wants);
//! [`Window::fill_periodic`] the periodic form (one sample longer and truncated: what
//! overlap-add wants, so shifted copies sum to a constant). Neither allocates.

use std::f32::consts::TAU;

/// A window shape.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum Window {
    /// All ones (no windowing).
    Rectangular,
    /// Linear rise and fall to zero at the ends (Bartlett).
    Triangular,
    /// Raised cosine reaching zero at the ends: the usual STFT window.
    Hann,
    /// Raised cosine on a pedestal: lower first sidelobe than Hann (-43 dB).
    Hamming,
    /// Three-term cosine: -58 dB sidelobes.
    Blackman,
    /// Four-term cosine (Harris's minimum four-term form): -92 dB sidelobes.
    BlackmanHarris,
    /// Five-term flat top: the flattest main lobe, for measuring the amplitude of a sine
    /// that falls between bins. The coefficients are divided by their sum (4.636) so the
    /// peak is 1.
    FlatTop,
    /// Kaiser–Bessel with shape `beta`: trades main-lobe width for sidelobe level; see
    /// [`kaiser_beta`] to pick it from a stopband attenuation.
    Kaiser {
        /// 0 is rectangular; about 9 designs for a 90 dB stopband.
        beta: f32,
    },
}

impl Window {
    /// The window's value at `t` in 0..=1 across its length.
    #[inline]
    pub fn at(self, t: f32) -> f32 {
        let cosines = |a: &[f32]| {
            a.iter()
                .enumerate()
                .map(|(k, a)| {
                    let sign = if k % 2 == 0 { 1.0 } else { -1.0 };
                    sign * a * (TAU * k as f32 * t).cos()
                })
                .sum()
        };
        match self {
            Window::Rectangular => 1.0,
            Window::Triangular => 1.0 - (2.0 * t - 1.0).abs(),
            Window::FlatTop => cosines(&[1.0, 1.93, 1.29, 0.388, 0.028]) / 4.636,
            Window::Hann => cosines(&[0.5, 0.5]),
            Window::Hamming => cosines(&[0.54, 0.46]),
            Window::Blackman => cosines(&[0.42, 0.5, 0.08]),
            Window::BlackmanHarris => cosines(&[0.35875, 0.48829, 0.14128, 0.01168]),
            Window::Kaiser { beta } => {
                let x = 2.0 * t - 1.0;
                bessel_i0(beta * (1.0 - x * x).max(0.0).sqrt()) / bessel_i0(beta)
            }
        }
    }

    /// Symmetric window over `out` (first and last samples equal). A single sample is
    /// the window's centre, 1.
    pub fn fill(self, out: &mut [f32]) {
        let len = out.len();
        for (n, value) in out.iter_mut().enumerate() {
            *value = self.at(symmetric_position(n, len));
        }
    }

    /// Periodic window over `out` (the symmetric window of `len + 1` without its last
    /// sample); copies spaced by a hop that divides the length sum to a constant. A
    /// single sample is the window's centre, 1.
    pub fn fill_periodic(self, out: &mut [f32]) {
        if let [only] = out {
            *only = self.at(0.5);
            return;
        }
        let span = out.len() as f32;
        for (n, value) in out.iter_mut().enumerate() {
            *value = self.at(n as f32 / span);
        }
    }

    /// Multiplies `samples` by the symmetric window of their length (computes the window as
    /// it goes; for a window applied every block, [`generate`](Self::generate) it once and
    /// use [`buffer::multiply`](crate::buffer::multiply)).
    pub fn apply(self, samples: &mut [f32]) {
        let len = samples.len();
        for (n, value) in samples.iter_mut().enumerate() {
            *value *= self.at(symmetric_position(n, len));
        }
    }

    /// A new symmetric window of `len` samples (allocates).
    pub fn generate(self, len: usize) -> Vec<f32> {
        let mut out = vec![0.0; len];
        self.fill(&mut out);
        out
    }
}

/// Where sample `n` of a symmetric window of `len` samples sits, 0..=1. A window of one
/// sample is its centre: the ends of most windows are zero, which would make a one-tap
/// filter silent.
fn symmetric_position(n: usize, len: usize) -> f32 {
    if len > 1 {
        n as f32 / (len - 1) as f32
    } else {
        0.5
    }
}

/// Scales a window so its samples average 1 (unit DC gain: a windowed sine's spectrum
/// peak reads its amplitude). A window summing to 0 is left alone.
pub fn normalize(window: &mut [f32]) {
    let sum: f64 = window.iter().map(|&x| f64::from(x)).sum();
    if sum.is_finite() && sum.abs() > 1e-12 {
        let factor = (window.len() as f64 / sum) as f32;
        for value in window {
            *value *= factor;
        }
    }
}

/// Zeroth-order modified Bessel function of the first kind (series; for Kaiser windows).
pub fn bessel_i0(x: f32) -> f32 {
    let half = x as f64 / 2.0;
    let mut term = 1.0_f64;
    let mut sum = 1.0_f64;
    for k in 1..64 {
        term *= half / k as f64;
        let squared = term * term;
        sum += squared;
        if squared < sum * 1e-12 {
            break;
        }
    }
    sum as f32
}

/// Kaiser `beta` for a stopband attenuation in dB (Kaiser's empirical formula).
pub fn kaiser_beta(attenuation_db: f32) -> f32 {
    let a = attenuation_db;
    if a > 50.0 {
        0.1102 * (a - 8.7)
    } else if a >= 21.0 {
        0.5842 * (a - 21.0).powf(0.4) + 0.07886 * (a - 21.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        let hann = Window::Hann.generate(65);
        assert!(hann[0].abs() < 1e-7 && hann[64].abs() < 1e-7);
        assert!((hann[32] - 1.0).abs() < 1e-6);
        for window in [
            Window::Hamming,
            Window::Blackman,
            Window::BlackmanHarris,
            Window::Kaiser { beta: 8.0 },
        ] {
            let w = window.generate(33);
            assert!((w[16] - 1.0).abs() < 1e-5, "{window:?} peaks at 1");
            for n in 0..33 {
                assert!((w[n] - w[32 - n]).abs() < 1e-5, "{window:?} symmetric");
            }
            assert!(w[0] < 0.1, "{window:?} tapers");
        }
        assert!((Window::Hamming.at(0.0) - 0.08).abs() < 1e-6);
        assert!(
            Window::Kaiser { beta: 0.0 }
                .generate(8)
                .iter()
                .all(|&x| (x - 1.0).abs() < 1e-6)
        );
    }

    #[test]
    fn a_window_of_one_sample_is_its_centre() {
        for window in [
            Window::Rectangular,
            Window::Triangular,
            Window::Hann,
            Window::Hamming,
            Window::Blackman,
            Window::BlackmanHarris,
            Window::FlatTop,
            Window::Kaiser { beta: 8.0 },
        ] {
            let mut periodic = [0.0];
            window.fill_periodic(&mut periodic);
            let mut applied = [0.25];
            window.apply(&mut applied);
            for (value, expected) in [
                (window.generate(1)[0], 1.0),
                (periodic[0], 1.0),
                (applied[0], 0.25),
            ] {
                assert!((value - expected).abs() < 1e-6, "{window:?}: {value}");
            }
        }
    }

    #[test]
    fn triangular_flat_top_normalise_and_apply() {
        // Triangular: 1 - |(i - h) / h|, h = (N - 1) / 2.
        assert_eq!(Window::Triangular.generate(5), [0.0, 0.5, 1.0, 0.5, 0.0]);
        // The flat top's cosine sum at the ends and a quarter of the way in, over its peak.
        let flat = Window::FlatTop.generate(9);
        let end = (1.0 - 1.93 + 1.29 - 0.388 + 0.028) / 4.636;
        assert!((flat[0] - end).abs() < 1e-6 && (flat[4] - 1.0).abs() < 1e-6);
        let quarter = {
            let c = |k: f32| (std::f32::consts::TAU * k * 2.0 / 8.0).cos();
            (1.0 - 1.93 * c(1.0) + 1.29 * c(2.0) - 0.388 * c(3.0) + 0.028 * c(4.0)) / 4.636
        };
        assert!((flat[2] - quarter).abs() < 1e-6);
        let mut hann = Window::Hann.generate(64);
        normalize(&mut hann);
        assert!((hann.iter().sum::<f32>() - 64.0).abs() < 1e-3);
        let mut zero = [0.0_f32; 4];
        normalize(&mut zero);
        assert_eq!(zero, [0.0; 4]);
        let mut ones = [2.0_f32; 5];
        Window::Triangular.apply(&mut ones);
        assert_eq!(ones, [0.0, 1.0, 2.0, 1.0, 0.0]);
    }

    #[test]
    fn periodic_hann_overlap_adds_to_a_constant() {
        let mut w = [0.0; 64];
        Window::Hann.fill_periodic(&mut w);
        for n in 0..32 {
            assert!((w[n] + w[n + 32] - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn bessel_and_beta() {
        assert!((bessel_i0(0.0) - 1.0).abs() < 1e-7);
        assert!((bessel_i0(1.0) - 1.266_066).abs() < 1e-5);
        assert!((kaiser_beta(60.0) - 5.653).abs() < 1e-2);
        assert_eq!(kaiser_beta(10.0), 0.0);
    }
}
