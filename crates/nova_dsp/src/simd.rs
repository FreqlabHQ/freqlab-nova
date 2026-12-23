//! Portable SIMD on stable Rust: small lane types with element-wise arithmetic
//! ([`F32x4`], [`F32x8`], [`F64x2`], [`F64x4`]), the reductions the rest of the crate
//! runs on whole blocks ([`dot`], [`peak`], [`min_max`], [`sum_of_squares`]), and
//! [`Biquad4`] and [`Svf4`], filters running four channels in one register.
//!
//! The lane types are aligned arrays with element-wise operations written so LLVM's
//! vectorizers turn them into one instruction per operation: SSE2 on x86-64, NEON on
//! AArch64, `simd128` on WebAssembly when the build enables it
//! (`-C target-feature=+simd128`), and plain scalar code anywhere else, so every target
//! builds, `wasm32-unknown-unknown` included. No intrinsics and no dependency
//! (`std::simd` is unstable).
//!
//! The block reductions keep several partial results in lanes, so their order of
//! operations is fixed by the lane count, not by the target: the same input gives the
//! same bits on every machine. On x86-64, [`dot`] also has an AVX build of the same
//! code chosen at run time (`is_x86_feature_detected!`), which computes the identical
//! sums with wider registers. Each one has a scalar twin in [`scalar`] that the tests
//! check it against.
//!
//! Everything here is real-time safe (no allocation, locks or system calls).

use core::ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Sub, SubAssign};

macro_rules! lanes {
    ($(#[$doc:meta])* $name:ident, $t:ty, $n:literal, $align:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Default)]
        #[repr(C, align($align))]
        pub struct $name(pub [$t; $n]);

        impl $name {
            /// Lanes in the register.
            pub const LANES: usize = $n;
            /// Every lane zero.
            pub const ZERO: Self = Self([0.0; $n]);

            /// Every lane set to `value`.
            #[inline(always)]
            pub const fn splat(value: $t) -> Self {
                Self([value; $n])
            }

            /// The first lanes of `values`; missing lanes are zero.
            #[inline(always)]
            pub fn from_slice(values: &[$t]) -> Self {
                let mut lanes = [0.0; $n];
                for (lane, value) in lanes.iter_mut().zip(values) {
                    *lane = *value;
                }
                Self(lanes)
            }

            /// Writes the lanes to the start of `out` (as many as fit).
            #[inline(always)]
            pub fn write_to_slice(self, out: &mut [$t]) {
                for (value, lane) in out.iter_mut().zip(self.0) {
                    *value = lane;
                }
            }

            /// The lanes as an array.
            #[inline(always)]
            pub const fn to_array(self) -> [$t; $n] {
                self.0
            }

            #[inline(always)]
            fn map(self, f: impl Fn($t) -> $t) -> Self {
                let mut lanes = self.0;
                for lane in &mut lanes {
                    *lane = f(*lane);
                }
                Self(lanes)
            }

            #[inline(always)]
            fn zip(self, other: Self, f: impl Fn($t, $t) -> $t) -> Self {
                let mut lanes = self.0;
                for (lane, other) in lanes.iter_mut().zip(other.0) {
                    *lane = f(*lane, other);
                }
                Self(lanes)
            }

            /// `|x|` in every lane.
            #[inline(always)]
            pub fn abs(self) -> Self {
                self.map(<$t>::abs)
            }

            /// Lane-wise minimum; a NaN lane takes the other operand's value (as
            /// `f32::min`).
            #[inline(always)]
            pub fn min(self, other: Self) -> Self {
                self.zip(other, <$t>::min)
            }

            /// Lane-wise maximum; a NaN lane takes the other operand's value (as
            /// `f32::max`).
            #[inline(always)]
            pub fn max(self, other: Self) -> Self {
                self.zip(other, <$t>::max)
            }

            /// The square root of every lane.
            #[inline(always)]
            pub fn sqrt(self) -> Self {
                self.map(<$t>::sqrt)
            }

            /// `self * factor + addend`, rounded twice (not fused), so it gives the same
            /// bits on every target.
            #[inline(always)]
            pub fn mul_add(self, factor: Self, addend: Self) -> Self {
                self * factor + addend
            }

            /// The sum of the lanes, pairwise (lane 0 + lane 1, lane 2 + lane 3, then
            /// those sums, and so on).
            #[inline(always)]
            pub fn reduce_add(self) -> $t {
                #[inline(always)]
                fn pairwise(lanes: &[$t]) -> $t {
                    match lanes {
                        [one] => *one,
                        _ => {
                            let (low, high) = lanes.split_at(lanes.len() / 2);
                            pairwise(low) + pairwise(high)
                        }
                    }
                }
                pairwise(&self.0)
            }

            /// The largest lane (NaN lanes are ignored unless all are NaN).
            #[inline(always)]
            pub fn reduce_max(self) -> $t {
                self.0.into_iter().fold(<$t>::NEG_INFINITY, <$t>::max)
            }

            /// The smallest lane (NaN lanes are ignored unless all are NaN).
            #[inline(always)]
            pub fn reduce_min(self) -> $t {
                self.0.into_iter().fold(<$t>::INFINITY, <$t>::min)
            }
        }

        impl From<[$t; $n]> for $name {
            #[inline(always)]
            fn from(lanes: [$t; $n]) -> Self {
                Self(lanes)
            }
        }

        impl From<$name> for [$t; $n] {
            #[inline(always)]
            fn from(lanes: $name) -> Self {
                lanes.0
            }
        }

        lanes!(@op $name, Add, add, AddAssign, add_assign, +);
        lanes!(@op $name, Sub, sub, SubAssign, sub_assign, -);
        lanes!(@op $name, Mul, mul, MulAssign, mul_assign, *);
        lanes!(@op $name, Div, div, DivAssign, div_assign, /);

        impl Neg for $name {
            type Output = Self;
            #[inline(always)]
            fn neg(self) -> Self {
                self.map(|x| -x)
            }
        }
    };
    (@op $name:ident, $trait:ident, $method:ident, $assign:ident, $assign_method:ident, $op:tt) => {
        impl $trait for $name {
            type Output = Self;
            #[inline(always)]
            fn $method(self, other: Self) -> Self {
                self.zip(other, |a, b| a $op b)
            }
        }

        impl $assign for $name {
            #[inline(always)]
            fn $assign_method(&mut self, other: Self) {
                for (lane, other) in self.0.iter_mut().zip(other.0) {
                    *lane = *lane $op other;
                }
            }
        }
    };
}

lanes!(
    /// Four `f32` lanes (one SSE / NEON / `simd128` register).
    F32x4, f32, 4, 16
);
lanes!(
    /// Eight `f32` lanes (one AVX register, two SSE / NEON ones).
    F32x8, f32, 8, 32
);
lanes!(
    /// Two `f64` lanes.
    F64x2, f64, 2, 16
);
lanes!(
    /// Four `f64` lanes.
    F64x4, f64, 4, 32
);

/// `a · b` over the shorter length, in sixteen partial sums (so the order of the sums is
/// the same on every target). The FIR filter and the oversampler's half-band stages run on
/// it.
#[inline]
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        // Short products aren't worth the check.
        if a.len().min(b.len()) >= 32 && std::is_x86_feature_detected!("avx") {
            // SAFETY: the CPU has AVX (checked above), the only requirement of
            // `dot_avx`'s `target_feature`.
            return unsafe { dot_avx(a, b) };
        }
    }
    dot_lanes(a, b)
}

