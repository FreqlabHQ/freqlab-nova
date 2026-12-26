//! The IIR halfbands: polyphase allpass designs (Valenzuela–Constantinides, coefficients
//! as in HIIR) and the up- and downsampling stages built from them.

use crate::limits::snap;

/// Stopband of the IIR halfbands, dB.
pub(super) const IIR_ATTENUATION_DB: f64 = 90.0;
/// Transition band of the IIR halfbands, as a fraction of the higher rate, below a
/// quarter of it. The passband is flat to 0.2 × the higher rate: 0.4 × the host rate at
/// the first stage, about 19 kHz at 48 kHz.
pub(super) const IIR_TRANSITION: f64 = 0.05;

/// First-order allpass at the lower rate, `(a + z⁻¹)/(1 + a·z⁻¹)`: one branch section of a
/// polyphase halfband (where it acts on z²).
#[derive(Debug, Clone, Copy)]
pub(super) struct Allpass {
    pub(super) a: f32,
    x1: f32,
    y1: f32,
}

impl Allpass {
    #[inline(always)]
    fn tick(&mut self, x: f32) -> f32 {
        let y = self.a * (x - self.y1) + self.x1;
        self.x1 = x;
        self.y1 = y;
        y
    }
}

#[inline(always)]
fn chain(sections: &mut [Allpass], x: f32) -> f32 {
    sections.iter_mut().fold(x, |x, section| section.tick(x))
}

/// Most coefficients [`iir_coefficients`] returns (an order-255 halfband).
pub(super) const MAX_IIR_COEFFICIENTS: usize = 127;

/// Coefficients of a polyphase IIR half-band, designed as in Laurent de Soras' HIIR.
///
/// Returns first-order allpass coefficients in z⁻², alternating between the two
/// branches, for `attenuation_db` of stopband and a transition band `transition` wide (a
/// fraction of the rate, centred on a quarter of it). The low-pass is the average of the
/// two branches, the second delayed by a sample. Allocates; the order grows with the
/// spec, capped at 127 coefficients (more than any audio use needs).
pub fn iir_coefficients(attenuation_db: f64, transition: f64) -> Vec<f64> {
    use std::f64::consts::PI as PI64;
    let mut k = ((1.0 - transition * 2.0) * PI64 / 4.0).tan();
    k *= k;
    let root = (1.0 - k * k).powf(0.25);
    let e = 0.5 * (1.0 - root) / (1.0 + root);
    let e4 = e.powi(4);
    let q = e * (1.0 + e4 * (2.0 + e4 * (15.0 + 150.0 * e4)));
    let attenuation = 10.0_f64.powf(-attenuation_db / 10.0);
    let a = attenuation / (1.0 - attenuation);
    let order = ((a * a / 16.0).ln() / q.ln()).ceil();
    let mut order = if order.is_finite() {
        order.clamp(3.0, (2 * MAX_IIR_COEFFICIENTS + 1) as f64) as usize
    } else {
        3
    };
    if order % 2 == 0 {
        order += 1;
    }
    (1..=(order - 1) / 2)
        .map(|c| {
            let c = c as f64;
            let mut numerator = 0.0;
            let mut sign = 1.0;
            for i in 0.. {
                let term = q.powi(i * (i + 1))
                    * ((2 * i + 1) as f64 * c * PI64 / order as f64).sin()
                    * sign;
                numerator += term;
                sign = -sign;
                if term.abs() < 1e-100 || i > 64 {
                    break;
                }
            }
            let mut denominator = 0.0;
            let mut sign = -1.0;
            for i in 1.. {
                let term = q.powi(i * i) * ((2 * i) as f64 * c * PI64 / order as f64).cos() * sign;
                denominator += term;
                sign = -sign;
                if term.abs() < 1e-100 || i > 64 {
                    break;
                }
            }
            let ww = numerator * q.powf(0.25) / (denominator + 0.5);
            let ww2 = ww * ww;
            let x = ((1.0 - ww2 * k) * (1.0 - ww2 / k)).sqrt() / (1.0 + ww2);
            (1.0 - x) / (1.0 + x)
        })
        .collect()
}

/// The two allpass branches of a polyphase halfband, `H(z) = ½·(A0(z²) + z⁻¹·A1(z²))`.
pub(super) fn branches(coefficients: &[f64]) -> [Vec<Allpass>; 2] {
    let branch = |phase: usize| -> Vec<Allpass> {
        coefficients
            .iter()
            .skip(phase)
            .step_by(2)
            .map(|&a| Allpass {
                a: a as f32,
                x1: 0.0,
                y1: 0.0,
            })
            .collect()
    };
    [branch(0), branch(1)]
}

/// Delay of a polyphase halfband at low frequencies, in samples of the higher rate.
pub(super) fn iir_delay(coefficients: &[f64]) -> f64 {
    let branch = |phase: usize| -> f64 {
        coefficients
            .iter()
            .skip(phase)
            .step_by(2)
            .map(|&a| 2.0 * (1.0 - a) / (1.0 + a))
            .sum()
    };
    (branch(0) + branch(1) + 1.0) / 2.0
}

/// Polyphase IIR upsampler.
#[derive(Debug, Clone)]
pub(super) struct IirUp {
    pub(super) branches: [Vec<Allpass>; 2],
    pub(super) delay: f64,
}

impl IirUp {
    pub(super) fn process(&mut self, source: &[f32], target: &mut [f32]) {
        let [first, second] = &mut self.branches;
        for (&x, [even, odd]) in source.iter().zip(target.as_chunks_mut::<2>().0) {
            *even = chain(first, x);
            *odd = chain(second, x);
        }
        snap_branches(&mut self.branches);
    }
}

/// Polyphase IIR downsampler.
#[derive(Debug, Clone)]
pub(super) struct IirDown {
    pub(super) branches: [Vec<Allpass>; 2],
    /// The previous odd sample (the z⁻¹ on the second branch).
    pub(super) previous_odd: f32,
    pub(super) delay: f64,
}

impl IirDown {
    pub(super) fn process(&mut self, source: &[f32], target: &mut [f32]) {
        let [first, second] = &mut self.branches;
        for (&[even, odd], out) in source.as_chunks::<2>().0.iter().zip(target.iter_mut()) {
            *out = 0.5 * (chain(first, even) + chain(second, self.previous_odd));
            self.previous_odd = odd;
        }
        snap_branches(&mut self.branches);
        self.previous_odd = snap(self.previous_odd);
    }
}

/// Zeroes tiny or NaN state in every section, once per chunk: an allpass keeps a NaN in
/// its feedback for good otherwise, and a tail decaying through it ends on subnormals.
fn snap_branches(branches: &mut [Vec<Allpass>; 2]) {
    for section in branches.iter_mut().flatten() {
        section.x1 = snap(section.x1);
        section.y1 = snap(section.y1);
    }
}

/// Puts every section in its steady state for a constant input `value`: a first-order
/// allpass passes DC at unity gain, so each section's last input and output both hold
/// `value`. 0 is a plain reset.
pub(super) fn reset_branches(branches: &mut [Vec<Allpass>; 2], value: f32) {
    for section in branches.iter_mut().flatten() {
        section.x1 = value;
        section.y1 = value;
    }
}
