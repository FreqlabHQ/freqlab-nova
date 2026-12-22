//! Limits that keep state finite whatever a caller passes: clamps that never panic, the
//! cutoff ranges the filter designs accept, the floor below which recursive state
//! becomes zero, and what counts as a usable sample rate.

/// `value` limited to `[low, high]`, for the audio thread: unlike `f32::clamp` it never
/// panics (when `low > high`, say from a sample rate of 0 before activation, the result is
/// `high`), and NaN becomes `low`.
#[inline]
pub fn clamp(value: f32, low: f32, high: f32) -> f32 {
    value.max(low).min(high)
}

/// [`clamp`] for `f64`.
#[inline]
pub(crate) fn clamp64(value: f64, low: f64, high: f64) -> f64 {
    value.max(low).min(high)
}

/// The highest cutoff the RBJ and cascade designs accept, as a fraction of the rate.
pub(crate) const BIQUAD_CUTOFF_CEILING: f64 = 0.499;

/// The highest cutoff the TPT structures (state-variable, first-order, ladder) accept, as
/// a fraction of the rate: `tan(π fc / fs)` grows without bound towards Nyquist.
pub(crate) const TPT_CUTOFF_CEILING: f64 = 0.49;

/// The cutoff every filter designs for: `cutoff` limited to 1 Hz ..= `ceiling` × the
/// rate. NaN reads as the top of the range, and at rates so low that the top is below
/// 1 Hz the result is 1 Hz, so a usable rate always gives finite coefficients.
#[inline]
pub(crate) fn clamp_cutoff(cutoff: f32, sample_rate: f64, ceiling: f64) -> f64 {
    f64::from(cutoff).min(sample_rate * ceiling).max(1.0)
}

/// Recursive `f32` state smaller than this (about -160 dB) is set to exactly zero: far
/// below anything audible, far above the subnormal range (under 1.2e-38), where a
/// decaying filter or reverb tail would otherwise spend a long time at many times the
/// cost per sample if the host hasn't turned on flush-to-zero.
pub(crate) const STATE_FLOOR: f32 = 1e-8;

/// [`STATE_FLOOR`] for `f64` state: lower, so the extra precision isn't thrown away.
pub(crate) const STATE_FLOOR_F64: f64 = 1e-15;

/// `x`, or zero when it is below [`STATE_FLOOR`] or NaN (so a NaN doesn't stick either).
/// The one rule for every recursive state in the crate: block processing applies it at
/// the end of each block, units run per sample have a `snap_to_zero` to call once per
/// block, and the reverb's and the chorus's delay loops apply it per sample.
#[inline]
pub(crate) fn snap(x: f32) -> f32 {
    if x.abs() > STATE_FLOOR { x } else { 0.0 }
}

/// [`snap`] for `f64` state, at [`STATE_FLOOR_F64`].
#[inline]
pub(crate) fn snap64(x: f64) -> f64 {
    if x.abs() > STATE_FLOOR_F64 { x } else { 0.0 }
}

/// Zeroes NaN and infinite samples, for input that must not reach recursive state or a
/// gain computer.
pub(crate) fn silence_non_finite(samples: &mut [f32]) {
    for sample in samples {
        if !sample.is_finite() {
            *sample = 0.0;
        }
    }
}

/// A sample rate filters can be designed for: finite and above 2 Hz. A DSP built before
/// activation can see 0 or NaN; designing with that would put NaN in the state for good.
#[inline]
pub(crate) fn is_usable_rate(sample_rate: f64) -> bool {
    sample_rate.is_finite() && sample_rate > 2.0
}

/// `sample_rate` if usable, else 48 kHz: for constructors, which have no earlier setting
/// to keep.
#[inline]
pub(crate) fn usable_rate_or_default(sample_rate: f64) -> f64 {
    if is_usable_rate(sample_rate) {
        sample_rate
    } else {
        48_000.0
    }
}