/// [`dot_lanes`] compiled with AVX: the sixteen sums in two registers instead of four. The
/// arithmetic is the same, so the result is bit-identical.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
fn dot_avx(a: &[f32], b: &[f32]) -> f32 {
    dot_lanes(a, b)
}

/// Sixteen partial sums: four NEON or SSE accumulators, so the loop isn't bound by the
/// latency of one add chain (eight sums in two accumulators run at about half the speed
/// from 128 taps up). Multiplies and adds stay separate (no fused multiply-add), so every
/// target rounds alike. A remaining run of eight goes into the first eight sums; anything
/// shorter is added one value at a time.
#[inline(always)]
fn dot_lanes(a: &[f32], b: &[f32]) -> f32 {
    let len = a.len().min(b.len());
    let (a, b) = (&a[..len], &b[..len]);
    let mut sums = [0.0_f32; 16];
    let mut chunks_a = a.chunks_exact(16);
    let mut chunks_b = b.chunks_exact(16);
    for (x, y) in (&mut chunks_a).zip(&mut chunks_b) {
        for ((sum, x), y) in sums.iter_mut().zip(x).zip(y) {
            *sum += x * y;
        }
    }
    let (mut a, mut b) = (chunks_a.remainder(), chunks_b.remainder());
    if a.len() >= 8 {
        for ((sum, x), y) in sums.iter_mut().zip(&a[..8]).zip(&b[..8]) {
            *sum += x * y;
        }
        (a, b) = (&a[8..], &b[8..]);
    }
    let mut tail = 0.0;
    for (x, y) in a.iter().zip(b) {
        tail += x * y;
    }
    sum16(sums) + tail
}

/// The sixteen partial sums of the dot products, added in a fixed order: halves folded
/// onto each other (8, then 4, 2, 1). A loop, because LLVM keeps the accumulators in
/// registers with it, while a pairwise expression makes it spill them in the main loop.
#[inline(always)]
fn sum16(mut s: [f32; 16]) -> f32 {
    let mut width = 16;
    while width > 1 {
        width /= 2;
        for index in 0..width {
            s[index] += s[index + width];
        }
    }
    s[0]
}

