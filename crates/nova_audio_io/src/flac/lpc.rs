//! Prediction for FLAC subframes: the fixed polynomial predictors and LPC
//! (Levinson-Durbin on a windowed autocorrelation, coefficients quantized as libFLAC
//! does), each refusing a block whose prediction or residual would leave 32 bits.

pub(super) const MAX_LPC_ORDER: usize = 12;
/// The widest quantized coefficient (4 bits in the subframe; 15 is the subset limit).
pub(super) const MAX_PRECISION: u32 = 15;
pub(super) const MIN_PRECISION: u32 = 5;
/// Largest LPC shift (5 signed bits; negative shifts are refused by some decoders).
const MAX_SHIFT: i32 = 15;

/// `r` if it fits the 32-bit residual decoders store (all of `i32` but its minimum,
/// whose magnitude has no positive twin).
fn fit(r: i64) -> Option<i32> {
    i32::try_from(r).ok().filter(|&r| r != i32::MIN)
}

/// The order-`order` fixed-predictor residuals of `x` (from sample `order` on) into
/// `out`; false if one wouldn't fit.
pub(super) fn fixed_residuals(x: &[i32], order: usize, out: &mut Vec<i32>) -> bool {
    out.clear();
    let at = |i: usize| i64::from(x[i]);
    for i in order..x.len() {
        let r = match order {
            0 => at(i),
            1 => at(i) - at(i - 1),
            2 => at(i) - 2 * at(i - 1) + at(i - 2),
            3 => at(i) - 3 * at(i - 1) + 3 * at(i - 2) - at(i - 3),
            _ => at(i) - 4 * at(i - 1) + 6 * at(i - 2) - 4 * at(i - 3) + at(i - 4),
        };
        let Some(r) = fit(r) else {
            return false;
        };
        out.push(r);
    }
    true
}

/// The fixed-predictor order (0 to 4) whose residuals have the smallest magnitude, as
/// libFLAC picks it before coding only that one.
pub(super) fn best_fixed_order(x: &[i32]) -> usize {
    let mut totals = [0u64; 5];
    let at = |i: usize| i64::from(x[i]);
    for i in 4..x.len() {
        let d0 = at(i);
        let d1 = d0 - at(i - 1);
        let d2 = d1 - (at(i - 1) - at(i - 2));
        let d3 = d2 - (at(i - 1) - 2 * at(i - 2) + at(i - 3));
        let d4 = d3 - (at(i - 1) - 3 * at(i - 2) + 3 * at(i - 3) - at(i - 4));
        for (total, d) in totals.iter_mut().zip([d0, d1, d2, d3, d4]) {
            *total += d.unsigned_abs();
        }
    }
    let usable = x.len().saturating_sub(1).min(4);
    (0..=usable).fold(0, |best, order| {
        if totals[order] < totals[best] {
            order
        } else {
            best
        }
    })
}

/// The residuals of `x` under quantized coefficients `coefs` (the first for the previous
/// sample) and `shift` into `out`; false if a prediction or residual wouldn't fit 32 bits.
pub(super) fn lpc_residuals(x: &[i32], coefs: &[i32], shift: u32, out: &mut Vec<i32>) -> bool {
    // A fixed tap count lets the compiler unroll the inner loop; spare taps are zero.
    fn run<const N: usize>(x: &[i32], coefs: &[i32], shift: u32, out: &mut Vec<i32>) -> bool {
        let order = coefs.len();
        let mut taps = [0i64; N];
        for (tap, &c) in taps.iter_mut().zip(coefs) {
            *tap = i64::from(c);
        }
        out.clear();
        for i in order..x.len() {
            // |coef| < 2^15 and |x| <= 2^31 over at most 12 taps: inside an i64.
            let history = &x[i.saturating_sub(N)..i];
            let sum: i64 = history
                .iter()
                .rev()
                .zip(&taps)
                .map(|(&s, &tap)| tap * i64::from(s))
                .sum();
            let prediction = sum >> shift;
            if i32::try_from(prediction).is_err() {
                return false;
            }
            let Some(r) = fit(i64::from(x[i]) - prediction) else {
                return false;
            };
            out.push(r);
        }
        true
    }
    match coefs.len() {
        0..=4 => run::<4>(x, coefs, shift, out),
        5..=8 => run::<8>(x, coefs, shift, out),
        _ => run::<MAX_LPC_ORDER>(x, coefs, shift, out),
    }
}

pub(super) fn autocorrelation(x: &[f64], out: &mut [f64]) {
    for (lag, value) in out.iter_mut().enumerate() {
        *value = x[lag..].iter().zip(x).map(|(a, b)| a * b).sum();
    }
}

/// Levinson-Durbin: predictor coefficients for orders 1 to `autoc.len() - 1` from an
/// autocorrelation (`lp[order - 1][j]` weighs the sample `j + 1` back) and each order's
/// prediction error. Returns the orders found; it stops where the error stops being
/// positive (the signal is fully predicted, or rounding has taken over).
pub(super) fn levinson_durbin(
    autoc: &[f64],
    lp: &mut [[f64; MAX_LPC_ORDER]; MAX_LPC_ORDER],
    errors: &mut [f64; MAX_LPC_ORDER],
) -> usize {
    let mut a = [0.0; MAX_LPC_ORDER];
    let mut error = autoc[0];
    for i in 0..autoc.len() - 1 {
        if !(error > 0.0 && error.is_finite()) {
            return i;
        }
        let mut acc = autoc[i + 1];
        for j in 0..i {
            acc -= a[j] * autoc[i - j];
        }
        let k = acc / error;
        let previous = a;
        a[i] = k;
        for j in 0..i {
            a[j] = previous[j] - k * previous[i - 1 - j];
        }
        error *= 1.0 - k * k;
        lp[i] = a;
        errors[i] = error;
    }
    autoc.len() - 1
}

