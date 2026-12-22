//! Filters. [`Biquad`] for static EQ shapes (RBJ cookbook), [`Svf`] for anything that is
//! modulated per sample (it stays stable and click-free when the cutoff moves),
//! [`OnePole`] for smoothing and tone controls, [`DcBlocker`] after nonlinear stages,
//! [`Ladder`] for Moog-style synth filters, [`LinkwitzRiley`] for multiband crossovers.

use std::f64::consts::{PI, TAU};

use crate::fft::Complex64;
use crate::limits::{
    BIQUAD_CUTOFF_CEILING, TPT_CUTOFF_CEILING, clamp_cutoff, is_usable_rate, snap, snap64,
    usable_rate_or_default,
};

mod tpt;
pub use tpt::FirstOrderTpt;

/// The RBJ cookbook shapes. Gains in dB for peaks and shelves.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum BiquadKind {
    /// Passes below the frequency, 12 dB per octave above it.
    LowPass,
    /// Passes above the frequency, 12 dB per octave below it.
    HighPass,
    /// Passes around the frequency (constant 0 dB peak gain); `q` sets the width.
    BandPass,
    /// Removes the frequency; `q` sets the width.
    Notch,
    /// Flat magnitude; the phase turns through 360° around the frequency.
    AllPass,
    /// A bell of `gain_db` at the frequency; `q` sets the width.
    Peak {
        /// Boost or cut in dB, limited to ±120.
        gain_db: f32,
    },
    /// Raises or lowers everything below the frequency by `gain_db`.
    LowShelf {
        /// Boost or cut in dB, limited to ±120.
        gain_db: f32,
    },
    /// Raises or lowers everything above the frequency by `gain_db`.
    HighShelf {
        /// Boost or cut in dB, limited to ±120.
        gain_db: f32,
    },
}

/// The first-order shapes [`Biquad::first_order`] builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FirstOrder {
    /// Passes below the cutoff, 6 dB per octave above it.
    LowPass,
    /// Passes above the cutoff, 6 dB per octave below it.
    HighPass,
    /// Flat magnitude; the phase turns through 180°, -90° at the cutoff.
    AllPass,
}

/// `z⁻¹ = e^(-jω)` at `frequency`: the unit delay's response, from which every digital
/// transfer function here is evaluated.
#[inline]
pub(crate) fn unit_delay(frequency: f32, sample_rate: f64) -> Complex64 {
    let w = TAU * f64::from(frequency) / sample_rate;
    Complex64::new(w.cos(), -w.sin())
}

/// The analog `s` (normalised to `ωc = 1` by `g = tan(π fc / fs)` afterwards) that the
/// prewarped bilinear transform maps `frequency` to: `j·tan(π f / fs)`. The TPT filters
/// (state-variable, first-order, ladder) are exactly the bilinear transforms of their
/// analog prototypes, so their responses are those prototypes evaluated at `s / g`.
#[inline]
pub(crate) fn bilinear_s(frequency: f32, sample_rate: f64) -> Complex64 {
    Complex64::new(0.0, (PI * f64::from(frequency) / sample_rate).tan())
}

/// `phase` wrapped into -π..π.
pub(crate) fn wrap_phase(phase: f64) -> f64 {
    let wrapped = (phase + PI).rem_euclid(TAU) - PI;
    if wrapped <= -PI {
        wrapped + TAU
    } else {
        wrapped
    }
}