/// Eight values from a `chunks_exact(8)` chunk, loaded in one go.
#[inline(always)]
fn load8(values: &[f32]) -> F32x8 {
    let mut lanes = [0.0; 8];
    lanes.copy_from_slice(&values[..8]);
    F32x8(lanes)
}

/// [`dot`] for a length known when compiling: the loop unrolls completely, for short
/// fixed filters such as the oversampler's half-band branches. The same partial sums in
/// the same order, so it gives exactly [`dot`]'s result.
#[inline(always)]
pub fn dot_fixed<const N: usize>(a: &[f32; N], b: &[f32; N]) -> f32 {
    dot_prefix(a, b)
}

/// [`dot_fixed`] against the first `N` values of `b`.
///
/// # Panics
///
/// If `b` holds fewer than `N` values (a caller's invariant).
#[inline(always)]
pub(crate) fn dot_prefix<const N: usize>(a: &[f32; N], b: &[f32]) -> f32 {
    dot_lanes(a, &b[..N])
}

/// The largest absolute sample (0 for an empty slice; NaN samples are ignored).
#[inline]
pub fn peak(samples: &[f32]) -> f32 {
    let mut chunks = samples.chunks_exact(8);
    let mut peaks = F32x8::ZERO;
    for chunk in &mut chunks {
        peaks = load8(chunk).abs().max(peaks);
    }
    chunks
        .remainder()
        .iter()
        .fold(peaks.reduce_max(), |peak, s| peak.max(s.abs()))
}

/// The smallest and largest sample, NaN ignored; `(+inf, -inf)` for an empty slice or
/// one of only NaN.
#[inline]
pub fn min_max(samples: &[f32]) -> (f32, f32) {
    let mut chunks = samples.chunks_exact(8);
    let mut low = F32x8::splat(f32::INFINITY);
    let mut high = F32x8::splat(f32::NEG_INFINITY);
    for chunk in &mut chunks {
        let lanes = load8(chunk);
        low = lanes.min(low);
        high = lanes.max(high);
    }
    chunks
        .remainder()
        .iter()
        .fold((low.reduce_min(), high.reduce_max()), |(low, high), &s| {
            (low.min(s), high.max(s))
        })
}

/// `Σ x²`, accumulated in `f64` in four lanes (long blocks stay accurate).
#[inline]
pub fn sum_of_squares(samples: &[f32]) -> f64 {
    let mut chunks = samples.chunks_exact(4);
    let mut sums = F64x4::ZERO;
    for chunk in &mut chunks {
        let x = F64x4([
            f64::from(chunk[0]),
            f64::from(chunk[1]),
            f64::from(chunk[2]),
            f64::from(chunk[3]),
        ]);
        sums += x * x;
    }
    sums.reduce_add()
        + chunks
            .remainder()
            .iter()
            .map(|&s| f64::from(s) * f64::from(s))
            .sum::<f64>()
}

/// Frame `frame` of up to four channels as one register, lane `c` from `channels[c]`:
/// channels past four are ignored, missing channels and frames past a channel's end read
/// as zero. `[audio-thread]`
#[inline]
pub fn load_frame<C: AsRef<[f32]>>(channels: &[C], frame: usize) -> F32x4 {
    let mut lanes = [0.0; 4];
    for (lane, channel) in lanes.iter_mut().zip(channels) {
        *lane = channel.as_ref().get(frame).copied().unwrap_or(0.0);
    }
    F32x4(lanes)
}

/// Writes `lanes` back to frame `frame` of up to four channels; lanes without a channel,
/// or past its end, are dropped. `[audio-thread]`
#[inline]
pub fn store_frame<C: AsMut<[f32]>>(lanes: F32x4, channels: &mut [C], frame: usize) {
    for (lane, channel) in lanes.0.into_iter().zip(channels) {
        if let Some(sample) = channel.as_mut().get_mut(frame) {
            *sample = lane;
        }
    }
}

/// Runs `f` on every frame of up to four channels as one register and writes the
/// result back (as many frames as the shortest channel holds): a per-sample process
/// written once for all channels. `[audio-thread]`
#[inline]
pub fn process_frames<C: AsMut<[f32]>>(channels: &mut [C], mut f: impl FnMut(F32x4) -> F32x4) {
    let count = channels.len().min(4);
    let channels = &mut channels[..count];
    let frames = channels
        .iter_mut()
        .map(|channel| channel.as_mut().len())
        .min()
        .unwrap_or(0);
    for frame in 0..frames {
        let mut lanes = [0.0; 4];
        for (lane, channel) in lanes.iter_mut().zip(channels.iter_mut()) {
            *lane = channel.as_mut()[frame];
        }
        let out = f(F32x4(lanes));
        for (lane, channel) in out.0.into_iter().zip(channels.iter_mut()) {
            channel.as_mut()[frame] = lane;
        }
    }
}

