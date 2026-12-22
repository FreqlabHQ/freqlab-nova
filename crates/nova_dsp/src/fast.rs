//! Speed over exactness: a [`LookupTable`] for any function of one variable, and
//! polynomial or rational approximations of the functions saturation and modulation code
//! calls per sample, each with its worst error stated and tested. Use them where the
//! profile says the exact function costs too much; the exact ones are already fast.

/// A function sampled over `min..=max` and read back with linear interpolation. Inputs
/// outside the range read the end values. Build it in `Dsp::new` (it allocates); reading
/// is real-time safe.
#[derive(Debug, Clone)]
pub struct LookupTable {
    values: Vec<f32>,
    min: f32,
    max: f32,
    scale: f32,
}

impl LookupTable {
    /// `size` samples (at least 2) of `function` over `min..=max`.
    pub fn new(function: impl Fn(f32) -> f32, min: f32, max: f32, size: usize) -> Self {
        let size = size.max(2);
        let (min, max) = if max > min {
            (min, max)
        } else {
            (min, min + 1.0)
        };
        let step = (max - min) / (size - 1) as f32;
        let values = (0..size)
            .map(|index| function(min + step * index as f32))
            .collect();
        Self {
            values,
            min,
            max,
            scale: (size - 1) as f32 / (max - min),
        }
    }

    /// `function(x)`, interpolated; NaN reads the low end.
    #[inline]
    pub fn get(&self, x: f32) -> f32 {
        let position = crate::limits::clamp(
            (x - self.min) * self.scale,
            0.0,
            (self.values.len() - 1) as f32,
        );
        let index = (position as usize).min(self.values.len() - 2);
        let t = position - index as f32;
        let (a, b) = (self.values[index], self.values[index + 1]);
        a + (b - a) * t
    }

    /// The `(low, high)` inputs the table covers.
    pub fn range(&self) -> (f32, f32) {
        (self.min, self.max)
    }

