//! High-order IIR filters as cascaded biquads: Butterworth (maximally flat), Chebyshev
//! type I (steeper, with passband ripple), Chebyshev type II (flat passband, equiripple
//! stopband), elliptic (steepest: ripple in both) and Linkwitz–Riley (crossover bands that
//! sum flat), low- or high-pass, orders 1 to 8, for when one RBJ [`Biquad`] isn't steep
//! enough.
//!
//! Designs are analog prototypes mapped with the bilinear transform, prewarped so the
//! cutoff lands exactly. [`Cascade`] holds at most [`MAX_SECTIONS`] sections inline (no
//! heap), so [`Cascade::set`] is allocation-free and can run on the audio thread (a few
//! `tan`/`sin` calls; for per-sample sweeps prefer [`crate::Svf`]). Sections use
//! [`Biquad`]'s f64 coefficients and state. [`Spec`] picks the lowest order that meets
//! band edges and levels.

use crate::filter::Biquad;
use crate::limits::{BIQUAD_CUTOFF_CEILING, clamp_cutoff, is_usable_rate, usable_rate_or_default};
use std::f64::consts::PI;

mod spec;
pub use spec::{Family, Spec};

/// Most second-order sections in a [`Cascade`] (an 8th-order design).
pub const MAX_SECTIONS: usize = 4;

/// Which side of the cutoff passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    /// Passes below the cutoff.
    LowPass,
    /// Passes above the cutoff.
    HighPass,
}

/// The filter family and its order. Orders are clamped to 1..=8.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum Design {
    /// Maximally flat passband, −3 dB at the cutoff, 6·order dB/octave.
    Butterworth {
        /// 1..=8.
        order: usize,
    },
    /// Ripple of `ripple_db` (0.01..=12) in the passband for a steeper transition; the
    /// cutoff is where the response leaves the ripple band (−`ripple_db`). The passband
    /// peaks at 0 dB.
    Chebyshev1 {
        /// 1..=8.
        order: usize,
        /// Passband ripple in dB.
        ripple_db: f32,
    },
    /// Inverse Chebyshev: a flat (monotonic) passband and a stopband that never rises
    /// above −`stopband_db` (10..=150). The frequency is the stopband edge, where the
    /// attenuation first reaches `stopband_db`.
    Chebyshev2 {
        /// 1..=8.
        order: usize,
        /// Stopband attenuation in dB (positive).
        stopband_db: f32,
    },
    /// Cauer: ripple of `ripple_db` (0.01..=12) in the passband and at least `stopband_db`
    /// (ripple_db + 1 ..= 150) of attenuation in the stopband, with the narrowest
    /// transition of any design of its order. The frequency is the passband edge (the
    /// response is −`ripple_db` there); the passband peaks at 0 dB.
    Elliptic {
        /// 1..=8.
        order: usize,
        /// Passband ripple in dB.
        ripple_db: f32,
        /// Stopband attenuation in dB (positive).
        stopband_db: f32,
    },
    /// A Butterworth of half the order applied twice: −6 dB at the cutoff, and the low-
    /// and high-pass of the same order sum to flat magnitude (an allpass). `order` is 2,
    /// 4 or 8 (others round up to the next of those). The 2nd-order high-pass is
    /// inverted so that its sum with the low-pass is flat.
    LinkwitzRiley {
        /// 2, 4 or 8.
        order: usize,
    },
}

/// An analog section, coefficients by power of s: `num[0] + num[1]·s + num[2]·s²` over
/// the same for `den`. First-order sections have `num[2] = den[2] = 0`.
#[derive(Debug, Clone, Copy)]
struct Analog {
    num: [f64; 3],
    den: [f64; 3],
    first_order: bool,
}

const NONE: Analog = Analog {
    num: [1.0, 0.0, 0.0],
    den: [1.0, 0.0, 0.0],
    first_order: true,
};