/// One-lane-at-a-time versions of the reductions above, with the same order of
/// operations: the reference the SIMD paths are tested against, and a baseline for the
/// benchmarks in `benches/dsp.rs`.
pub mod scalar {
    /// [`super::dot`] one multiply at a time, with the same sixteen partial sums.
    pub fn dot(a: &[f32], b: &[f32]) -> f32 {
        let len = a.len().min(b.len());
        let mut sums = [0.0_f32; 16];
        let whole = len / 16 * 16;
        for i in 0..whole {
            sums[i % 16] += a[i] * b[i];
        }
        let mut done = whole;
        if len - whole >= 8 {
            for i in whole..whole + 8 {
                sums[i - whole] += a[i] * b[i];
            }
            done += 8;
        }
        let mut tail = 0.0;
        for i in done..len {
            tail += a[i] * b[i];
        }
        super::sum16(sums) + tail
    }

    /// The largest absolute sample, one at a time.
    pub fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0_f32, |peak, s| peak.max(s.abs()))
    }

    /// The smallest and largest sample, one at a time.
    pub fn min_max(samples: &[f32]) -> (f32, f32) {
        samples
            .iter()
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(low, high), &s| {
                (low.min(s), high.max(s))
            })
    }

    /// `Σ x²` in `f64`, one sample at a time.
    pub fn sum_of_squares(samples: &[f32]) -> f64 {
        samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum()
    }
}

/// A biquad (transposed direct form II, `f32`) running four channels at once, one per
/// lane, each with its own coefficients.
///
/// For surround, ambisonic or multi-band processing where four copies of a filter run
/// side by side. Coefficients come from [`crate::Biquad`]'s designs
/// ([`Biquad4::set_lane`]) or are set directly.
///
/// Single precision, unlike [`crate::Biquad`] (which keeps `f64` state for very low
/// cutoffs at high rates): fine for ordinary audio filters, not for a 10 Hz high-pass
/// at 192 kHz.
#[derive(Debug, Clone, Copy)]
pub struct Biquad4 {
    b0: F32x4,
    b1: F32x4,
    b2: F32x4,
    a1: F32x4,
    a2: F32x4,
    z1: F32x4,
    z2: F32x4,
}

impl Default for Biquad4 {
    fn default() -> Self {
        Self {
            b0: F32x4::splat(1.0),
            b1: F32x4::ZERO,
            b2: F32x4::ZERO,
            a1: F32x4::ZERO,
            a2: F32x4::ZERO,
            z1: F32x4::ZERO,
            z2: F32x4::ZERO,
        }
    }
}

impl Biquad4 {
    /// Every lane passes its input unchanged.
    pub fn new() -> Self {
        Self::default()
    }

    /// Every lane with `filter`'s coefficients.
    pub fn splat(filter: &crate::Biquad) -> Self {
        let mut lanes = Self::default();
        for lane in 0..4 {
            lanes.set_lane(lane, filter);
        }
        lanes
    }

    /// Lane `lane` (0..4; others are ignored) takes `filter`'s coefficients; its state
    /// is kept, so it can change while running.
    pub fn set_lane(&mut self, lane: usize, filter: &crate::Biquad) {
        let (b0, b1, b2, a1, a2) = filter.coefficients();
        self.set_lane_coefficients(lane, [b0, b1, b2, a1, a2].map(|c| c as f32));
    }

    /// Lane `lane` takes normalised coefficients `[b0, b1, b2, a1, a2]` (a0 = 1).
    pub fn set_lane_coefficients(&mut self, lane: usize, coefficients: [f32; 5]) {
        if lane >= 4 {
            return;
        }
        let [b0, b1, b2, a1, a2] = coefficients;
        self.b0.0[lane] = b0;
        self.b1.0[lane] = b1;
        self.b2.0[lane] = b2;
        self.a1.0[lane] = a1;
        self.a2.0[lane] = a2;
    }

    /// One sample per lane. `[audio-thread]`
    #[inline(always)]
    pub fn process_sample(&mut self, x: F32x4) -> F32x4 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    /// Filters up to four channels in place, lane `c` on `channels[c]` (as many frames
    /// as the shortest holds; lanes without a channel run on silence). Snaps tiny state
    /// to zero at the end, as [`crate::Biquad::process_block`] does. `[audio-thread]`
    pub fn process_channels<C: AsMut<[f32]>>(&mut self, channels: &mut [C]) {
        let count = channels.len().min(4);
        let channels = &mut channels[..count];
        let frames = channels
            .iter_mut()
            .map(|channel| channel.as_mut().len())
            .min()
            .unwrap_or(0);
        match channels {
            [a, b, c, d] => {
                let (a, b, c, d) = (a.as_mut(), b.as_mut(), c.as_mut(), d.as_mut());
                for i in 0..frames {
                    let y = self.process_sample(F32x4([a[i], b[i], c[i], d[i]]));
                    [a[i], b[i], c[i], d[i]] = y.0;
                }
            }
            _ => {
                for i in 0..frames {
                    let mut x = F32x4::ZERO;
                    for (lane, channel) in x.0.iter_mut().zip(channels.iter_mut()) {
                        *lane = channel.as_mut()[i];
                    }
                    let y = self.process_sample(x);
                    for (lane, channel) in y.0.iter().zip(channels.iter_mut()) {
                        channel.as_mut()[i] = *lane;
                    }
                }
            }
        }
        self.snap_to_zero();
    }

