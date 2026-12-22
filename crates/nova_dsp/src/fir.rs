//! FIR filters: designs (windowed sinc, the transition method, least squares,
//! equiripple, half-band) and a direct-form [`Fir`] processor. Linear phase, so the delay
//! is `(taps - 1) / 2` samples at every frequency ([`Fir::latency`]).
//!
//! Design allocates; run it in `Dsp::new` or a task. For long filters (hundreds of taps
//! and up) [`crate::Convolver`] is cheaper. Every design takes a sample rate that isn't
//! finite and positive (0 or NaN before activation) as 48 kHz; a rate of 1 makes the
//! frequencies fractions of the rate.

use std::f32::consts::PI;

mod derived;
pub use derived::{half_band_equiripple, normalize_dc_gain, spectral_inversion};

use crate::limits::clamp64;
use crate::simd::dot;
use crate::window::{Window, kaiser_beta};

/// How long a designed filter is.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum FirLength {
    /// A fixed number of taps (1..=`MAX_TAPS`) with a chosen window. Even counts round up
    /// to odd: every design here is linear phase with a centre tap.
    Taps {
        /// How many coefficients.
        taps: usize,
        /// The window the sinc is shaped with.
        window: Window,
    },
    /// The shortest Kaiser-windowed filter reaching `attenuation_db` (up to 150) of
    /// stopband rejection with a transition band `transition_hz` wide (centred on the
    /// cutoff), at most [`MAX_TAPS`] long.
    Kaiser {
        /// Width of the band between pass and stop, in Hz.
        transition_hz: f32,
        /// Stopband rejection in dB (positive).
        attenuation_db: f32,
    },
}

/// The longest filter the window designs make (a longer request is cut to this).
pub const MAX_TAPS: usize = 65_535;

/// The rate a design works at: `sample_rate`, or 48 kHz when it isn't finite and
/// positive. Lower rates than a filter could run at are let through, so that a rate of 1
/// gives a design in fractions of the rate.
fn design_rate(sample_rate: f64) -> f64 {
    if sample_rate.is_finite() && sample_rate > 0.0 {
        sample_rate
    } else {
        48_000.0
    }
}

impl FirLength {
    /// Odd tap count and window, at a [`design_rate`].
    fn resolve(self, sample_rate: f64) -> (usize, Window) {
        match self {
            FirLength::Taps { taps, window } => (taps.clamp(1, MAX_TAPS) | 1, window),
            FirLength::Kaiser {
                transition_hz,
                attenuation_db,
            } => {
                // NaN-safe: a NaN width or attenuation lands on the bounds.
                let width = crate::limits::clamp(
                    (f64::from(transition_hz) / sample_rate) as f32,
                    1e-5,
                    0.5,
                );
                let attenuation = crate::limits::clamp(attenuation_db, 8.0, 150.0);
                let order = ((attenuation - 7.95) / (14.36 * width)).ceil().max(2.0);
                (
                    ((order as usize).min(MAX_TAPS - 1) + 1) | 1,
                    Window::Kaiser {
                        beta: kaiser_beta(attenuation),
                    },
                )
            }
        }
    }
}

/// Windowed sinc with unity gain at DC, at a [`design_rate`].
fn windowed_sinc(cutoff: f32, sample_rate: f64, taps: usize, window: Window) -> Vec<f32> {
    let fc = crate::limits::clamp((f64::from(cutoff) / sample_rate) as f32, 0.0, 0.5);
    let centre = (taps - 1) as f32 / 2.0;
    let mut coefficients = window.generate(taps);
    for (n, c) in coefficients.iter_mut().enumerate() {
        let x = n as f32 - centre;
        let sinc = if x == 0.0 {
            2.0 * fc
        } else {
            (2.0 * PI * fc * x).sin() / (PI * x)
        };
        *c *= sinc;
    }
    let sum: f32 = coefficients.iter().sum();
    if sum.abs() > 1e-9 {
        for c in &mut coefficients {
            *c /= sum;
        }
    }
    coefficients
}

/// Low-pass coefficients: passes below `cutoff` Hz.
pub fn low_pass(cutoff: f32, sample_rate: f64, length: FirLength) -> Vec<f32> {
    let sample_rate = design_rate(sample_rate);
    let (taps, window) = length.resolve(sample_rate);
    windowed_sinc(cutoff, sample_rate, taps, window)
}