/// Low-pass prototype sections (cutoff 1 rad/s) for poles at
/// `-a·sin θ ± j·b·cos θ`: a = b = 1 is Butterworth, a = sinh μ, b = cosh μ Chebyshev I.
fn pole_sections(order: usize, a: f64, b: f64, out: &mut [Analog]) -> usize {
    let mut count = 0;
    for k in 0..order / 2 {
        let theta = PI * (2 * k + 1) as f64 / (2 * order) as f64;
        let re = a * theta.sin();
        let im = b * theta.cos();
        let w2 = re * re + im * im;
        out[count] = Analog {
            num: [w2, 0.0, 0.0],
            den: [w2, 2.0 * re, 1.0],
            first_order: false,
        };
        count += 1;
    }
    if order % 2 == 1 {
        out[count] = Analog {
            num: [a, 0.0, 0.0],
            den: [a, 1.0, 0.0],
            first_order: true,
        };
        count += 1;
    }
    count
}

/// Inverse Chebyshev prototype, stopband edge at 1 rad/s, unity gain at DC: the
/// reciprocals of Chebyshev I poles (ε from the stopband), zeros at `j / cos θ`.
fn chebyshev2_sections(order: usize, stopband_db: f64, out: &mut [Analog]) -> usize {
    let epsilon = 1.0 / (10.0_f64.powf(stopband_db / 10.0) - 1.0).sqrt();
    let mu = (1.0 / epsilon).asinh() / order as f64;
    let mut count = 0;
    for k in 0..order / 2 {
        let theta = PI * (2 * k + 1) as f64 / (2 * order) as f64;
        // Chebyshev I pole p = -sinh μ sin θ + j cosh μ cos θ; this pole is 1/p.
        let (re, im) = (-mu.sinh() * theta.sin(), mu.cosh() * theta.cos());
        let norm = re * re + im * im;
        let (pr, pi) = (re / norm, -im / norm);
        let w2 = pr * pr + pi * pi;
        let zero = 1.0 / theta.cos();
        let z2 = zero * zero;
        // (s² + z²)/(s² − 2·Re(p)·s + |p|²), scaled to 1 at DC.
        out[count] = Analog {
            num: [w2, 0.0, w2 / z2],
            den: [w2, -2.0 * pr, 1.0],
            first_order: false,
        };
        count += 1;
    }
    if order % 2 == 1 {
        let a = 1.0 / mu.sinh();
        out[count] = Analog {
            num: [a, 0.0, 0.0],
            den: [a, 1.0, 0.0],
            first_order: true,
        };
        count += 1;
    }
    count
}

/// Elliptic (Cauer) prototypes after S. J. Orfanidis, "Lecture Notes on Elliptic Filter
/// Design" (2006): Jacobi elliptic functions through Landen transformations, in complex
/// arithmetic.
mod elliptic {
    use super::Analog;
    use std::f64::consts::FRAC_PI_2;

    /// Landen iterations: ample for f64 (the moduli fall doubly exponentially).
    const LANDEN: usize = 8;

    type C = crate::Complex64;

    const ONE: C = C::new(1.0, 0.0);
    const J: C = C::new(0.0, 1.0);

    /// The principal square root, from the half-angle formulas on the components.
    fn sqrt(z: C) -> C {
        let r = z.re.hypot(z.im);
        let re = ((r + z.re) / 2.0).max(0.0).sqrt();
        let im = ((r - z.re) / 2.0).max(0.0).sqrt();
        C::new(re, if z.im < 0.0 { -im } else { im })
    }

    /// acos z = −j·ln(z + j·√(1 − z²)).
    fn acos(z: C) -> C {
        let root = sqrt(ONE - z * z);
        let l = (z + C::new(-root.im, root.re)).ln();
        C::new(l.im, -l.re)
    }

    /// The descending Landen moduli of `k`.
    fn landen(k: f64) -> [f64; LANDEN] {
        let mut v = [0.0; LANDEN];
        let mut k = k;
        for slot in &mut v {
            k = (k / (1.0 + (1.0 - k * k).max(0.0).sqrt())).powi(2);
            *slot = k;
        }
        v
    }