    /// Filters interleaved four-channel frames in place (`frames.len()` a multiple of 4;
    /// a trailing partial frame is left alone). `[audio-thread]`
    pub fn process_interleaved(&mut self, frames: &mut [f32]) {
        for frame in frames.chunks_exact_mut(4) {
            let y = self.process_sample(F32x4::from_slice(frame));
            y.write_to_slice(frame);
        }
        self.snap_to_zero();
    }

    /// Sets tiny (or NaN) state to zero, at the floor every `f32` filter state uses.
    pub fn snap_to_zero(&mut self) {
        for state in [&mut self.z1, &mut self.z2] {
            for value in &mut state.0 {
                *value = crate::limits::snap(*value);
            }
        }
    }

    /// Clears every lane's filter memory; the coefficients stay.
    pub fn reset(&mut self) {
        self.z1 = F32x4::ZERO;
        self.z2 = F32x4::ZERO;
    }
}

/// A state-variable filter ([`crate::Svf`], TPT) running four channels at once, one per
/// lane, each with its own cutoff and Q: the same arithmetic as `Svf`, so every lane
/// gives exactly what a scalar `Svf` with the same settings gives. Safe to modulate per
/// sample like `Svf` (setting a lane is one `tan`). Until a lane is set, `default()`'s low
/// and band outputs are silent.
#[derive(Debug, Clone, Copy, Default)]
pub struct Svf4 {
    k: F32x4,
    a1: F32x4,
    a2: F32x4,
    a3: F32x4,
    ic1: F32x4,
    ic2: F32x4,
}