/// High-pass coefficients (spectral inversion of the low-pass): passes above `cutoff`.
pub fn high_pass(cutoff: f32, sample_rate: f64, length: FirLength) -> Vec<f32> {
    let sample_rate = design_rate(sample_rate);
    let (taps, window) = length.resolve(sample_rate);
    let mut coefficients = windowed_sinc(cutoff, sample_rate, taps, window);
    for c in &mut coefficients {
        *c = -*c;
    }
    coefficients[taps / 2] += 1.0;
    coefficients
}

/// Band-pass coefficients: passes `low`..`high` Hz (difference of two low-passes).
pub fn band_pass(low: f32, high: f32, sample_rate: f64, length: FirLength) -> Vec<f32> {
    let sample_rate = design_rate(sample_rate);
    let (taps, window) = length.resolve(sample_rate);
    let upper = windowed_sinc(high.max(low), sample_rate, taps, window);
    let lower = windowed_sinc(low.min(high), sample_rate, taps, window);
    upper.iter().zip(&lower).map(|(a, b)| a - b).collect()
}

/// The transition method: a sinc low-pass of `order + 1` taps whose transition band is
/// shaped by a sinc-power spline instead of a window. `transition_width` is a fraction of
/// the sample rate (0..=0.5, clamped) and `spline` (1..=4, clamped) the power: higher is a
/// smoother transition and a deeper stopband far from it.
pub fn low_pass_transition(
    cutoff: f32,
    sample_rate: f64,
    order: usize,
    transition_width: f32,
    spline: f32,
) -> Vec<f32> {
    use std::f64::consts::PI as PI64;
    let rate = design_rate(sample_rate);
    let frequency = (f64::from(cutoff) / rate).clamp(1e-6, 0.5);
    let width = f64::from(crate::limits::clamp(transition_width, 1e-4, 0.5));
    let spline = f64::from(crate::limits::clamp(spline, 1.0, 4.0));
    let order = order.clamp(1, 4096);
    (0..=order)
        .map(|i| {
            let offset = i as f64 - 0.5 * order as f64;
            if offset == 0.0 {
                return (2.0 * frequency) as f32;
            }
            let x = PI64 * offset;
            let x2 = PI64 * width * offset / spline;
            ((2.0 * x * frequency).sin() / x * (x2.sin() / x2).powf(spline)) as f32
        })
        .collect()
}

/// The complex response of `coefficients` at `frequency`: `Σ c[n]·e^(-jωn)`.
pub fn response(coefficients: &[f32], frequency: f32, sample_rate: f64) -> crate::Complex64 {
    let z1 = crate::filter::unit_delay(frequency, sample_rate);
    // Horner from the last tap: c[0] + z⁻¹(c[1] + z⁻¹(…)).
    coefficients
        .iter()
        .rev()
        .fold(crate::Complex64::new(0.0, 0.0), |acc, &c| {
            acc * z1 + f64::from(c)
        })
}

/// Magnitude response of `coefficients` at `frequency` (linear).
pub fn magnitude(coefficients: &[f32], frequency: f32, sample_rate: f64) -> f32 {
    response(coefficients, frequency, sample_rate).norm() as f32
}

/// Phase response of `coefficients` at `frequency`, in radians (-π..π). A symmetric
/// (linear-phase) filter of `n` taps is `-w (n - 1) / 2`, wrapped, where its response is
/// positive.
pub fn phase(coefficients: &[f32], frequency: f32, sample_rate: f64) -> f32 {
    response(coefficients, frequency, sample_rate).arg() as f32
}

