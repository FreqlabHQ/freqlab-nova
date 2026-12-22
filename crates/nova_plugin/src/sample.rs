//! The sample type the DSP processes in ([`Dsp::Sample`](crate::Dsp::Sample)): `f32` or
//! `f64`.

use std::ops::{Add, AddAssign, Mul, MulAssign, Sub};

/// What precision a plugin's DSP runs in, from its [`Dsp::Sample`](crate::Dsp::Sample).
/// With `F64` the host is told the plugin takes 64-bit buffers (VST3 `kSample64`, CLAP
/// 64-bit ports) and 32-bit hosts are converted at the boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Precision {
    /// 32-bit floats (`type Sample = f32`).
    #[default]
    F32,
    /// 64-bit floats (`type Sample = f64`).
    F64,
}

/// `f32` or `f64`: the sample type of a [`Block`](crate::Block), so DSP code can be
/// written once for both precisions.
pub trait Sample:
    Copy
    + Default
    + PartialEq
    + PartialOrd
    + Send
    + Sync
    + 'static
    + Add<Output = Self>
    + Sub<Output = Self>
    + Mul<Output = Self>
    + AddAssign
    + MulAssign
    + std::fmt::Debug
{
    /// Silence.
    const ZERO: Self;
    /// The [`Precision`] this type is.
    const PRECISION: Precision;
    /// Converts from `f32`.
    fn from_f32(value: f32) -> Self;
    /// Converts from `f64` (rounding for `f32`).
    fn from_f64(value: f64) -> Self;
    /// Converts to `f32` (rounding for `f64`).
    fn to_f32(self) -> f32;
    /// Converts to `f64`.
    fn to_f64(self) -> f64;
}

impl Sample for f32 {
    const ZERO: Self = 0.0;
    const PRECISION: Precision = Precision::F32;
    #[inline]
    fn from_f32(value: f32) -> Self {
        value
    }
    #[inline]
    fn from_f64(value: f64) -> Self {
        value as f32
    }
    #[inline]
    fn to_f32(self) -> f32 {
        self
    }
    #[inline]
    fn to_f64(self) -> f64 {
        self as f64
    }
}

impl Sample for f64 {
    const ZERO: Self = 0.0;
    const PRECISION: Precision = Precision::F64;
    #[inline]
    fn from_f32(value: f32) -> Self {
        value as f64
    }
    #[inline]
    fn from_f64(value: f64) -> Self {
        value
    }
    #[inline]
    fn to_f32(self) -> f32 {
        self as f32
    }
    #[inline]
    fn to_f64(self) -> f64 {
        self
    }
}