/// A transposed direct form II biquad. Coefficients are recomputed by [`Biquad::set`];
/// for per-sample modulation prefer [`Svf`].
///
/// Coefficients and state are f64 (input and output stay f32): in f32, low cutoffs at
/// high sample rates lose the response (a 20 Hz low-pass at 192 kHz gets +1.2 dB of DC
/// gain; below about 8 Hz it goes silent). Processing costs the same.
#[derive(Debug, Clone, Copy)]
pub struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Default for Biquad {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Biquad {
    /// Passes the signal unchanged.
    pub const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
        z1: 0.0,
        z2: 0.0,
    };

    /// An unusable sample rate (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(kind: BiquadKind, frequency: f32, q: f32, sample_rate: f64) -> Self {
        let mut filter = Self::IDENTITY;
        filter.set(kind, frequency, q, usable_rate_or_default(sample_rate));
        filter
    }

    /// A biquad from normalised coefficients (`a0` = 1):
    /// `H(z) = (b0 + b1 z⁻¹ + b2 z⁻²) / (1 + a1 z⁻¹ + a2 z⁻²)`. For designs the RBJ
    /// shapes don't cover (see [`crate::design`]).
    pub fn from_coefficients(b0: f64, b1: f64, b2: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            ..Self::IDENTITY
        }
    }

    /// A first-order filter (bilinear, prewarped so `frequency` lands exactly): 6 dB per
    /// octave, -3 dB at `frequency` for the low- and high-pass; the all-pass shifts the
    /// phase by -90° there.
    pub fn first_order(kind: FirstOrder, frequency: f32, sample_rate: f64) -> Self {
        let sample_rate = usable_rate_or_default(sample_rate);
        let frequency = clamp_cutoff(frequency, sample_rate, BIQUAD_CUTOFF_CEILING);
        let k = (PI * frequency / sample_rate).tan();
        let a1 = (k - 1.0) / (k + 1.0);
        let (b0, b1) = match kind {
            FirstOrder::LowPass => (k / (k + 1.0), k / (k + 1.0)),
            FirstOrder::HighPass => (1.0 / (k + 1.0), -1.0 / (k + 1.0)),
            FirstOrder::AllPass => (a1, 1.0),
        };
        Self::from_coefficients(b0, b1, 0.0, a1, 0.0)
    }

    /// Replaces the coefficients (normalised, `a0` = 1) and keeps the state.
    pub fn set_coefficients(&mut self, b0: f64, b1: f64, b2: f64, a1: f64, a2: f64) {
        *self = Self {
            z1: self.z1,
            z2: self.z2,
            ..Self::from_coefficients(b0, b1, b2, a1, a2)
        };
    }

    /// `(b0, b1, b2, a1, a2)`, normalised so `a0` = 1.
    pub fn coefficients(&self) -> (f64, f64, f64, f64, f64) {
        (self.b0, self.b1, self.b2, self.a1, self.a2)
    }

    /// New coefficients; the state is kept so a parameter change doesn't click. An
    /// unusable sample rate, or a NaN or infinite shelf/peak gain, leaves the filter as
    /// it was; finite gains are limited to ±120 dB.
    pub fn set(&mut self, kind: BiquadKind, frequency: f32, q: f32, sample_rate: f64) {
        if !is_usable_rate(sample_rate) {
            return;
        }
        if let BiquadKind::Peak { gain_db }
        | BiquadKind::LowShelf { gain_db }
        | BiquadKind::HighShelf { gain_db } = kind
            && !gain_db.is_finite()
        {
            return;
        }
        let frequency = clamp_cutoff(frequency, sample_rate, BIQUAD_CUTOFF_CEILING);
        #[expect(
            clippy::manual_clamp,
            reason = "min then max reads a NaN `q` as the maximum; `clamp` would pass it on"
        )]
        let q = f64::from(q).min(100.0).max(1.0e-3);
        let w0 = TAU * frequency / sample_rate;
        let (sin, cos) = w0.sin_cos();
        // 1 - cos(w0), without the cancellation that ruins it for small w0.
        let one_minus_cos = 2.0 * (w0 * 0.5).sin().powi(2);
        let alpha = sin / (2.0 * q);
        let gain = |db: f32| 10.0_f64.powf(db.clamp(-120.0, 120.0) as f64 / 40.0);
        let (b0, b1, b2, a0, a1, a2) = match kind {
            BiquadKind::LowPass => {
                let b = one_minus_cos / 2.0;
                (b, one_minus_cos, b, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
            }
            BiquadKind::HighPass => {
                let b = (1.0 + cos) / 2.0;
                (b, -(1.0 + cos), b, 1.0 + alpha, -2.0 * cos, 1.0 - alpha)
            }
            BiquadKind::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            BiquadKind::Notch => (1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            BiquadKind::AllPass => (
                1.0 - alpha,
                -2.0 * cos,
                1.0 + alpha,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            BiquadKind::Peak { gain_db } => {
                let a = gain(gain_db);
                (
                    1.0 + alpha * a,
                    -2.0 * cos,
                    1.0 - alpha * a,
                    1.0 + alpha / a,
                    -2.0 * cos,
                    1.0 - alpha / a,
                )
            }
            BiquadKind::LowShelf { gain_db } => {
                let a = gain(gain_db);
                let root = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos + root),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                    a * ((a + 1.0) - (a - 1.0) * cos - root),
                    (a + 1.0) + (a - 1.0) * cos + root,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                    (a + 1.0) + (a - 1.0) * cos - root,
                )
            }
            BiquadKind::HighShelf { gain_db } => {
                let a = gain(gain_db);
                let root = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos + root),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                    a * ((a + 1.0) + (a - 1.0) * cos - root),
                    (a + 1.0) - (a - 1.0) * cos + root,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos),
                    (a + 1.0) - (a - 1.0) * cos - root,
                )
            }
        };
        self.b0 = b0 / a0;
        self.b1 = b1 / a0;
        self.b2 = b2 / a0;
        self.a1 = a1 / a0;
        self.a2 = a2 / a0;
    }

    /// One sample through the filter.
    #[inline]
    pub fn process_sample(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y as f32
    }

    /// In place; snaps tiny state to zero at the end.
    pub fn process_block(&mut self, samples: &mut [f32]) {
        for sample in samples {
            *sample = self.process_sample(*sample);
        }
        self.snap_to_zero();
    }

    /// Sets tiny (or NaN) state to zero; call once per block when running
    /// [`process_sample`](Self::process_sample) yourself.
    pub fn snap_to_zero(&mut self) {
        self.z1 = snap64(self.z1);
        self.z2 = snap64(self.z2);
    }

    /// Magnitude response at `frequency`, linear.
    pub fn magnitude(&self, frequency: f32, sample_rate: f64) -> f32 {
        self.response(frequency, sample_rate).norm() as f32
    }

    /// Phase response at `frequency`, in radians (-π..π).
    pub fn phase(&self, frequency: f32, sample_rate: f64) -> f32 {
        self.response(frequency, sample_rate).arg() as f32
    }

    /// The complex response `H(e^jω)` at `frequency`.
    pub fn response(&self, frequency: f32, sample_rate: f64) -> Complex64 {
        let z1 = unit_delay(frequency, sample_rate);
        let z2 = z1 * z1;
        (self.b0 + z1 * self.b1 + z2 * self.b2) / (1.0 + z1 * self.a1 + z2 * self.a2)
    }

    /// Clears the filter memory; the coefficients stay.
    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// Which output of the state-variable filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SvfMode {
    /// Passes below the cutoff, 12 dB per octave above it.
    LowPass,
    /// Passes around the cutoff, 6 dB per octave either side; peak gain `q`.
    BandPass,
    /// Passes above the cutoff, 12 dB per octave below it.
    HighPass,
    /// Removes the cutoff frequency.
    Notch,
    /// Low minus high: unity away from the cutoff, a resonant peak of 2`q` at it.
    Peak,
    /// Flat magnitude; the phase turns through 360° around the cutoff.
    AllPass,
}