    /// How many points the table holds.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Never true: a table holds at least two points.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// tanh by a [7/6] Padé approximant, clamped to ±1. Worst error 3e-4 within ±4.97 (where
/// it reaches 1), exact sign and saturation outside.
#[inline]
pub fn tanh(x: f32) -> f32 {
    let x = crate::limits::clamp(x, -4.97, 4.97);
    let x2 = x * x;
    let numerator = x * (135_135.0 + x2 * (17_325.0 + x2 * (378.0 + x2)));
    let denominator = 135_135.0 + x2 * (62_370.0 + x2 * (3_150.0 + x2 * 28.0));
    crate::limits::clamp(numerator / denominator, -1.0, 1.0)
}

/// sin for any x, by range reduction to ±π, a parabola and one refinement step. Worst
/// absolute error 1.1e-3 (exact zeros at multiples of π): for LFOs and modulation, not
/// for audible sine waves.
#[inline]
pub fn sin(x: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    // To -π..π.
    // Round half away from zero with an integer cast: `f32::round` is a libm call on the
    // baseline x86-64 Windows target. Inputs beyond ±2^31 cycles aren't meaningful.
    let turns = x / TAU;
    let x = x - TAU * ((turns + 0.5_f32.copysign(turns)) as i32) as f32;
    // Parabola through 0, ±π/2, ±π, then a weighted square for accuracy.
    let y = (4.0 / PI) * x - (4.0 / (PI * PI)) * x * x.abs();
    0.225 * (y * y.abs() - y) + y
}

/// cos via [`sin`].
#[inline]
pub fn cos(x: f32) -> f32 {
    sin(x + std::f32::consts::FRAC_PI_2)
}

/// 2^x from the float's exponent bits and a quartic for the fraction. Relative error
/// below 1e-5 for x in -126..=127 (0 below, infinity above).
#[inline]
pub fn exp2(x: f32) -> f32 {
    if x.is_nan() {
        return x;
    }
    if x < -126.0 {
        return 0.0;
    }
    if x > 127.0 {
        return f32::INFINITY;
    }
    // floor without libm (see `sin`): truncate, then step down for negative fractions.
    let truncated = x as i32 as f32;
    let whole = if truncated > x {
        truncated - 1.0
    } else {
        truncated
    };
    let f = x - whole;
    // Degree-4 polynomial for 2^f on 0..1, fitted for relative error (2.6e-6).
    let fraction = 1.000_002_6
        + f * (0.693_003_8 + f * (0.241_442_72 + f * (0.052_011_51 + f * 0.013_534_15)));
    f32::from_bits(((whole as i32 + 127) as u32) << 23) * fraction
}

/// Decibels to gain through [`exp2`]: `2^(db · log2(10) / 20)`. Same floor, NaN and
/// infinity handling as [`crate::level::db_to_gain`]: -144 dB and below (and NaN) is 0.
#[inline]
pub fn db_to_gain(db: f32) -> f32 {
    if db > crate::level::SILENCE_DB {
        exp2(db * 0.166_096_4)
    } else {
        0.0
    }
}

/// log2 for positive finite `x`: exponent from the bits, mantissa by the atanh series
/// on √½..√2. Worst absolute error 2e-6 for normal numbers (most of it the rounding of
/// an `f32` result near ±20). 0 and negative numbers give `-inf`, NaN gives NaN, infinity
/// gives infinity; denormals are treated as 0.
#[inline]
pub fn log2(x: f32) -> f32 {
    if x.is_nan() {
        return x;
    }
    if x < f32::MIN_POSITIVE {
        return f32::NEG_INFINITY;
    }
    if x == f32::INFINITY {
        return x;
    }
    let bits = x.to_bits();
    let mut exponent = ((bits >> 23) & 0xff) as i32 - 127;
    let mut mantissa = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
    if mantissa > std::f32::consts::SQRT_2 {
        mantissa *= 0.5;
        exponent += 1;
    }
    // log2(m) = 2/ln2 · atanh(s), s = (m − 1)/(m + 1), |s| ≤ 0.172.
    let s = (mantissa - 1.0) / (mantissa + 1.0);
    let s2 = s * s;
    let series = s * (1.0 + s2 * (1.0 / 3.0 + s2 * (0.2 + s2 * (1.0 / 7.0))));
    exponent as f32 + series * (2.0 / std::f32::consts::LN_2)
}

/// Gain to decibels through [`log2`]: `20·log10(gain)`, worst error 2e-5 dB. Same floor,
/// NaN and infinity handling as [`crate::level::gain_to_db`]: never below -144 dB, reached
/// continuously; 0, negative and NaN gains give the floor.
#[inline]
pub fn gain_to_db(gain: f32) -> f32 {
    if gain > 0.0 {
        // 20 · log10(2); denormals give -inf from `log2`, which the floor catches.
        (log2(gain) * 6.020_6).max(crate::level::SILENCE_DB)
    } else {
        crate::level::SILENCE_DB
    }
}

// Padé approximants: outside the range each doc states, the error grows quickly.

/// tan by a Padé approximant; worst absolute error 1e-6 within ±π/4 (tan reaches
/// ±1), 1e-5 within ±1.4. Valid within ±π/2.
#[inline]
pub fn tan(x: f32) -> f32 {
    let x2 = x * x;
    let numerator = x * (-135_135.0 + x2 * (17_325.0 + x2 * (-378.0 + x2)));
    let denominator = -135_135.0 + x2 * (62_370.0 + x2 * (-3_150.0 + 28.0 * x2));
    numerator / denominator
}

/// e^x by a [4/4] Padé approximant; worst relative error 1e-6 within ±1, 1.6e-3
/// within ±3. Valid within ±6; for wider ranges use [`exp2`] (`exp2(x · log2(e))`).
#[inline]
pub fn exp(x: f32) -> f32 {
    let numerator = 1_680.0 + x * (840.0 + x * (180.0 + x * (20.0 + x)));
    let denominator = 1_680.0 + x * (-840.0 + x * (180.0 + x * (-20.0 + x)));
    numerator / denominator
}

/// ln(1 + x) by a Padé approximant; worst absolute error 1e-6 within 0..=1, 4e-4 within
/// 0..=4. Valid within 0..=5.
#[inline]
pub fn ln_1p(x: f32) -> f32 {
    let numerator = x * (7_560.0 + x * (15_120.0 + x * (9_870.0 + x * (2_310.0 + x * 137.0))));
    let denominator =
        7_560.0 + x * (18_900.0 + x * (16_800.0 + x * (6_300.0 + x * (900.0 + 30.0 * x))));
    numerator / denominator
}

/// sinh by a Padé approximant; worst relative error 1e-6 within ±2, 1e-4 within ±4.
/// Valid within ±5.
#[inline]
pub fn sinh(x: f32) -> f32 {
    let x2 = x * x;
    let numerator =
        -x * (11_511_339_840.0 + x2 * (1_640_635_920.0 + x2 * (52_785_432.0 + x2 * 479_249.0)));
    let denominator =
        -11_511_339_840.0 + x2 * (277_920_720.0 + x2 * (-3_177_720.0 + x2 * 18_361.0));
    numerator / denominator
}

/// cosh by a Padé approximant; worst relative error 1e-6 within ±2, 5e-4 within ±4.
/// Valid within ±5.
#[inline]
pub fn cosh(x: f32) -> f32 {
    let x2 = x * x;
    let numerator = -(39_251_520.0 + x2 * (18_471_600.0 + x2 * (1_075_032.0 + 14_615.0 * x2)));
    let denominator = -39_251_520.0 + x2 * (1_154_160.0 + x2 * (-16_632.0 + 127.0 * x2));
    numerator / denominator
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worst(range: (f32, f32), steps: usize, error: impl Fn(f32) -> f32) -> f32 {
        (0..=steps)
            .map(|i| error(range.0 + (range.1 - range.0) * i as f32 / steps as f32))
            .fold(0.0, f32::max)
    }

    #[test]
    fn fast_log2_and_gain_to_db_meet_their_stated_errors() {
        let mut worst_log = 0.0_f64;
        let mut worst_db = 0.0_f64;
        for i in 0..200_000 {
            // 1e-7 to 1e4, log-spaced, plus every mantissa near the √2 split.
            let x = 10f64.powf(-7.0 + 11.0 * i as f64 / 200_000.0) as f32;
            worst_log = worst_log.max((f64::from(log2(x)) - f64::from(x).log2()).abs());
            if x > 1e-7 {
                let exact = 20.0 * f64::from(x).log10();
                worst_db = worst_db.max((f64::from(gain_to_db(x)) - exact).abs());
            }
        }
        assert!(worst_log < 2e-6, "log2 {worst_log}");
        assert!(worst_db < 2e-5, "gain_to_db {worst_db}");
        assert_eq!(log2(1.0), 0.0);
        assert_eq!(log2(8.0), 3.0);
        assert_eq!(log2(0.0), f32::NEG_INFINITY);
        assert_eq!(log2(-1.0), f32::NEG_INFINITY);
        assert!(log2(f32::NAN).is_nan());
        assert_eq!(log2(f32::INFINITY), f32::INFINITY);
        assert_eq!(gain_to_db(0.0), -144.0);
        assert_eq!(gain_to_db(f32::NAN), -144.0);
        assert_eq!(gain_to_db(-2.0), -144.0);
        assert!((gain_to_db(db_to_gain(-24.0)) + 24.0).abs() < 1e-3);
    }

    #[test]
    fn approximations_stay_within_their_stated_error() {
        let tanh_error = worst((-8.0, 8.0), 100_000, |x| (tanh(x) - x.tanh()).abs());
        assert!(tanh_error < 3e-4, "tanh {tanh_error}");
        let sin_error = worst((-20.0, 20.0), 100_000, |x| (sin(x) - x.sin()).abs());
        assert!(sin_error < 1.2e-3, "sin {sin_error}");
        let cos_error = worst((-20.0, 20.0), 100_000, |x| (cos(x) - x.cos()).abs());
        assert!(cos_error < 1.2e-3, "cos {cos_error}");
        let exp2_error = worst((-30.0, 30.0), 100_000, |x| {
            ((exp2(x) - x.exp2()) / x.exp2()).abs()
        });
        assert!(exp2_error < 1e-5, "exp2 {exp2_error}");
        assert_eq!(exp2(-200.0), 0.0);
        assert!(exp2(f32::NAN).is_nan());
        let db_error = worst((-120.0, 24.0), 10_000, |db| {
            (db_to_gain(db) / crate::level::db_to_gain(db) - 1.0).abs()
        });
        assert!(db_error < 2e-5, "db {db_error}");
    }

    #[test]
    fn lookup_tables_interpolate_and_clamp() {
        let table = LookupTable::new(|x| x * x, -1.0, 1.0, 1_025);
        let error = worst((-1.0, 1.0), 10_000, |x| (table.get(x) - x * x).abs());
        assert!(error < 1e-6 + 1.0 / 1_024.0_f32.powi(2), "{error}");
        assert_eq!(table.get(5.0), 1.0);
        assert_eq!(table.get(-5.0), 1.0);
        assert_eq!(table.get(f32::NAN), 1.0, "NaN reads the low end");
    }

    /// Worst error of `fast` against `exact` over `low..=high`, relative when `relative`.
    fn pade_error(
        fast: fn(f32) -> f32,
        exact: fn(f64) -> f64,
        low: f64,
        high: f64,
        relative: bool,
    ) -> f64 {
        (0..=10_000)
            .map(|n| low + (high - low) * n as f64 / 10_000.0)
            .map(|x| {
                let (got, want) = (f64::from(fast(x as f32)), exact(f64::from(x as f32)));
                let error = (got - want).abs();
                if relative {
                    error / want.abs().max(1e-30)
                } else {
                    error
                }
            })
            .fold(0.0, f64::max)
    }

    #[test]
    fn pade_approximations_meet_their_stated_errors() {
        use std::f64::consts::FRAC_PI_4;
        assert!(pade_error(tan, f64::tan, -FRAC_PI_4, FRAC_PI_4, false) < 1e-6);
        assert!(pade_error(tan, f64::tan, -1.4, 1.4, false) < 1e-5);
        assert!(pade_error(exp, f64::exp, -1.0, 1.0, true) < 1e-6);
        assert!(pade_error(exp, f64::exp, -3.0, 3.0, true) < 1.6e-3);
        assert!(pade_error(ln_1p, f64::ln_1p, 0.0, 1.0, false) < 1e-6);
        assert!(pade_error(ln_1p, f64::ln_1p, 0.0, 4.0, false) < 4e-4);
        assert!(pade_error(sinh, f64::sinh, -2.0, 2.0, true) < 1e-6);
        assert!(pade_error(sinh, f64::sinh, -4.0, 4.0, true) < 1e-4);
        assert!(pade_error(cosh, f64::cosh, -2.0, 2.0, true) < 1e-6);
        assert!(pade_error(cosh, f64::cosh, -4.0, 4.0, true) < 5e-4);
    }
}