    /// cd(u·K, k) or sn(u·K, k) (with `sine`), u in quarter periods.
    fn jacobi(u: C, k: f64, sine: bool) -> C {
        let v = landen(k);
        let angle = u * FRAC_PI_2;
        let mut w = if sine { angle.sin() } else { angle.cos() };
        for &vn in v.iter().rev() {
            w = w * (1.0 + vn) / (ONE + w * w * vn);
        }
        w
    }

    /// The u (in quarter periods) with sn(u·K, k) = w.
    fn asn(w: C, k: f64) -> C {
        let v = landen(k);
        let mut w = w;
        let mut previous = k;
        for &vn in &v {
            let root = sqrt(ONE - w * w * (previous * previous));
            w = w / (ONE + root) * (2.0 / (1.0 + vn));
            previous = vn;
        }
        // acd, then asn = 1 − acd.
        ONE - acos(w) * (1.0 / FRAC_PI_2)
    }

    /// The modulus k that the degree equation gives for order `n` and k1 = ε_p/ε_s.
    fn degree(n: usize, k1: f64) -> f64 {
        let k1p = (1.0 - k1 * k1).sqrt();
        let mut product = 1.0;
        for i in 1..=n / 2 {
            let u = (2 * i - 1) as f64 / n as f64;
            product *= jacobi(C::new(u, 0.0), k1p, true).re;
        }
        let kp = k1p.powi(n as i32) * product.powi(4);
        (1.0 - kp * kp).max(0.0).sqrt()
    }

    /// Low-pass prototype sections, passband edge 1 rad/s, peak gain 1.
    pub(super) fn sections(
        order: usize,
        ripple_db: f64,
        stopband_db: f64,
        out: &mut [Analog],
    ) -> usize {
        let ep = (10.0_f64.powf(ripple_db / 10.0) - 1.0).sqrt();
        let es = (10.0_f64.powf(stopband_db / 10.0) - 1.0).sqrt();
        let k1 = ep / es;
        let k = degree(order, k1);
        // v0 = −j·asn(j/ε_p, k1)/N: real.
        let v0 = asn(C::new(0.0, 1.0 / ep), k1) * C::new(0.0, -1.0) * (1.0 / order as f64);
        let mut count = 0;
        for i in 1..=order / 2 {
            let u = (2 * i - 1) as f64 / order as f64;
            let zeta = jacobi(C::new(u, 0.0), k, false).re;
            // Zero at j/(k·ζ): (1 + s²·(kζ)²).
            let zero = k * zeta;
            // Pole p = j·cd((u − j·v0)·K, k); section (1 − 2·Re(1/p)·s + |1/p|²·s²).
            let pole = J * jacobi(C::new(u, 0.0) - J * v0, k, false);
            let inverse = ONE / pole;
            out[count] = Analog {
                num: [1.0, 0.0, zero * zero],
                den: [
                    1.0,
                    -2.0 * inverse.re,
                    inverse.re * inverse.re + inverse.im * inverse.im,
                ],
                first_order: false,
            };
            count += 1;
        }
        if order % 2 == 1 {
            let pole = J * jacobi(J * v0, k, true);
            // (1 − s/p) with p real and negative.
            out[count] = Analog {
                num: [1.0, 0.0, 0.0],
                den: [1.0, -1.0 / pole.re, 0.0],
                first_order: true,
            };
            count += 1;
        } else {
            // Even orders start at the bottom of the ripple: the peak is 0 dB.
            let gain = 10.0_f64.powf(-ripple_db / 20.0);
            out[0].num[0] *= gain;
            out[0].num[2] *= gain;
        }
        count
    }