/// Topology-preserving-transform state-variable filter (Simper/Zavalishin). Safe to
/// modulate every sample: [`Svf::set`] is cheap (one `tan`), and the structure stays stable
/// at any cutoff below Nyquist. `default()` has no coefficients: until [`Svf::set`] its
/// low and band outputs are silent.
#[derive(Debug, Clone, Copy, Default)]
pub struct Svf {
    g: f32,
    k: f32,
    a1: f32,
    a2: f32,
    a3: f32,
    ic1: f32,
    ic2: f32,
}

impl Svf {
    /// An unusable sample rate (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(cutoff: f32, q: f32, sample_rate: f64) -> Self {
        let mut filter = Self::default();
        filter.set(cutoff, q, usable_rate_or_default(sample_rate));
        filter
    }

    /// `q` 0.5 is no resonance, 0.707 Butterworth, higher rings. An unusable sample rate
    /// leaves the filter as it was.
    #[inline]
    pub fn set(&mut self, cutoff: f32, q: f32, sample_rate: f64) {
        if !is_usable_rate(sample_rate) {
            return;
        }
        let cutoff = clamp_cutoff(cutoff, sample_rate, TPT_CUTOFF_CEILING);
        self.g = (PI * cutoff / sample_rate).tan() as f32;
        self.k = 1.0 / q.max(0.05);
        self.a1 = 1.0 / (1.0 + self.g * (self.g + self.k));
        self.a2 = self.g * self.a1;
        self.a3 = self.g * self.a2;
    }

    /// `[g, k, a1, a2, a3]`, for [`crate::simd::Svf4`].
    pub(crate) fn coefficients(&self) -> [f32; 5] {
        [self.g, self.k, self.a1, self.a2, self.a3]
    }

    /// Every output at once: (low, band, high).
    #[inline]
    pub fn tick(&mut self, x: f32) -> (f32, f32, f32) {
        let v3 = x - self.ic2;
        let v1 = self.a1 * self.ic1 + self.a2 * v3;
        let v2 = self.ic2 + self.a2 * self.ic1 + self.a3 * v3;
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        let high = x - self.k * v1 - v2;
        (v2, v1, high)
    }

    /// One sample through the filter, taking output `mode`.
    #[inline]
    pub fn process_sample(&mut self, x: f32, mode: SvfMode) -> f32 {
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

    /// One output over a block in place; snaps tiny state to zero at the end.
    pub fn process_block(&mut self, samples: &mut [f32], mode: SvfMode) {
        for sample in samples.iter_mut() {
            *sample = self.process_sample(*sample, mode);
        }
        self.snap_to_zero();
    }

    /// Sets tiny (or NaN) state to zero; call once per block when running
    /// [`process_sample`](Self::process_sample) or [`tick`](Self::tick) yourself.
    pub fn snap_to_zero(&mut self) {
        self.ic1 = snap(self.ic1);
        self.ic2 = snap(self.ic2);
    }

    /// The complex response of output `mode` at `frequency` with the current settings
    /// (`.norm()` is the gain, `.arg()` the phase): the analog state-variable prototype
    /// at the prewarped frequency, which the TPT structure matches exactly. Low-pass is
    /// `1 / (s² + ks + 1)`, band-pass `s / (…)` (peak gain `q`), high-pass `s² / (…)`.
    pub fn response(&self, mode: SvfMode, frequency: f32, sample_rate: f64) -> Complex64 {
        let s = bilinear_s(frequency, sample_rate) / f64::from(self.g);
        let k = f64::from(self.k);
        let s2 = s * s;
        let numerator = match mode {
            SvfMode::LowPass => Complex64::new(1.0, 0.0),
            SvfMode::BandPass => s,
            SvfMode::HighPass => s2,
            SvfMode::Notch => s2 + 1.0,
            SvfMode::Peak => 1.0 - s2,
            SvfMode::AllPass => s2 - s * k + 1.0,
        };
        numerator / (s2 + s * k + 1.0)
    }

    /// Clears the filter memory; the settings stay.
    pub fn reset(&mut self) {
        self.ic1 = 0.0;
        self.ic2 = 0.0;
    }
}