impl Svf4 {
    /// Every lane at `cutoff` and `q` (see [`crate::Svf::set`]). An unusable sample rate
    /// (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(cutoff: f32, q: f32, sample_rate: f64) -> Self {
        let mut filter = Self::default();
        filter.set(
            cutoff,
            q,
            crate::limits::usable_rate_or_default(sample_rate),
        );
        filter
    }

    /// Every lane to `cutoff` and `q`; the state is kept.
    pub fn set(&mut self, cutoff: f32, q: f32, sample_rate: f64) {
        for lane in 0..4 {
            self.set_lane(lane, cutoff, q, sample_rate);
        }
    }

    /// Lane `lane` (0..4; others are ignored) to `cutoff` and `q`; its state is kept. An
    /// unusable sample rate leaves the lane as it was.
    pub fn set_lane(&mut self, lane: usize, cutoff: f32, q: f32, sample_rate: f64) {
        if lane >= 4 || !crate::limits::is_usable_rate(sample_rate) {
            return;
        }
        let [_, k, a1, a2, a3] = crate::Svf::new(cutoff, q, sample_rate).coefficients();
        self.k.0[lane] = k;
        self.a1.0[lane] = a1;
        self.a2.0[lane] = a2;
        self.a3.0[lane] = a3;
    }

    /// Every output at once, per lane: (low, band, high). `[audio-thread]`
    #[inline(always)]
    pub fn tick(&mut self, x: F32x4) -> (F32x4, F32x4, F32x4) {
        let two = F32x4::splat(2.0);
        let v3 = x - self.ic2;
        let v1 = self.a1 * self.ic1 + self.a2 * v3;
        let v2 = self.ic2 + self.a2 * self.ic1 + self.a3 * v3;
        self.ic1 = two * v1 - self.ic1;
        self.ic2 = two * v2 - self.ic2;
        let high = x - self.k * v1 - v2;
        (v2, v1, high)
    }

    /// One output (as [`crate::Svf::process_sample`]) per lane. `[audio-thread]`
    #[inline(always)]
    pub fn process_sample(&mut self, x: F32x4, mode: crate::SvfMode) -> F32x4 {
        use crate::SvfMode;
        let (low, band, high) = self.tick(x);
        match mode {
            SvfMode::LowPass => low,
            SvfMode::BandPass => band,
            SvfMode::HighPass => high,
            SvfMode::Notch => low + high,
            SvfMode::Peak => low - high,
            SvfMode::AllPass => low + high - self.k * band,
        }
    }

    /// Filters up to four channels in place, lane `c` on `channels[c]` (as many frames as
    /// the shortest holds; lanes without a channel run on silence), then snaps tiny
    /// state to zero. `[audio-thread]`
    pub fn process_channels<C: AsMut<[f32]>>(&mut self, channels: &mut [C], mode: crate::SvfMode) {
        process_frames(channels, |x| self.process_sample(x, mode));
        self.snap_to_zero();
    }

    /// Sets tiny (or NaN) state to zero, as [`crate::Svf::snap_to_zero`].
    pub fn snap_to_zero(&mut self) {
        for state in [&mut self.ic1, &mut self.ic2] {
            for value in &mut state.0 {
                *value = crate::limits::snap(*value);
            }
        }
    }

    /// Clears every lane's filter memory; the settings stay.
    pub fn reset(&mut self) {
        self.ic1 = F32x4::ZERO;
        self.ic2 = F32x4::ZERO;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Biquad, BiquadKind};

    /// Deterministic noise with a few large values, signed zeros and exact repeats.
    fn noise(len: usize, seed: u32) -> Vec<f32> {
        let mut state = seed.wrapping_mul(2_654_435_761).max(1);
        (0..len)
            .map(|n| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let x = (state as f32 / u32::MAX as f32) * 2.0 - 1.0;
                if n % 97 == 0 { x * 40.0 } else { x }
            })
            .collect()
    }

    #[test]
    fn four_channel_filters_snap_state_at_the_floor_every_f32_filter_uses() {
        let design = Biquad::new(BiquadKind::LowPass, 1_000.0, 0.7, 48_000.0);
        let mut biquads = Biquad4::splat(&design);
        let mut svfs = Svf4::new(1_000.0, 0.7, 48_000.0);
        // A click under the floor leaves state under the floor: gone at the block's end.
        let mut quiet = [[1e-10_f32, 0.0, 0.0, 0.0]; 4];
        biquads.process_channels(&mut quiet);
        assert_eq!((biquads.z1, biquads.z2), (F32x4::ZERO, F32x4::ZERO));
        let mut quiet = [[1e-10_f32, 0.0, 0.0, 0.0]; 4];
        svfs.process_channels(&mut quiet, crate::SvfMode::LowPass);
        assert_eq!((svfs.ic1, svfs.ic2), (F32x4::ZERO, F32x4::ZERO));
        // Audible state is kept.
        let mut loud = [[1e-3_f32, 0.0, 0.0, 0.0]; 4];
        biquads.process_channels(&mut loud);
        assert!(biquads.z1.0.iter().all(|z| z.abs() > 1e-8));
    }

    #[test]
    fn lane_arithmetic_is_element_wise() {
        let a = F32x4([1.0, -2.0, 3.0, f32::NAN]);
        let b = F32x4::splat(2.0);
        assert_eq!((a + b).0[..3], [3.0, 0.0, 5.0]);
        assert_eq!((a - b).0[..3], [-1.0, -4.0, 1.0]);
        assert_eq!((a * b).0[..3], [2.0, -4.0, 6.0]);
        assert_eq!((a / b).0[..3], [0.5, -1.0, 1.5]);
        assert_eq!((-a).0[..3], [-1.0, 2.0, -3.0]);
        assert_eq!(a.abs().0[..3], [1.0, 2.0, 3.0]);
        // NaN lanes take the other operand, as f32::min/max do.
        assert_eq!(a.max(b).0, [2.0, 2.0, 3.0, 2.0]);
        assert_eq!(a.min(b).0, [1.0, -2.0, 2.0, 2.0]);
        assert_eq!(F32x4([1.0, 2.0, 3.0, 4.0]).reduce_add(), 10.0);
        assert_eq!(a.reduce_max(), 3.0);
        assert_eq!(a.reduce_min(), -2.0);
        assert_eq!(F32x4([4.0, 9.0, 16.0, 0.0]).sqrt().0, [2.0, 3.0, 4.0, 0.0]);
        assert_eq!(b.mul_add(b, b).0, [6.0; 4]);
        let mut c = F64x2([1.0, 2.0]);
        c += F64x2::splat(1.0);
        c *= F64x2::splat(3.0);
        c -= F64x2::splat(1.0);
        c /= F64x2::splat(2.0);
        assert_eq!(c.0, [2.5, 4.0]);
        assert_eq!(F64x4::from_slice(&[1.0, 2.0]).0, [1.0, 2.0, 0.0, 0.0]);
        let mut out = [0.0; 3];
        F32x8::splat(7.0).write_to_slice(&mut out);
        assert_eq!(out, [7.0; 3]);
        assert_eq!(<[f32; 4]>::from(F32x4::from([1.0; 4])), [1.0; 4]);
        assert_eq!(core::mem::align_of::<F32x8>(), 32);
    }

    #[test]
    fn simd_reductions_agree_with_the_scalar_ones() {
        // Every length around the lane boundaries, then long blocks.
        for len in (0..40).chain([255, 256, 257, 4_099]) {
            let a = noise(len, len as u32 + 1);
            let b = noise(len, len as u32 + 1_000);
            assert_eq!(
                dot(&a, &b).to_bits(),
                scalar::dot(&a, &b).to_bits(),
                "dot, {len}"
            );
            assert_eq!(dot_lanes(&a, &b).to_bits(), scalar::dot(&a, &b).to_bits());
            assert_eq!(peak(&a), scalar::peak(&a), "peak, {len}");
            assert_eq!(min_max(&a), scalar::min_max(&a), "min_max, {len}");
            let (fast, slow) = (sum_of_squares(&a), scalar::sum_of_squares(&a));
            assert!(
                (fast - slow).abs() <= 1e-12 * slow.max(1.0),
                "sum of squares, {len}: {fast} vs {slow}"
            );
        }
        // Different lengths: the shorter one counts.
        assert_eq!(dot(&[1.0, 2.0, 3.0], &[4.0, 5.0]), 14.0);
        // NaN and infinity.
        let mut odd = noise(37, 9);
        odd[3] = f32::NAN;
        odd[20] = f32::NAN;
        assert_eq!(peak(&odd), scalar::peak(&odd));
        assert_eq!(min_max(&odd), scalar::min_max(&odd));
        odd[30] = f32::NEG_INFINITY;
        assert_eq!(peak(&odd), f32::INFINITY);
        assert_eq!(min_max(&odd).0, f32::NEG_INFINITY);
        assert_eq!(peak(&[f32::NAN; 9]), 0.0);
        assert_eq!(min_max(&[]), (f32::INFINITY, f32::NEG_INFINITY));
    }

    #[test]
    fn frames_load_store_and_process_across_channels() {
        let mut channels = [
            vec![1.0_f32, 2.0, 3.0],
            vec![10.0, 20.0, 30.0],
            vec![100.0, 200.0],
        ];
        assert_eq!(load_frame(&channels, 1).0, [2.0, 20.0, 200.0, 0.0]);
        assert_eq!(load_frame(&channels, 2).0, [3.0, 30.0, 0.0, 0.0]);
        store_frame(F32x4([-1.0, -2.0, -3.0, -4.0]), &mut channels, 2);
        assert_eq!(
            (channels[0][2], channels[1][2], channels[2].len()),
            (-1.0, -2.0, 2)
        );
        process_frames(&mut channels, |x| x * F32x4::splat(2.0));
        assert_eq!(channels[0], [2.0, 4.0, -1.0]);
        assert_eq!(channels[2], [200.0, 400.0]);
        let mut five = vec![vec![1.0_f32; 4]; 5];
        process_frames(&mut five, |x| x + F32x4::splat(1.0));
        assert_eq!(five[3], [2.0; 4]);
        assert_eq!(five[4], [1.0; 4]);
    }

    #[test]
    fn four_lane_svfs_match_four_scalar_ones_bit_for_bit() {
        use crate::{Svf, SvfMode};
        let rate = 48_000.0;
        let settings = [(500.0, 0.707), (2_000.0, 4.0), (8_000.0, 0.5), (120.0, 1.2)];
        for mode in [
            SvfMode::LowPass,
            SvfMode::BandPass,
            SvfMode::HighPass,
            SvfMode::Notch,
            SvfMode::Peak,
            SvfMode::AllPass,
        ] {
            let mut lanes = Svf4::new(1_000.0, 0.7, rate);
            let mut scalars = settings.map(|(cutoff, q)| Svf::new(cutoff, q, rate));
            for (lane, (cutoff, q)) in settings.iter().enumerate() {
                lanes.set_lane(lane, *cutoff, *q, rate);
            }
            let mut channels: Vec<Vec<f32>> = (0..4).map(|c| noise(1_000, c + 40)).collect();
            let mut expected = channels.clone();
            // Uneven blocks, modulating lane 1's cutoff between them.
            let mut start = 0;
            for (step, size) in [1, 300, 99, 600].into_iter().enumerate() {
                let cutoff = 1_000.0 + 500.0 * step as f32;
                lanes.set_lane(1, cutoff, 4.0, rate);
                scalars[1].set(cutoff, 4.0, rate);
                let mut block: Vec<&mut [f32]> = channels
                    .iter_mut()
                    .map(|c| &mut c[start..start + size])
                    .collect();
                lanes.process_channels(&mut block, mode);
                for (scalar, channel) in scalars.iter_mut().zip(expected.iter_mut()) {
                    scalar.process_block(&mut channel[start..start + size], mode);
                }
                start += size;
            }
            for c in 0..4 {
                for (n, (a, b)) in channels[c].iter().zip(&expected[c]).enumerate() {
                    assert_eq!(a.to_bits(), b.to_bits(), "{mode:?} lane {c} frame {n}");
                }
            }
        }
        // set() reaches every lane; bad rates and lanes are ignored; NaN state clears.
        let mut lanes = Svf4::default();
        lanes.set(1_000.0, 0.7, 48_000.0);
        lanes.set_lane(7, 100.0, 1.0, 48_000.0);
        lanes.set_lane(0, 100.0, 1.0, f64::NAN);
        let (low, ..) = lanes.tick(F32x4::splat(1.0));
        assert!(low.0.iter().all(|&x| x == low.0[0]));
        lanes.process_channels(&mut [[f32::NAN; 4]], SvfMode::LowPass);
        let mut after = [[0.5_f32; 8]];
        lanes.process_channels(&mut after, SvfMode::LowPass);
        assert!(after[0].iter().all(|x| x.is_finite()));
        lanes.reset();
    }

    /// The same filter one channel at a time in f32, written as `Biquad4::process_sample` is.
    fn scalar_biquad(coefficients: [f32; 5], input: &[f32]) -> Vec<f32> {
        let [b0, b1, b2, a1, a2] = coefficients;
        let (mut z1, mut z2) = (0.0_f32, 0.0_f32);
        input
            .iter()
            .map(|&x| {
                let y = b0 * x + z1;
                z1 = b1 * x - a1 * y + z2;
                z2 = b2 * x - a2 * y;
                y
            })
            .collect()
    }

    #[test]
    fn four_lane_biquads_match_four_scalar_ones() {
        let rate = 48_000.0;
        let designs = [
            Biquad::new(BiquadKind::LowPass, 1_000.0, 0.707, rate),
            Biquad::new(BiquadKind::HighPass, 200.0, 1.5, rate),
            Biquad::new(BiquadKind::Peak { gain_db: 6.0 }, 3_000.0, 2.0, rate),
            Biquad::new(BiquadKind::LowShelf { gain_db: -4.0 }, 150.0, 0.7, rate),
        ];
        let mut lanes = Biquad4::new();
        for (lane, design) in designs.iter().enumerate() {
            lanes.set_lane(lane, design);
        }
        let inputs: Vec<Vec<f32>> = (0..4).map(|c| noise(2_000, c + 3)).collect();
        let mut planar = inputs.clone();
        // Uneven blocks.
        let mut start = 0;
        for size in [1, 64, 500, 3, 1_432] {
            let mut block: Vec<&mut [f32]> = planar
                .iter_mut()
                .map(|channel| &mut channel[start..start + size])
                .collect();
            lanes.process_channels(&mut block);
            start += size;
        }
        for (c, design) in designs.iter().enumerate() {
            let (b0, b1, b2, a1, a2) = design.coefficients();
            let expected = scalar_biquad([b0, b1, b2, a1, a2].map(|x| x as f32), &inputs[c]);
            // Bit for bit until the state is first snapped, then within rounding.
            assert_eq!(planar[c][0].to_bits(), expected[0].to_bits());
            let worst = planar[c]
                .iter()
                .zip(&expected)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f32::max);
            assert!(worst < 1e-5, "lane {c}: {worst}");
            // And close to the f64 Biquad it was designed from.
            let mut reference = *design;
            let mut f64_out = inputs[c].clone();
            reference.process_block(&mut f64_out);
            let worst = planar[c]
                .iter()
                .zip(&f64_out)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f32::max);
            assert!(worst < 1e-3, "lane {c} vs f64: {worst}");
        }
        // Interleaved frames give what planar ones do.
        let mut interleaved: Vec<f32> = (0..2_000)
            .flat_map(|n| [inputs[0][n], inputs[1][n], inputs[2][n], inputs[3][n]])
            .collect();
        let mut fresh = Biquad4::new();
        for (lane, design) in designs.iter().enumerate() {
            fresh.set_lane(lane, design);
        }
        let mut planar_once = inputs.clone();
        let mut lanes_once = fresh;
        lanes_once.process_channels(&mut planar_once);
        fresh.process_interleaved(&mut interleaved);
        for n in 0..2_000 {
            for c in 0..4 {
                assert_eq!(interleaved[4 * n + c], planar_once[c][n]);
            }
        }
        // Fewer than four channels: the others run on silence.
        let mut two = Biquad4::splat(&designs[0]);
        let mut pair = [inputs[0].clone(), inputs[1].clone()];
        two.process_channels(&mut pair);
        let expected = {
            let (b0, b1, b2, a1, a2) = designs[0].coefficients();
            scalar_biquad([b0, b1, b2, a1, a2].map(|x| x as f32), &inputs[1])
        };
        assert!((pair[1][1_999] - expected[1_999]).abs() < 1e-5);
        // NaN state is cleared at the end of a block; reset clears it all.
        let mut broken = Biquad4::splat(&designs[0]);
        broken.process_channels(&mut [[f32::NAN; 4]]);
        let mut after = [[0.25_f32; 8]];
        broken.process_channels(&mut after);
        assert!(after[0].iter().all(|x| x.is_finite()));
        broken.reset();
        broken.set_lane(9, &designs[0]);
    }
}