/// Least-squares low-pass coefficients.
///
/// The linear-phase filter of `taps` taps (made odd, 3..=2047) whose response is closest,
/// in weighted squared error, to 1 below `cutoff − transition_hz/2` and 0 above
/// `cutoff + transition_hz/2`. `stopband_weight` (above 0; 1 treats both bands alike)
/// trades passband ripple for stopband attenuation. For the same length it beats a
/// windowed sinc in total error; for a guaranteed attenuation use [`FirLength::Kaiser`].
/// Very narrow transitions on long filters make the system ill-conditioned (some tenths
/// of a dB of passband ripple at 1023 taps and a 1 Hz transition).
pub fn low_pass_least_squares(
    cutoff: f32,
    transition_hz: f32,
    sample_rate: f64,
    taps: usize,
    stopband_weight: f32,
) -> Vec<f32> {
    use std::f64::consts::PI as PI64;
    // The solve is dense, O(taps³): 2047 taps is about a second in a release build.
    let taps = taps.clamp(3, 2047) | 1;
    let half = (taps - 1) / 2;
    let rate = design_rate(sample_rate);
    let to_w = |hz: f64| clamp64(2.0 * PI64 * hz / rate, 0.0, PI64);
    let width = f64::from(transition_hz.max(0.0)) / 2.0;
    let pass_edge = to_w(f64::from(cutoff) - width);
    let stop_edge = to_w(f64::from(cutoff) + width).max(pass_edge);
    let weight = f64::from(stopband_weight).max(1e-6);
    // ∫ cos(m·w) dw over [from, to].
    let integral = |m: i64, from: f64, to: f64| {
        if m == 0 {
            to - from
        } else {
            let m = m as f64;
            ((m * to).sin() - (m * from).sin()) / m
        }
    };
    // A(w) = Σ a_k cos(k·w); minimise Σ_bands W ∫ (A − D)²: the normal equations Q a = b.
    let size = half + 1;
    let mut q = vec![0.0f64; size * size];
    let mut b = vec![0.0f64; size];
    for k in 0..size {
        for l in 0..size {
            let (sum, difference) = ((k + l) as i64, k as i64 - l as i64);
            let band = |from, to| 0.5 * (integral(difference, from, to) + integral(sum, from, to));
            q[k * size + l] = band(0.0, pass_edge) + weight * band(stop_edge, PI64);
        }
        b[k] = integral(k as i64, 0.0, pass_edge);
    }
    // A band-less design (the transition covers everything) is singular: its unknowns
    // stay at zero, the best that can be said of them.
    crate::math::solve_in_place(&mut q, &mut b, 1e-300);
    let a = b;
    // h[half ± k] = a_k / 2 (k > 0), h[half] = a_0.
    let mut coefficients = vec![0.0f32; taps];
    coefficients[half] = a[0] as f32;
    for k in 1..size {
        let value = (a[k] / 2.0) as f32;
        coefficients[half - k] = value;
        coefficients[half + k] = value;
    }
    coefficients
}

/// The longest equiripple design (`4m + 3`, so a half-band of this length keeps its
/// layout).
pub(crate) const MAX_EQUIRIPPLE_TAPS: usize = 1023;

/// Equiripple low-pass coefficients (Parks–McClellan / Remez exchange).
///
/// The linear-phase filter of `taps` taps (made odd, at most 1023) whose largest weighted
/// error is as small as possible, with flat ripple in the passband (below
/// `cutoff − transition_hz/2`) and the stopband (above `cutoff + transition_hz/2`).
/// `stopband_weight` > 1 trades passband ripple for stopband attenuation (the stopband
/// ripple is the passband's / weight). For the same length it has the deepest worst-case
/// stopband of any design here.
pub fn low_pass_equiripple(
    cutoff: f32,
    transition_hz: f32,
    sample_rate: f64,
    taps: usize,
    stopband_weight: f32,
) -> Vec<f32> {
    let taps = taps.clamp(3, MAX_EQUIRIPPLE_TAPS) | 1;
    let half = (taps - 1) / 2;
    let rate = design_rate(sample_rate);
    let width = f64::from(transition_hz.max(0.0)) / 2.0;
    // Band edges as fractions of the sample rate (0..0.5).
    let pass_edge = clamp64((f64::from(cutoff) - width) / rate, 1e-4, 0.499);
    let stop_edge = clamp64((f64::from(cutoff) + width) / rate, pass_edge + 1e-4, 0.4999);
    let weight = f64::from(stopband_weight).max(1e-6);
    let Some(a) = remez(half + 1, pass_edge, stop_edge, weight) else {
        // The exchange didn't converge (the spec asks for ripple below f64 precision,
        // say): the least-squares design of the same spec is the next best thing.
        return low_pass_least_squares(cutoff, transition_hz, sample_rate, taps, stopband_weight);
    };
    let mut coefficients = vec![0.0f32; taps];
    coefficients[half] = a[0] as f32;
    for k in 1..=half {
        let value = (a[k] / 2.0) as f32;
        coefficients[half - k] = value;
        coefficients[half + k] = value;
    }
    coefficients
}