/// One-pole low-pass (and its high-pass complement), 6 dB/octave. `default()` has no
/// coefficient: until [`OnePole::set`] the low-pass is silent.
#[derive(Debug, Clone, Copy, Default)]
pub struct OnePole {
    coefficient: f32,
    state: f32,
}

impl OnePole {
    /// An unusable sample rate (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(cutoff: f32, sample_rate: f64) -> Self {
        let mut filter = Self::default();
        filter.set(cutoff, usable_rate_or_default(sample_rate));
        filter
    }

    /// An unusable sample rate leaves the filter as it was.
    pub fn set(&mut self, cutoff: f32, sample_rate: f64) {
        if !is_usable_rate(sample_rate) {
            return;
        }
        self.coefficient = 1.0 - (-TAU * f64::from(cutoff.max(0.0)) / sample_rate).exp() as f32;
    }

    /// One sample through the low-pass.
    #[inline]
    pub fn low_pass(&mut self, x: f32) -> f32 {
        self.state += (x - self.state) * self.coefficient;
        self.state
    }

    /// One sample through the high-pass: the input minus the low-pass (they share the
    /// state, so call one or the other per sample).
    #[inline]
    pub fn high_pass(&mut self, x: f32) -> f32 {
        x - self.low_pass(x)
    }

    /// The complex response of [`low_pass`](Self::low_pass) at `frequency`:
    /// `c / (1 - (1 - c)·z⁻¹)`.
    pub fn low_pass_response(&self, frequency: f32, sample_rate: f64) -> Complex64 {
        let c = f64::from(self.coefficient);
        c / (1.0 - unit_delay(frequency, sample_rate) * (1.0 - c))
    }

    /// The complex response of [`high_pass`](Self::high_pass) at `frequency`: one minus
    /// the low-pass.
    pub fn high_pass_response(&self, frequency: f32, sample_rate: f64) -> Complex64 {
        1.0 - self.low_pass_response(frequency, sample_rate)
    }

    /// Sets a tiny (or NaN) state to zero; call once per block.
    pub fn snap_to_zero(&mut self) {
        self.state = snap(self.state);
    }

    /// Clears the filter memory; the cutoff stays.
    pub fn reset(&mut self) {
        self.state = 0.0;
    }
}