/// libFLAC's estimate of a residual's bits from the prediction error over `len`
/// windowed samples.
pub(super) fn expected_bits(error: f64, len: usize) -> f64 {
    if error > 0.0 {
        (0.5 * (0.5 / len as f64 * error).log2()).max(0.0)
    } else if error < 0.0 {
        1e32
    } else {
        0.0
    }
}

/// Quantizes `lp` to `precision`-bit integers in `out`, feeding each rounding error into
/// the next coefficient, and returns the shift; `None` if the coefficients are zero or
/// too large for a non-negative shift.
pub(super) fn quantize_coefficients(lp: &[f64], precision: u32, out: &mut [i32]) -> Option<u32> {
    let largest = lp.iter().fold(0.0f64, |m, &c| m.max(c.abs()));
    if !(largest >= f64::MIN_POSITIVE && largest.is_finite()) {
        return None;
    }
    // One bit is the sign; the largest coefficient takes the rest (below 2^(precision-1)).
    let log2 = largest.log2().floor() as i32;
    let shift = (precision as i32 - 2 - log2).min(MAX_SHIFT);
    if shift < 0 {
        return None;
    }
    let max = (1i32 << (precision - 1)) - 1;
    let min = -(1i32 << (precision - 1));
    let scale = f64::from(1u32 << shift);
    let mut error = 0.0;
    for (q, &c) in out.iter_mut().zip(lp) {
        error += c * scale;
        let rounded = (error.round() as i32).clamp(min, max);
        error -= f64::from(rounded);
        *q = rounded;
    }
    Some(shift as u32)
}

/// libFLAC's coefficient precision for a depth and block length.
pub(super) fn default_precision(depth: u32, len: usize) -> u32 {
    if depth < 16 {
        return (2 + depth / 2).max(MIN_PRECISION);
    }
    match len {
        0..=192 => 7,
        193..=384 => 8,
        385..=576 => 9,
        577..=1152 => 10,
        1153..=2304 => 11,
        2305..=4608 => 12,
        _ => 13,
    }
}

/// A Tukey window: flat in the middle, cosine tapers over `ratio` of the length
/// (1.0 is a Hann window).
pub(super) fn tukey(len: usize, ratio: f64) -> Vec<f64> {
    let taper = ((ratio / 2.0 * len as f64) as usize).max(1);
    (0..len)
        .map(|n| {
            let edge = n.min(len - 1 - n);
            if edge >= taper {
                1.0
            } else {
                0.5 - 0.5 * (std::f64::consts::PI * edge as f64 / taper as f64).cos()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predictors_that_would_overflow_are_refused() {
        let mut out = Vec::new();
        assert!(!lpc_residuals(
            &[i32::MAX, i32::MAX, 0],
            &[1 << 14, 1 << 14],
            0,
            &mut out
        ));
        assert!(fixed_residuals(&[1, 2, 4, 8, 16], 4, &mut out));
        // 16 - 4 * 8 + 6 * 4 - 4 * 2 + 1
        assert_eq!(out, [1]);
        assert!(!fixed_residuals(&[i32::MIN + 1, i32::MAX], 1, &mut out));
        assert_eq!(fit(i64::from(i32::MIN)), None);
    }

    #[test]
    fn levinson_durbin_finds_a_sine_predictor() {
        // A sine obeys x[n] = 2 cos(w) x[n-1] - x[n-2].
        let w = 0.05f64;
        let x: Vec<f64> = tukey(4096, 0.5)
            .iter()
            .enumerate()
            .map(|(n, g)| (w * n as f64).sin() * 1000.0 * g)
            .collect();
        let mut autoc = [0.0; 3];
        autocorrelation(&x, &mut autoc);
        let mut lp = [[0.0; MAX_LPC_ORDER]; MAX_LPC_ORDER];
        let mut errors = [0.0; MAX_LPC_ORDER];
        assert_eq!(levinson_durbin(&autoc, &mut lp, &mut errors), 2);
        assert!((lp[1][0] - 2.0 * w.cos()).abs() < 1e-3, "{:?}", lp[1]);
        assert!((lp[1][1] + 1.0).abs() < 1e-3, "{:?}", lp[1]);
        assert!(errors[1] < errors[0] / 1000.0, "{errors:?}");
        let mut q = [0; 2];
        let shift = quantize_coefficients(&lp[1][..2], 12, &mut q).unwrap();
        assert_eq!(shift, 10);
        assert!(q[0] > 2000 && q[1] < -1000, "{q:?}");
        assert_eq!(quantize_coefficients(&[0.0, 0.0], 12, &mut q), None);
        assert_eq!(quantize_coefficients(&[f64::NAN], 12, &mut q), None);
    }
}