/// Remez exchange for `A(w) = Σ a_k cos(k w)`, k < `count`: 1 below `pass_edge`, 0 above
/// `stop_edge` (fractions of the rate), stopband error weighted by `weight`.
/// `None` when the exchange doesn't converge (the spec asks for ripple below f64
/// precision, or the extremal set collapses).
fn remez(count: usize, pass_edge: f64, stop_edge: f64, weight: f64) -> Option<Vec<f64>> {
    use std::f64::consts::PI as PI64;
    // A dense grid over both bands, in radians.
    let density = 16;
    let points = (count * density).max(64);
    let pass_points = ((points as f64) * pass_edge / (pass_edge + 0.5 - stop_edge))
        .round()
        .max(8.0) as usize;
    let stop_points = points.saturating_sub(pass_points).max(8);
    let mut grid: Vec<(f64, f64, f64)> = Vec::with_capacity(pass_points + stop_points);
    for i in 0..pass_points {
        let f = pass_edge * i as f64 / (pass_points - 1) as f64;
        grid.push((2.0 * PI64 * f, 1.0, 1.0));
    }
    for i in 0..stop_points {
        let f = stop_edge + (0.5 - stop_edge) * i as f64 / (stop_points - 1) as f64;
        grid.push((2.0 * PI64 * f, 0.0, weight));
    }
    let r = count;
    // Initial extremal set: r + 1 points spread over the grid.
    let mut extremal: Vec<usize> = (0..=r).map(|k| k * (grid.len() - 1) / r).collect();
    let mut interpolation = (Vec::new(), Vec::new(), Vec::new(), 0.0);
    let mut converged = false;
    for _ in 0..100 {
        // δ and the interpolation through the first r extremal points.
        let x: Vec<f64> = extremal.iter().map(|&i| grid[i].0.cos()).collect();
        let b = barycentric_weights;
        let all = b(&x);
        let (mut numerator, mut denominator) = (0.0, 0.0);
        for k in 0..=r {
            let (_, desired, w) = grid[extremal[k]];
            let sign = if k % 2 == 0 { 1.0 } else { -1.0 };
            numerator += all[k] * desired;
            denominator += sign * all[k] / w;
        }
        let delta = numerator / denominator;
        if !delta.is_finite() || delta.abs() < 1e-12 {
            return None;
        }
        let nodes: Vec<f64> = x[..r].to_vec();
        let weights = b(&nodes);
        let values: Vec<f64> = (0..r)
            .map(|k| {
                let (_, desired, w) = grid[extremal[k]];
                let sign = if k % 2 == 0 { 1.0 } else { -1.0 };
                desired - sign * delta / w
            })
            .collect();
        let response = |w: f64| barycentric(w.cos(), &nodes, &weights, &values);
        let error: Vec<f64> = grid
            .iter()
            .map(|&(w, d, wt)| wt * (response(w) - d))
            .collect();
        interpolation = (nodes, weights, values, delta);
        // New extremal set: local extrema of the error, alternating in sign.
        let mut candidates: Vec<usize> = (0..grid.len())
            .filter(|&i| {
                let e = error[i];
                let left = if i == 0 || i == pass_points {
                    None
                } else {
                    Some(error[i - 1])
                };
                let right = if i + 1 == grid.len() || i + 1 == pass_points {
                    None
                } else {
                    Some(error[i + 1])
                };
                left.is_none_or(|l| e.abs() >= l.abs() || l.signum() != e.signum())
                    && right.is_none_or(|r| e.abs() >= r.abs() || r.signum() != e.signum())
            })
            .collect();
        // Merge runs of the same sign, keeping the largest.
        let merge = |candidates: &mut Vec<usize>| {
            let mut merged: Vec<usize> = Vec::with_capacity(candidates.len());
            for &i in candidates.iter() {
                match merged.last_mut() {
                    Some(last) if error[*last].signum() == error[i].signum() => {
                        if error[i].abs() > error[*last].abs() {
                            *last = i;
                        }
                    }
                    _ => merged.push(i),
                }
            }
            *candidates = merged;
        };
        merge(&mut candidates);
        while candidates.len() > r + 1 {
            // Drop the smaller end first (keeps alternation), else the smallest overall.
            let first = error[candidates[0]].abs();
            let last = error[candidates[candidates.len() - 1]].abs();
            if first < last {
                candidates.remove(0);
            } else {
                candidates.pop();
            }
        }
        if candidates.len() < r + 1 {
            return None;
        }
        let largest = candidates
            .iter()
            .map(|&i| error[i].abs())
            .fold(0.0, f64::max);
        // Done when the error's peaks all equal |δ| (the alternation theorem).
        converged = (largest - delta.abs()) <= 1e-6 * largest;
        let same = candidates == extremal;
        extremal = candidates;
        if converged || same {
            break;
        }
    }
    if !converged {
        return None;
    }
    // Coefficients from the response sampled at w_j = π j / (r − 1) (inverse DCT-I).
    let (nodes, weights, values, _) = interpolation;
    let m = (r - 1).max(1);
    let samples: Vec<f64> = (0..=m)
        .map(|j| {
            barycentric(
                (PI64 * j as f64 / m as f64).cos(),
                &nodes,
                &weights,
                &values,
            )
        })
        .collect();
    let coefficients = (0..r)
        .map(|k| {
            let sum: f64 = (0..=m)
                .map(|j| {
                    let end = if j == 0 || j == m { 0.5 } else { 1.0 };
                    end * samples[j] * (PI64 * (k * j) as f64 / m as f64).cos()
                })
                .sum();
            let scale = if k == 0 || k == m { 1.0 } else { 2.0 };
            scale * sum / m as f64
        })
        .collect::<Vec<f64>>();
    coefficients
        .iter()
        .all(|value| value.is_finite())
        .then_some(coefficients)
}