/// Removes DC (a high-pass near 10 Hz). Put one after saturation and asymmetric shaping.
#[derive(Debug, Clone, Copy)]
pub struct DcBlocker {
    r: f32,
    x1: f32,
    y1: f32,
}

impl DcBlocker {
    /// An unusable sample rate (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(sample_rate: f64) -> Self {
        let sample_rate = usable_rate_or_default(sample_rate);
        Self {
            // Kept inside 0..1: very low rates would otherwise make the pole unstable.
            r: (1.0 - TAU * 10.0 / sample_rate).clamp(0.0, 0.9999) as f32,
            x1: 0.0,
            y1: 0.0,
        }
    }

    /// One sample through the blocker.
    #[inline]
    pub fn process_sample(&mut self, x: f32) -> f32 {
        let y = x - self.x1 + self.r * self.y1;
        self.x1 = x;
        self.y1 = y;
        y
    }

    /// In place; snaps a tiny state to zero at the end.
    pub fn process_block(&mut self, samples: &mut [f32]) {
        for sample in samples {
            *sample = self.process_sample(*sample);
        }
        self.snap_to_zero();
    }

    /// Sets a tiny (or NaN) state to zero; call once per block when running
    /// [`process_sample`](Self::process_sample) yourself.
    pub fn snap_to_zero(&mut self) {
        self.x1 = snap(self.x1);
        self.y1 = snap(self.y1);
    }

    /// The complex response at `frequency`: `(1 - z⁻¹) / (1 - r·z⁻¹)`.
    pub fn response(&self, frequency: f32, sample_rate: f64) -> Complex64 {
        let z1 = unit_delay(frequency, sample_rate);
        (1.0 - z1) / (1.0 - z1 * f64::from(self.r))
    }

    /// Clears the filter memory.
    pub fn reset(&mut self) {
        self.x1 = 0.0;
        self.y1 = 0.0;
    }
}

/// Which response the [`Ladder`] gives: 12 or 24 dB/octave low-, high- or band-pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LadderMode {
    /// Low-pass, 12 dB per octave.
    LowPass12,
    /// Low-pass, 24 dB per octave: the classic ladder sound.
    LowPass24,
    /// High-pass, 12 dB per octave.
    HighPass12,
    /// High-pass, 24 dB per octave.
    HighPass24,
    /// Band-pass, 6 dB per octave either side.
    BandPass12,
    /// Band-pass, 12 dB per octave either side.
    BandPass24,
}

/// Moog-style ladder filter: four TPT one-poles in series with global feedback, solved
/// without a unit delay in the loop (zero-delay feedback), so it tracks the analog
/// response and stays stable when the cutoff moves every sample.
///
/// The feedback is softly saturated: resonance near 1 self-oscillates at the cutoff with a
/// bounded level instead of blowing up. Like the original, the passband drops as the
/// resonance rises. Other modes mix the stage outputs (Zavalishin).
#[derive(Debug, Clone, Copy)]
pub struct Ladder {
    /// One-pole gain `g / (1 + g)`, `g = tan(π fc / fs)`.
    big_g: f32,
    k: f32,
    drive: f32,
    state: [f32; 4],
    mode: LadderMode,
}