    /// The stopband edge for a passband edge of 1 rad/s (1/k).
    #[cfg(test)]
    pub(super) fn stopband_edge(order: usize, ripple_db: f64, stopband_db: f64) -> f64 {
        let ep = (10.0_f64.powf(ripple_db / 10.0) - 1.0).sqrt();
        let es = (10.0_f64.powf(stopband_db / 10.0) - 1.0).sqrt();
        1.0 / degree(order, ep / es)
    }
}

/// A cascade of up to [`MAX_SECTIONS`] biquads designed by [`Design`]. Mono; keep one
/// per channel.
#[derive(Debug, Clone, Copy)]
pub struct Cascade {
    sections: [Biquad; MAX_SECTIONS],
    len: usize,
}

impl Default for Cascade {
    /// Passes the signal unchanged.
    fn default() -> Self {
        Self {
            sections: [Biquad::IDENTITY; MAX_SECTIONS],
            len: 0,
        }
    }
}

impl Cascade {
    /// An unusable sample rate (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(design: Design, pass: Pass, frequency: f32, sample_rate: f64) -> Self {
        let mut cascade = Self::default();
        cascade.set(design, pass, frequency, usable_rate_or_default(sample_rate));
        cascade
    }

    /// Redesigns in place (allocation-free). The state is kept when the number of
    /// sections stays the same (a cutoff change doesn't click), and cleared otherwise.
    /// An unusable sample rate leaves the filter as it was.
    pub fn set(&mut self, design: Design, pass: Pass, frequency: f32, sample_rate: f64) {
        if !is_usable_rate(sample_rate) {
            return;
        }
        let frequency = clamp_cutoff(frequency, sample_rate, BIQUAD_CUTOFF_CEILING);
        let k = (PI * frequency / sample_rate).tan();

        let mut analog = [NONE; MAX_SECTIONS];
        let count = match design {
            Design::Butterworth { order } => {
                pole_sections(order.clamp(1, 8), 1.0, 1.0, &mut analog)
            }
            Design::Chebyshev1 { order, ripple_db } => {
                let order = order.clamp(1, 8);
                let ripple = crate::limits::clamp(ripple_db, 0.01, 12.0) as f64;
                let epsilon = (10.0_f64.powf(ripple / 10.0) - 1.0).sqrt();
                let mu = (1.0 / epsilon).asinh() / order as f64;
                let count = pole_sections(order, mu.sinh(), mu.cosh(), &mut analog);
                if order % 2 == 0 {
                    // Even orders start at the bottom of the ripple: lift so the peak is 0 dB.
                    let gain = 10.0_f64.powf(-ripple / 20.0);
                    analog[0].num[0] *= gain;
                }
                count
            }
            Design::Chebyshev2 { order, stopband_db } => {
                let stopband = crate::limits::clamp(stopband_db, 10.0, 150.0) as f64;
                chebyshev2_sections(order.clamp(1, 8), stopband, &mut analog)
            }
            Design::Elliptic {
                order,
                ripple_db,
                stopband_db,
            } => {
                let ripple = crate::limits::clamp(ripple_db, 0.01, 12.0) as f64;
                let stopband =
                    (crate::limits::clamp(stopband_db, 1.0, 150.0) as f64).max(ripple + 1.0);
                elliptic::sections(order.clamp(1, 8), ripple, stopband, &mut analog)
            }
            Design::LinkwitzRiley { order } => {
                let half = match order {
                    0..=2 => 1,
                    3..=4 => 2,
                    _ => 4,
                };
                let count = pole_sections(half, 1.0, 1.0, &mut analog);
                let (first, second) = analog.split_at_mut(count);
                second[..count].copy_from_slice(first);
                count * 2
            }
        };
        if pass == Pass::HighPass {
            // s → 1/s: reverse each polynomial.
            for section in &mut analog[..count] {
                if section.first_order {
                    section.num.swap(0, 1);
                    section.den.swap(0, 1);
                } else {
                    section.num.reverse();
                    section.den.reverse();
                }
            }
            if matches!(design, Design::LinkwitzRiley { order: 0..=2 }) {
                for value in &mut analog[0].num {
                    *value = -*value;
                }
            }
        }

        if count != self.len {
            self.reset();
        }
        for (target, section) in self.sections.iter_mut().zip(&analog[..count]) {
            let (b0, b1, b2, a0, a1, a2) = bilinear(section, k);
            target.set_coefficients(b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0);
        }
        self.len = count;
    }

    /// One sample through every section.
    #[inline]
    pub fn process_sample(&mut self, x: f32) -> f32 {
        self.sections[..self.len]
            .iter_mut()
            .fold(x, |x, section| section.process_sample(x))
    }

    /// Sets tiny (or NaN) state to zero in every section; call once per block when
    /// running [`process_sample`](Self::process_sample) yourself.
    pub fn snap_to_zero(&mut self) {
        for section in &mut self.sections[..self.len] {
            section.snap_to_zero();
        }
    }

    /// In place, section by section; snaps tiny state to zero at the end.
    pub fn process_block(&mut self, samples: &mut [f32]) {
        for section in &mut self.sections[..self.len] {
            section.process_block(samples);
        }
    }

    /// Magnitude response at `frequency`, linear.
    pub fn magnitude(&self, frequency: f32, sample_rate: f64) -> f32 {
        self.sections[..self.len]
            .iter()
            .map(|section| section.magnitude(frequency, sample_rate))
            .product()
    }

    /// Phase response at `frequency`, in radians (-π..π).
    pub fn phase(&self, frequency: f32, sample_rate: f64) -> f32 {
        let total: f64 = self.sections[..self.len]
            .iter()
            .map(|section| section.phase(frequency, sample_rate) as f64)
            .sum();
        crate::filter::wrap_phase(total) as f32
    }

    /// The complex response at `frequency`: the product of the sections'.
    pub fn response(&self, frequency: f32, sample_rate: f64) -> crate::Complex64 {
        self.sections[..self.len]
            .iter()
            .map(|section| section.response(frequency, sample_rate))
            .product()
    }

    /// The biquad sections in processing order.
    pub fn sections(&self) -> &[Biquad] {
        &self.sections[..self.len]
    }

    /// Clears every section's memory; the design stays.
    pub fn reset(&mut self) {
        for section in &mut self.sections {
            section.reset();
        }
    }
}