/// Barycentric weights `1 / Π (2(x_k − x_i))`, scaled so the largest is 1: computed in
/// the log domain, since over hundreds of nodes the raw products overflow f64. Every use
/// (δ and the interpolation) is a ratio, so the scale doesn't matter.
fn barycentric_weights(nodes: &[f64]) -> Vec<f64> {
    let logs: Vec<(f64, f64)> = (0..nodes.len())
        .map(|k| {
            let (mut log, mut sign) = (0.0, 1.0);
            for (i, &xi) in nodes.iter().enumerate() {
                if i != k {
                    let d = 2.0 * (nodes[k] - xi);
                    log -= d.abs().max(1e-300).ln();
                    if d < 0.0 {
                        sign = -sign;
                    }
                }
            }
            (log, sign)
        })
        .collect();
    let top = logs
        .iter()
        .map(|&(log, _)| log)
        .fold(f64::NEG_INFINITY, f64::max);
    logs.iter()
        .map(|&(log, sign)| sign * (log - top).exp())
        .collect()
}

/// Barycentric Lagrange interpolation through `(nodes, values)` at `x`.
fn barycentric(x: f64, nodes: &[f64], weights: &[f64], values: &[f64]) -> f64 {
    let (mut numerator, mut denominator) = (0.0, 0.0);
    for ((&node, &weight), &value) in nodes.iter().zip(weights).zip(values) {
        let difference = x - node;
        if difference.abs() < 1e-14 {
            return value;
        }
        let term = weight / difference;
        numerator += term * value;
        denominator += term;
    }
    numerator / denominator
}

/// Direct-form FIR over a linear history (`[taps - 1 previous inputs | block]`), so each
/// output is one contiguous, vectorized dot product. Allocates in [`Fir::new`] only.
#[derive(Debug, Clone)]
pub struct Fir {
    /// Coefficients reversed: output `i` is `dot(reversed, history[i..])`.
    reversed: Vec<f32>,
    history: Vec<f32>,
    max_block: usize,
}

impl Fir {
    /// `max_block`: the longest slice `process_block` handles in one pass (longer slices
    /// are split, so it only affects speed).
    pub fn new(coefficients: &[f32], max_block: usize) -> Self {
        let taps = coefficients.len().max(1);
        let mut reversed = vec![0.0; taps];
        for (r, c) in reversed.iter_mut().rev().zip(coefficients) {
            *r = *c;
        }
        let max_block = max_block.max(1);
        Self {
            reversed,
            history: vec![0.0; taps - 1 + max_block],
            max_block,
        }
    }

    /// How many coefficients the filter has.
    pub fn taps(&self) -> usize {
        self.reversed.len()
    }

    /// Swaps in new coefficients without allocating (the state is kept). Uses the first
    /// [`Fir::taps`] of them; missing taps are zero.
    pub fn set_coefficients(&mut self, coefficients: &[f32]) {
        self.reversed.fill(0.0);
        for (r, c) in self.reversed.iter_mut().rev().zip(coefficients) {
            *r = *c;
        }
    }

    /// The complex response of the current coefficients at `frequency`.
    pub fn response(&self, frequency: f32, sample_rate: f64) -> crate::Complex64 {
        let z1 = crate::filter::unit_delay(frequency, sample_rate);
        // `reversed` runs from the last tap to the first: Horner in its order.
        self.reversed
            .iter()
            .fold(crate::Complex64::new(0.0, 0.0), |acc, &c| {
                acc * z1 + f64::from(c)
            })
    }

    /// Delay of a linear-phase (symmetric) design, in whole samples (rounded up from
    /// [`latency_exact`](Self::latency_exact) for an even tap count).
    pub fn latency(&self) -> u32 {
        self.latency_exact().round() as u32
    }