impl Ladder {
    /// An unusable sample rate (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(mode: LadderMode, cutoff: f32, resonance: f32, sample_rate: f64) -> Self {
        let mut filter = Self {
            big_g: 0.0,
            k: 0.0,
            drive: 0.0,
            state: [0.0; 4],
            mode,
        };
        filter.set_cutoff(cutoff, usable_rate_or_default(sample_rate));
        filter.set_resonance(resonance);
        filter
    }

    /// Which response comes out; the state carries over.
    pub fn set_mode(&mut self, mode: LadderMode) {
        self.mode = mode;
    }

    /// The response in use.
    pub fn mode(&self) -> LadderMode {
        self.mode
    }

    /// Cheap (one `tan`): call it every sample for envelopes and LFOs on the cutoff. An
    /// unusable sample rate leaves the cutoff as it was.
    #[inline]
    pub fn set_cutoff(&mut self, cutoff: f32, sample_rate: f64) {
        if !is_usable_rate(sample_rate) {
            return;
        }
        let cutoff = clamp_cutoff(cutoff, sample_rate, TPT_CUTOFF_CEILING);
        let g = (PI * cutoff / sample_rate).tan() as f32;
        self.big_g = g / (1.0 + g);
    }

    /// 0 (none) ..= 1; above about 0.95 the filter self-oscillates.
    #[inline]
    pub fn set_resonance(&mut self, resonance: f32) {
        self.k = 4.2 * crate::limits::clamp(resonance, 0.0, 1.0);
    }

    /// Input saturation: 0 is clean, 1 and up drives a tanh harder.
    pub fn set_drive(&mut self, drive: f32) {
        self.drive = drive.max(0.0);
    }

    /// One sample through the filter.
    #[inline]
    pub fn process_sample(&mut self, x: f32) -> f32 {
        let x = if self.drive > 0.0 {
            (x * self.drive).tanh() / self.drive
        } else {
            x
        };
        let g = self.big_g;
        let [s1, s2, s3, s4] = self.state;
        // Each stage is y = G·in + (1 - G)·s, so the chain is y4 = G⁴·u + Σ; solve the
        // loop u = x - k·y4 for this sample's y4.
        let sigma = (((g * s1 + s2) * g + s3) * g + s4) * (1.0 - g);
        let g4 = g * g * g * g;
        let estimate = (g4 * x + sigma) / (1.0 + self.k * g4);
        let u = x - self.k * estimate.tanh();
        let mut input = u;
        let mut outputs = [0.0; 4];
        for (state, out) in self.state.iter_mut().zip(&mut outputs) {
            let v = (input - *state) * g;
            let y = v + *state;
            *state = y + v;
            *out = y;
            input = y;
        }
        let [y1, y2, y3, y4] = outputs;
        match self.mode {
            LadderMode::LowPass12 => y2,
            LadderMode::LowPass24 => y4,
            LadderMode::HighPass12 => u - 2.0 * y1 + y2,
            LadderMode::HighPass24 => u - 4.0 * y1 + 6.0 * y2 - 4.0 * y3 + y4,
            LadderMode::BandPass12 => 2.0 * (y1 - y2),
            LadderMode::BandPass24 => 4.0 * (y2 - 2.0 * y3 + y4),
        }
    }

    /// In place; snaps tiny stage states to zero at the end.
    pub fn process_block(&mut self, samples: &mut [f32]) {
        for sample in samples {
            *sample = self.process_sample(*sample);
        }
        self.snap_to_zero();
    }

    /// Sets tiny (or NaN) stage states to zero; call once per block when running
    /// [`process_sample`](Self::process_sample) yourself.
    pub fn snap_to_zero(&mut self) {
        for state in &mut self.state {
            *state = snap(*state);
        }
    }

    /// The small-signal complex response of the current mode at `frequency`: the
    /// ladder with its saturators linearised (`tanh(x) ≈ x`), which is exact for quiet
    /// signals and ignores [`set_drive`](Self::set_drive). Each stage is the TPT one-pole
    /// `1 / (1 + s)`, and the feedback divides by `1 + k·stage⁴`.
    pub fn response(&self, frequency: f32, sample_rate: f64) -> Complex64 {
        let big_g = f64::from(self.big_g);
        let g = big_g / (1.0 - big_g);
        let stage = 1.0 / (1.0 + bilinear_s(frequency, sample_rate) / g);
        let y1 = stage;
        let y2 = y1 * stage;
        let y3 = y2 * stage;
        let y4 = y3 * stage;
        let u = 1.0 / (1.0 + y4 * f64::from(self.k));
        u * match self.mode {
            LadderMode::LowPass12 => y2,
            LadderMode::LowPass24 => y4,
            LadderMode::HighPass12 => 1.0 - y1 * 2.0 + y2,
            LadderMode::HighPass24 => 1.0 - y1 * 4.0 + y2 * 6.0 - y3 * 4.0 + y4,
            LadderMode::BandPass12 => (y1 - y2) * 2.0,
            LadderMode::BandPass24 => (y2 - y3 * 2.0 + y4) * 4.0,
        }
    }

    /// Clears the stage states; the settings stay.
    pub fn reset(&mut self) {
        self.state = [0.0; 4];
    }
}