/// Bilinear transform with `s = (1/k)·(1 − z⁻¹)/(1 + z⁻¹)`, `k = tan(π f / fs)`:
/// `(b0, b1, b2, a0, a1, a2)`.
fn bilinear(section: &Analog, k: f64) -> (f64, f64, f64, f64, f64, f64) {
    if section.first_order {
        // Multiply through by k(1 + z⁻¹) only, so no pole lands on z = −1.
        let map = |p: &[f64; 3]| (p[1] + p[0] * k, p[0] * k - p[1]);
        let (b0, b1) = map(&section.num);
        let (a0, a1) = map(&section.den);
        (b0, b1, 0.0, a0, a1, 0.0)
    } else {
        let k2 = k * k;
        let map = |p: &[f64; 3]| {
            (
                p[2] + p[1] * k + p[0] * k2,
                2.0 * (p[0] * k2 - p[2]),
                p[2] - p[1] * k + p[0] * k2,
            )
        };
        let (b0, b1, b2) = map(&section.num);
        let (a0, a1, a2) = map(&section.den);
        (b0, b1, b2, a0, a1, a2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;

    fn db(gain: f32) -> f32 {
        20.0 * gain.log10()
    }

    /// (lowest, highest) level in dB over `from..=to` Hz.
    fn range_db(filter: &Cascade, from: f32, to: f32) -> (f32, f32) {
        let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
        for step in 0..=4_000 {
            let f = from + (to - from) * step as f32 / 4_000.0;
            let level = db(filter.magnitude(f, SR));
            low = low.min(level);
            high = high.max(level);
        }
        (low, high)
    }

    /// The digital frequency an analog prototype frequency `ratio` × the cutoff maps to.
    fn warped(cutoff: f32, ratio: f64) -> f32 {
        let k = (std::f64::consts::PI * cutoff as f64 / SR).tan();
        ((ratio * k).atan() * SR / std::f64::consts::PI) as f32
    }

    #[test]
    fn chebyshev2_has_a_flat_passband_and_holds_its_stopband() {
        for order in 1..=8 {
            for stopband_db in [30.0, 60.0, 90.0] {
                let design = Design::Chebyshev2 { order, stopband_db };
                let low = Cascade::new(design, Pass::LowPass, 4_000.0, SR);
                assert!(db(low.magnitude(0.0, SR)).abs() < 1e-3, "unity at DC");
                // Monotonic up to the stopband.
                let mut previous = f32::INFINITY;
                // The whole passband, up to the stopband edge.
                for step in 0..=1_000 {
                    let level = low.magnitude(1.0 + step as f32 * 3.999, SR);
                    assert!(level <= previous + 1e-6, "order {order} step {step}");
                    previous = level;
                }
                let at = db(low.magnitude(4_000.0, SR));
                assert!(
                    (at + stopband_db).abs() < 0.05,
                    "order {order}: {at} at the edge"
                );
                let (_, high) = range_db(&low, 4_000.0, 23_990.0);
                assert!(
                    high < -stopband_db + 0.05,
                    "order {order} {stopband_db}: {high}"
                );
                let high_pass = Cascade::new(design, Pass::HighPass, 4_000.0, SR);
                let (_, leak) = range_db(&high_pass, 1.0, 4_000.0);
                assert!(
                    leak < -stopband_db + 0.05,
                    "high-pass order {order}: {leak}"
                );
                assert!(
                    db(high_pass.magnitude((SR / 2.0) as f32, SR)).abs() < 0.01,
                    "unity at Nyquist"
                );
            }
        }
    }

    #[test]
    fn elliptic_meets_its_ripple_and_stopband() {
        for order in 2..=8 {
            for (ripple_db, stopband_db) in [(0.1, 40.0), (0.5, 60.0), (1.0, 80.0)] {
                let design = Design::Elliptic {
                    order,
                    ripple_db,
                    stopband_db,
                };
                let low = Cascade::new(design, Pass::LowPass, 2_000.0, SR);
                let (lowest, highest) = range_db(&low, 1.0, 2_000.0);
                assert!(
                    highest < 0.01 && highest > -0.02,
                    "order {order}: peak {highest}"
                );
                assert!(lowest > -ripple_db - 0.02, "order {order}: trough {lowest}");
                let at = db(low.magnitude(2_000.0, SR));
                assert!(
                    (at + ripple_db).abs() < 0.02,
                    "order {order}: {at} at the edge"
                );
                let edge = warped(
                    2_000.0,
                    elliptic::stopband_edge(order, ripple_db as f64, stopband_db as f64),
                );
                if edge < 23_000.0 {
                    let (_, leak) = range_db(&low, edge, 23_990.0);
                    assert!(
                        leak < -stopband_db + 0.1,
                        "order {order} {ripple_db}/{stopband_db}: {leak} above {edge}"
                    );
                }
                // Steeper than Chebyshev I of the same order and ripple.
                let chebyshev = Cascade::new(
                    Design::Chebyshev1 { order, ripple_db },
                    Pass::LowPass,
                    2_000.0,
                    SR,
                );
                assert!(low.magnitude(3_000.0, SR) <= chebyshev.magnitude(3_000.0, SR) * 1.001);
            }
        }
        // Odd orders too, and high-pass.
        let design = Design::Elliptic {
            order: 5,
            ripple_db: 0.5,
            stopband_db: 60.0,
        };
        let low = Cascade::new(design, Pass::LowPass, 1_000.0, SR);
        assert!(
            db(low.magnitude(1.0, SR)).abs() < 1e-3,
            "odd orders peak at DC"
        );
        let (lowest, _) = range_db(&low, 1.0, 1_000.0);
        assert!(lowest > -0.52);
        let high = Cascade::new(design, Pass::HighPass, 1_000.0, SR);
        assert!((db(high.magnitude(1_000.0, SR)) + 0.5).abs() < 0.02);
        assert!(db(high.magnitude(23_999.0, SR)).abs() < 0.01);
    }

    #[test]
    fn butterworth_is_minus_3_db_at_the_cutoff() {
        for order in 1..=8 {
            for pass in [Pass::LowPass, Pass::HighPass] {
                for cutoff in [50.0, 1_000.0, 12_000.0] {
                    let filter = Cascade::new(Design::Butterworth { order }, pass, cutoff, SR);
                    assert_eq!(filter.sections().len(), order.div_ceil(2));
                    let at = db(filter.magnitude(cutoff, SR));
                    assert!(
                        (at + 3.0103).abs() < 0.01,
                        "order {order} {pass:?} {cutoff}: {at}"
                    );
                }
            }
        }
    }

    #[test]
    fn butterworth_passband_is_monotonic_and_flat_at_dc() {
        for order in 1..=8 {
            let low = Cascade::new(Design::Butterworth { order }, Pass::LowPass, 2_000.0, SR);
            assert!(db(low.magnitude(1.0, SR)).abs() < 1e-4);
            let mut previous = f32::INFINITY;
            for step in 0..=400 {
                let magnitude = low.magnitude(5.0 + step as f32 * 5.0, SR);
                assert!(magnitude <= previous + 1e-6, "order {order} step {step}");
                previous = magnitude;
            }
            let high = Cascade::new(Design::Butterworth { order }, Pass::HighPass, 2_000.0, SR);
            assert!(db(high.magnitude(23_999.0, SR)).abs() < 1e-3);
            let mut previous = f32::NEG_INFINITY;
            for step in 0..=400 {
                let magnitude = high.magnitude(2_000.0 + step as f32 * 50.0, SR);
                assert!(magnitude >= previous - 1e-6, "order {order} step {step}");
                previous = magnitude;
            }
        }
    }

    #[test]
    fn butterworth_stopband_falls_6_db_per_octave_per_order() {
        let sr = 96_000.0;
        for order in 1..=8 {
            let low = Cascade::new(Design::Butterworth { order }, Pass::LowPass, 100.0, sr);
            let slope = db(low.magnitude(1_600.0, sr)) - db(low.magnitude(3_200.0, sr));
            let expected = 6.02 * order as f32;
            assert!((slope - expected).abs() < 0.3, "low order {order}: {slope}");
            let high = Cascade::new(Design::Butterworth { order }, Pass::HighPass, 4_000.0, sr);
            let slope = db(high.magnitude(250.0, sr)) - db(high.magnitude(125.0, sr));
            assert!(
                (slope - expected).abs() < 0.3,
                "high order {order}: {slope}"
            );
        }
    }

    #[test]
    fn chebyshev_ripple_stays_within_spec() {
        for order in 2..=8 {
            for ripple_db in [0.1, 0.5, 1.0, 3.0] {
                let design = Design::Chebyshev1 { order, ripple_db };
                let low = Cascade::new(design, Pass::LowPass, 4_000.0, SR);
                let (mut lowest, mut highest) = (f32::INFINITY, f32::NEG_INFINITY);
                for step in 0..=2_000 {
                    let level = db(low.magnitude(1.0 + step as f32 * 1.9995, SR));
                    lowest = lowest.min(level);
                    highest = highest.max(level);
                }
                assert!(
                    highest < 0.001,
                    "order {order} ripple {ripple_db}: peak {highest}"
                );
                assert!(
                    highest > -0.01,
                    "order {order} ripple {ripple_db}: peak {highest}"
                );
                assert!(lowest > -ripple_db - 0.01, "order {order}: trough {lowest}");
                assert!(lowest < -ripple_db + 0.01, "order {order}: trough {lowest}");
                let at = db(low.magnitude(4_000.0, SR));
                assert!(
                    (at + ripple_db).abs() < 0.01,
                    "order {order}: {at} at cutoff"
                );
                // Steeper than a Butterworth of the same order an octave up.
                if order >= 3 && ripple_db >= 1.0 {
                    let butterworth =
                        Cascade::new(Design::Butterworth { order }, Pass::LowPass, 4_000.0, SR);
                    assert!(low.magnitude(8_000.0, SR) < butterworth.magnitude(8_000.0, SR));
                }

                let high = Cascade::new(design, Pass::HighPass, 4_000.0, SR);
                let at = db(high.magnitude(4_000.0, SR));
                assert!((at + ripple_db).abs() < 0.01, "high order {order}: {at}");
                let peak = (0..=200)
                    .map(|step| db(high.magnitude(4_000.0 + step as f32 * 100.0, SR)))
                    .fold(f32::NEG_INFINITY, f32::max);
                assert!(peak.abs() < 0.01, "high order {order}: peak {peak}");
            }
        }
        // Odd orders have 0 dB at DC.
        let odd = Cascade::new(
            Design::Chebyshev1 {
                order: 5,
                ripple_db: 1.0,
            },
            Pass::LowPass,
            1_000.0,
            SR,
        );
        assert!(db(odd.magnitude(1.0, SR)).abs() < 1e-3);
    }

    fn rms_after(filter: &mut impl FnMut(f32) -> f32, hz: f32) -> f32 {
        let mut sum = 0.0;
        for n in 0..48_000 {
            let y = filter((std::f32::consts::TAU * hz * n as f32 / SR as f32).sin());
            if n >= 24_000 {
                sum += y * y;
            }
        }
        (sum / 24_000.0).sqrt() * std::f32::consts::SQRT_2
    }

    #[test]
    fn linkwitz_riley_bands_sum_flat() {
        for order in [2, 4, 8] {
            let design = Design::LinkwitzRiley { order };
            let low = Cascade::new(design, Pass::LowPass, 1_000.0, SR);
            let high = Cascade::new(design, Pass::HighPass, 1_000.0, SR);
            assert!((db(low.magnitude(1_000.0, SR)) + 6.0206).abs() < 0.01);
            assert!((db(high.magnitude(1_000.0, SR)) + 6.0206).abs() < 0.01);
            for hz in [100.0, 700.0, 1_000.0, 1_400.0, 5_000.0] {
                let (mut l, mut h) = (low, high);
                let level = rms_after(&mut |x| l.process_sample(x) + h.process_sample(x), hz);
                assert!(
                    (db(level)).abs() < 0.05,
                    "LR{order} at {hz}: {} dB",
                    db(level)
                );
            }
        }
    }

    #[test]
    fn processing_matches_the_magnitude_and_set_is_safe() {
        let mut filter = Cascade::new(Design::Butterworth { order: 6 }, Pass::LowPass, 2_000.0, SR);
        let measured = rms_after(&mut |x| filter.process_sample(x), 3_000.0);
        let expected = filter.magnitude(3_000.0, SR);
        assert!((db(measured) - db(expected)).abs() < 0.05);
        let mut block = vec![1.0; 64];
        filter.process_block(&mut block);
        // Degenerate rates leave the filter as it was; NaN cutoffs don't produce NaN.
        let before = filter.sections()[0].coefficients();
        filter.set(
            Design::Butterworth { order: 2 },
            Pass::LowPass,
            1_000.0,
            f64::NAN,
        );
        assert_eq!(filter.sections()[0].coefficients(), before);
        filter.set(
            Design::Butterworth { order: 2 },
            Pass::HighPass,
            f32::NAN,
            SR,
        );
        assert!(filter.process_sample(1.0).is_finite());
        let order_zero = Cascade::new(Design::Butterworth { order: 0 }, Pass::LowPass, 1_000.0, SR);
        assert_eq!(order_zero.sections().len(), 1);
    }
}