    /// Delay of a linear-phase (symmetric) design, in samples: `(taps - 1) / 2`.
    pub fn latency_exact(&self) -> f64 {
        (self.taps() - 1) as f64 / 2.0
    }

    /// Filters `samples` in place.
    pub fn process_block(&mut self, samples: &mut [f32]) {
        let keep = self.taps() - 1;
        for chunk in samples.chunks_mut(self.max_block) {
            let n = chunk.len();
            self.history[keep..keep + n].copy_from_slice(chunk);
            for (i, out) in chunk.iter_mut().enumerate() {
                *out = dot(&self.reversed, &self.history[i..]);
            }
            self.history.copy_within(n..n + keep, 0);
        }
    }

    /// One sample (block processing is faster).
    #[inline]
    pub fn process_sample(&mut self, x: f32) -> f32 {
        let mut sample = [x];
        self.process_block(&mut sample);
        sample[0]
    }

    /// Clears the history; the coefficients stay.
    pub fn reset(&mut self) {
        self.history.fill(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transition_method_matches_its_formula_and_cuts() {
        let sr = 48_000.0;
        let h = low_pass_transition(6_000.0, sr, 64, 0.05, 2.0);
        assert_eq!(h.len(), 65);
        // The centre is 2·fc/fs; tap i is
        // sin(2π(i − N/2)·fc/fs)/(π(i − N/2)) · (sin(x2)/x2)^spline.
        assert!((h[32] - 0.25).abs() < 1e-7);
        let x = std::f64::consts::PI * (40.0 - 32.0);
        let x2 = std::f64::consts::PI * 0.05 * 8.0 / 2.0;
        let expected = (2.0 * x * 0.125).sin() / x * (x2.sin() / x2).powi(2);
        assert!((f64::from(h[40]) - expected).abs() < 1e-7);
        assert!((magnitude(&h, 1_000.0, sr) - 1.0).abs() < 0.01);
        assert!(magnitude(&h, 12_000.0, sr) < 0.01);
    }

    #[test]
    fn equiripple_low_pass_has_flat_ripple_and_the_deepest_stopband() {
        let sr = 48_000.0;
        let taps = 63;
        let pm = low_pass_equiripple(6_000.0, 2_400.0, sr, taps, 10.0);
        assert_eq!(pm.len(), taps);
        assert!(
            pm.iter().zip(pm.iter().rev()).all(|(a, b)| a == b),
            "linear phase"
        );
        let gain = |c: &[f32], f: f32| magnitude(c, f, sr);
        // Passband 0..4800 Hz, stopband 7200..24000 Hz.
        let pass_ripple = (0..=480)
            .map(|i| (gain(&pm, i as f32 * 10.0) - 1.0).abs())
            .fold(0.0f32, f32::max);
        let stop_ripple = (0..=1680)
            .map(|i| gain(&pm, 7_200.0 + i as f32 * 10.0))
            .fold(0.0f32, f32::max);
        // Equiripple: stopband ripple ≈ passband ripple / weight.
        let ratio = pass_ripple / stop_ripple;
        assert!(
            (ratio - 10.0).abs() < 1.0,
            "ripple ratio {ratio} ({pass_ripple} / {stop_ripple})"
        );
        // Deeper worst-case stopband than least squares with the same length and weight.
        let ls = low_pass_least_squares(6_000.0, 2_400.0, sr, taps, 10.0);
        let ls_stop = (0..=1680)
            .map(|i| gain(&ls, 7_200.0 + i as f32 * 10.0))
            .fold(0.0f32, f32::max);
        assert!(
            stop_ripple < ls_stop,
            "equiripple {stop_ripple} vs least squares {ls_stop}"
        );
        assert!(
            20.0 * stop_ripple.log10() < -55.0,
            "{} dB",
            20.0 * stop_ripple.log10()
        );
        // Other lengths and edges converge too.
        for (taps, cutoff, transition) in [
            (31, 12_000.0, 4_000.0),
            (127, 1_000.0, 500.0),
            (255, 18_000.0, 1_000.0),
        ] {
            let c = low_pass_equiripple(cutoff, transition, sr, taps, 1.0);
            let pass = (0..=100)
                .map(|i| (gain(&c, (cutoff - transition / 2.0) * i as f32 / 100.0) - 1.0).abs())
                .fold(0.0f32, f32::max);
            let stop = (0..=200)
                .map(|i| {
                    gain(
                        &c,
                        cutoff
                            + transition / 2.0
                            + (24_000.0 - cutoff - transition / 2.0) * i as f32 / 200.0,
                    )
                })
                .fold(0.0f32, f32::max);
            assert!(
                pass < 0.2 && stop < 0.2 && (pass / stop - 1.0).abs() < 0.2,
                "{taps} taps: {pass} / {stop}"
            );
        }
    }

    #[test]
    fn a_one_tap_low_pass_is_a_unit_impulse_whatever_the_window() {
        for window in [Window::Rectangular, Window::Hann, Window::Blackman] {
            let length = FirLength::Taps { taps: 1, window };
            assert_eq!(low_pass(1_000.0, 48_000.0, length), [1.0], "{window:?}");
        }
    }

    #[test]
    fn every_design_takes_an_unusable_sample_rate_as_48_khz() {
        let taps = FirLength::Taps {
            taps: 31,
            window: Window::Hann,
        };
        let kaiser = FirLength::Kaiser {
            transition_hz: 4_000.0,
            attenuation_db: 60.0,
        };
        let designs = |rate: f64| {
            [
                low_pass(6_000.0, rate, taps),
                low_pass(6_000.0, rate, kaiser),
                high_pass(6_000.0, rate, kaiser),
                band_pass(2_000.0, 6_000.0, rate, kaiser),
                low_pass_transition(6_000.0, rate, 30, 0.05, 2.0),
                low_pass_least_squares(6_000.0, 2_400.0, rate, 31, 1.0),
                low_pass_equiripple(6_000.0, 2_400.0, rate, 31, 1.0),
            ]
        };
        let at_48k = designs(48_000.0);
        assert!((magnitude(&at_48k[0], 0.0, 48_000.0) - 1.0).abs() < 1e-6);
        for bad in [0.0, -44_100.0, f64::NAN, f64::INFINITY] {
            assert_eq!(designs(bad), at_48k, "{bad}");
        }
        // A rate of 1 is a design in fractions of the rate, not an unusable one.
        let normalised = [
            low_pass(0.125, 1.0, taps),
            low_pass_transition(0.125, 1.0, 30, 0.05, 2.0),
            low_pass_least_squares(0.125, 0.05, 1.0, 31, 1.0),
            low_pass_equiripple(0.125, 0.05, 1.0, 31, 1.0),
        ];
        for (normalised, at_48k) in normalised.iter().zip([0, 4, 5, 6]) {
            let worst = normalised
                .iter()
                .zip(&designs(48_000.0)[at_48k])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f32::max);
            assert!(worst < 1e-6, "design {at_48k}: {worst}");
        }
    }

    #[test]
    fn hostile_design_inputs_stay_bounded_and_finite() {
        let sr = 48_000.0;
        let huge = FirLength::Kaiser {
            transition_hz: 0.0,
            attenuation_db: f32::INFINITY,
        };
        assert!(low_pass(1_000.0, sr, huge).len() <= MAX_TAPS);
        let nan = FirLength::Kaiser {
            transition_hz: f32::NAN,
            attenuation_db: f32::NAN,
        };
        assert!(low_pass(1_000.0, sr, nan).iter().all(|x| x.is_finite()));
        assert!(
            low_pass_least_squares(f32::NAN, 100.0, sr, 31, 1.0)
                .iter()
                .all(|x| x.is_finite())
        );
        assert!(
            low_pass_equiripple(f32::NAN, f32::NAN, sr, 31, f32::NAN)
                .iter()
                .all(|x| x.is_finite())
        );
    }

    #[test]
    fn long_equiripple_designs_converge_or_fall_back_never_nan() {
        let sr = 48_000.0;
        for (taps, transition, equiripple) in [
            (511, 150.0, true),
            (1023, 80.0, true),
            // Ripple far below f64 precision: no convergence, least squares instead.
            (1023, 2_400.0, false),
        ] {
            let c = low_pass_equiripple(6_000.0, transition, sr, taps, 1.0);
            assert!(c.iter().all(|x| x.is_finite()), "{taps} taps");
            let (pass_edge, stop_edge) = (6_000.0 - transition / 2.0, 6_000.0 + transition / 2.0);
            let pass = (0..=480)
                .map(|i| (magnitude(&c, pass_edge * i as f32 / 480.0, sr) - 1.0).abs())
                .fold(0.0f32, f32::max);
            let stop = (0..=1680)
                .map(|i| {
                    magnitude(
                        &c,
                        stop_edge + (24_000.0 - stop_edge) * i as f32 / 1680.0,
                        sr,
                    )
                })
                .fold(0.0f32, f32::max);
            assert!(pass < 0.05 && stop < 0.05, "{taps} taps: {pass} / {stop}");
            if equiripple {
                assert!(
                    (pass / stop - 1.0).abs() < 0.05,
                    "{taps} taps: {pass} vs {stop}"
                );
            }
        }
    }

    #[test]
    fn least_squares_low_pass_beats_a_windowed_sinc_of_the_same_length() {
        let sr = 48_000.0;
        let ls = low_pass_least_squares(6_000.0, 2_400.0, sr, 63, 10.0);
        assert_eq!(ls.len(), 63);
        assert!(
            ls.iter().zip(ls.iter().rev()).all(|(a, b)| a == b),
            "linear phase"
        );
        let level = |c: &[f32], f: f32| 20.0 * magnitude(c, f, sr).log10();
        let worst_pass = (0..=48)
            .map(|i| level(&ls, i as f32 * 100.0))
            .fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(worst_pass < 0.1, "passband ripple {worst_pass} dB");
        let worst_stop = (0..=200)
            .map(|i| level(&ls, 7_200.0 + i as f32 * 84.0))
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(worst_stop < -48.0, "stopband {worst_stop} dB");
        // Total stopband energy below a Hamming-windowed sinc with the same taps.
        let sinc = low_pass(
            6_000.0,
            sr,
            FirLength::Taps {
                taps: 63,
                window: Window::Hamming,
            },
        );
        let energy = |c: &[f32]| {
            (0..=200)
                .map(|i| magnitude(c, 7_200.0 + i as f32 * 84.0, sr).powi(2))
                .sum::<f32>()
        };
        assert!(
            energy(&ls) < energy(&sinc),
            "{} vs {}",
            energy(&ls),
            energy(&sinc)
        );
    }

    const SR: f64 = 48_000.0;
    const KAISER: FirLength = FirLength::Kaiser {
        transition_hz: 500.0,
        attenuation_db: 60.0,
    };

    #[test]
    fn kaiser_low_pass_meets_its_spec() {
        let h = low_pass(2_000.0, SR, KAISER);
        assert_eq!(h.len() % 2, 1);
        for f in [0.0, 500.0, 1_500.0] {
            assert!((magnitude(&h, f, SR) - 1.0).abs() < 0.01, "passband at {f}");
        }
        assert!(
            (magnitude(&h, 2_000.0, SR) - 0.5).abs() < 0.02,
            "-6 dB at cutoff"
        );
        for f in [2_300.0, 5_000.0, 20_000.0] {
            assert!(magnitude(&h, f, SR) < 1.2e-3, "stopband at {f}");
        }
    }

    #[test]
    fn high_and_band_pass() {
        let h = high_pass(2_000.0, SR, KAISER);
        assert!(magnitude(&h, 100.0, SR) < 1.2e-3);
        assert!((magnitude(&h, 6_000.0, SR) - 1.0).abs() < 0.01);
        let b = band_pass(
            1_000.0,
            4_000.0,
            SR,
            FirLength::Taps {
                taps: 255,
                window: Window::BlackmanHarris,
            },
        );
        assert_eq!(b.len(), 255);
        assert!((magnitude(&b, 2_500.0, SR) - 1.0).abs() < 0.01);
        assert!(magnitude(&b, 100.0, SR) < 0.01);
        assert!(magnitude(&b, 10_000.0, SR) < 0.01);
    }

    #[test]
    fn fir_matches_direct_convolution() {
        let h: Vec<f32> = (0..37).map(|n| ((n * 13) % 7) as f32 - 3.0).collect();
        let input: Vec<f32> = (0..500).map(|n| ((n * 31) % 17) as f32 / 17.0).collect();
        let mut fir = Fir::new(&h, 64);
        let mut output = input.clone();
        let (a, rest) = output.split_at_mut(3);
        fir.process_block(a);
        let (b, c) = rest.split_at_mut(200);
        fir.process_block(b);
        for sample in c.iter_mut() {
            *sample = fir.process_sample(*sample);
        }
        for (n, &y) in output.iter().enumerate() {
            let expected: f32 = (0..h.len().min(n + 1)).map(|k| h[k] * input[n - k]).sum();
            assert!((y - expected).abs() < 1e-3, "{n}: {y} vs {expected}");
        }
        assert_eq!(fir.latency(), 18);
        assert_eq!(fir.latency_exact(), 18.0);
    }
}