/// Linkwitz–Riley 4th-order (LR4) crossover: two cascaded Butterworth sections per band,
/// so the low and high outputs are each -6 dB at the crossover, in phase, and sum to an
/// allpass (flat magnitude). Split bands for multiband dynamics; run [`allpass`] on bands
/// that skip a split so their phase still lines up with the others.
///
/// [`allpass`]: LinkwitzRiley::allpass
#[derive(Debug, Clone, Copy)]
pub struct LinkwitzRiley {
    first: Svf,
    low: Svf,
    high: Svf,
}

impl LinkwitzRiley {
    /// An unusable sample rate (0, NaN, before activation) is taken as 48 kHz.
    pub fn new(frequency: f32, sample_rate: f64) -> Self {
        let section = Svf::new(frequency, std::f32::consts::FRAC_1_SQRT_2, sample_rate);
        Self {
            first: section,
            low: section,
            high: section,
        }
    }

    /// Moves the crossover; the state is kept. An unusable sample rate leaves it where
    /// it was.
    #[inline]
    pub fn set(&mut self, frequency: f32, sample_rate: f64) {
        let q = std::f32::consts::FRAC_1_SQRT_2;
        self.first.set(frequency, q, sample_rate);
        self.low.set(frequency, q, sample_rate);
        self.high.set(frequency, q, sample_rate);
    }

    /// (low, high); `low + high` is the input allpassed.
    #[inline]
    pub fn split(&mut self, x: f32) -> (f32, f32) {
        let (low, _, high) = self.first.tick(x);
        let (low, _, _) = self.low.tick(low);
        let (_, _, high) = self.high.tick(high);
        (low, high)
    }

    /// The phase response of a split without splitting (use its own instance).
    #[inline]
    pub fn allpass(&mut self, x: f32) -> f32 {
        let (low, high) = self.split(x);
        low + high
    }

    /// Sets tiny (or NaN) state to zero; call once per block.
    pub fn snap_to_zero(&mut self) {
        self.first.snap_to_zero();
        self.low.snap_to_zero();
        self.high.snap_to_zero();
    }

    /// The complex responses of the (low, high) outputs of [`split`](Self::split) at
    /// `frequency`; their sum is [`allpass`](Self::allpass)'s.
    pub fn response(&self, frequency: f32, sample_rate: f64) -> (Complex64, Complex64) {
        let low = self
            .first
            .response(SvfMode::LowPass, frequency, sample_rate)
            * self.low.response(SvfMode::LowPass, frequency, sample_rate);
        let high = self
            .first
            .response(SvfMode::HighPass, frequency, sample_rate)
            * self
                .high
                .response(SvfMode::HighPass, frequency, sample_rate);
        (low, high)
    }

    /// Clears all three sections; the crossover frequency stays.
    pub fn reset(&mut self) {
        self.first.reset();
        self.low.reset();
        self.high.reset();
    }
}

#[cfg(test)]
mod tests;
