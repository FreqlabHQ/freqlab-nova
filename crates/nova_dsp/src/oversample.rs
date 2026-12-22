//! Oversampling for nonlinear processing (saturation, waveshaping, clipping): run the
//! nonlinearity at 2×, 4×, 8× or 16× the host rate so its harmonics don't alias back down.
//! Halfband stages, cascaded; report [`Oversampler::latency`] to the host. Two filter
//! kinds:
//!
//! - [`OversamplingFilter::Fir`] (default): linear phase, ~90 dB stopband, 31 samples of
//!   latency per 2× at the host rate.
//! - [`OversamplingFilter::Iir`]: polyphase allpass halfbands (Valenzuela–Constantinides,
//!   coefficients designed as in Laurent de Soras' HIIR, 7 allpasses per stage): images
//!   and aliases below −85 dB (tested), flat to 0.4 × the host rate, and about a tenth of
//!   the latency (3.3 samples at 2×, 5.8 at 8×), but not linear phase: the delay grows
//!   with frequency, and the reported latency is the delay at low frequencies.
//!
//! [`Oversampler::with_options`] also chooses the design and an integer latency.
//! [`OversamplingQuality::Standard`] and [`OversamplingQuality::Maximum`] design each stage
//! and direction for its own transition band and stopband (equiripple FIR or IIR
//! halfbands), shorter than the default. With `integer_latency`, a Thiran allpass after the
//! last stage delays the output to the next whole sample, so the reported latency is exact.
//! [`Oversampler::from_stages`] takes hand-made stages ([`StageDesign`]), up and down
//! designed separately, FIR and IIR mixed if wanted; no stages at all is a 1×
//! pass-through, for switching oversampling off without changing the code around it.
//!
//! Each FIR stage is polyphase. A halfband's odd taps are zero except the centre, so
//! upsampling computes the even outputs as a FIR on the input and the odd outputs as one
//! multiply, and downsampling runs the FIR on the even samples plus the centre tap on
//! the odd ones. Histories are linear buffers (`[previous samples | block]`), so every
//! output is one contiguous dot product ([`crate::simd::dot`]).

use std::f32::consts::PI;

use crate::delay::{DelayLine, ThiranReader};
use crate::simd::dot;

mod fir;
mod iir;

use fir::*;
pub use iir::iir_coefficients;
use iir::*;

/// The halfband filter an [`Oversampler`] uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum OversamplingFilter {
    /// Linear-phase FIR.
    #[default]
    Fir,
    /// Polyphase IIR: low latency, nonlinear phase.
    Iir,
}

/// How the stages of an [`Oversampler::with_options`] are designed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum OversamplingQuality {
    /// Nova's designs, the same at every stage and in both directions (what
    /// [`Oversampler::new`] and [`Oversampler::with_filter`] use): a 63-tap
    /// Blackman–Harris windowed sinc, or HIIR halfbands with 90 dB of stopband and a
    /// passband to 0.4 × the host rate.
    #[default]
    Nova,
    /// Designs fitted to each stage: equiripple FIR or IIR halfbands, 70 dB of stopband on
    /// the way up and 60 dB on the way down at the first stage (8 dB less at each later
    /// one, where the images land further from the audio), with transition bands of 0.06
    /// and 0.075 of the higher rate at the first stage.
    /// Shorter filters and less latency than [`Nova`](Self::Nova).
    Standard,
    /// As [`Standard`](Self::Standard) with more rejection: 90 dB up and 75 dB down at the
    /// first stage (10 dB less at each later one), transition bands 0.05 and 0.06.
    Maximum,
}

/// One direction's halfband design, for [`StageDesign`].
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum HalfBand {
    /// Nova's 63-tap windowed sinc (Blackman–Harris, ~90 dB).
    WindowedSinc,
    /// Linear-phase equiripple FIR ([`crate::fir::half_band_equiripple`]):
    /// `transition` as a fraction of the higher rate (0.001..=0.45), `attenuation_db`
    /// the stopband level (10..=300 dB, either sign).
    Equiripple {
        /// Width of the transition band, as a fraction of the higher rate.
        transition: f32,
        /// Stopband level in dB.
        attenuation_db: f32,
    },
    /// Polyphase allpass IIR ([`iir_coefficients`]): `transition` 0.005..=0.45 of the
    /// higher rate, `attenuation_db` 10..=200 dB (either sign).
    Polyphase {
        /// Width of the transition band, as a fraction of the higher rate.
        transition: f32,
        /// Stopband level in dB.
        attenuation_db: f32,
    },
}

impl HalfBand {
    fn is_iir(self) -> bool {
        matches!(self, Self::Polyphase { .. })
    }
}

/// One 2× stage of an [`Oversampler::from_stages`]: the halfband on the way up and the
/// one on the way down, designed separately: the way down can afford less stopband,
/// since what it removes was made by the processing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageDesign {
    /// The halfband that removes the images on the way up.
    pub up: HalfBand,
    /// The halfband that removes what would alias on the way down.
    pub down: HalfBand,
}

impl StageDesign {
    /// The same design both ways.
    pub fn both(half_band: HalfBand) -> Self {
        Self {
            up: half_band,
            down: half_band,
        }
    }

    /// The design of stage `index` (0 is the first, next to the host rate) for `filter`
    /// at `quality`.
    pub fn for_quality(
        filter: OversamplingFilter,
        quality: OversamplingQuality,
        index: usize,
    ) -> Self {
        let n = index as f32;
        let first = if index == 0 { 0.5 } else { 1.0 };
        let (transition_up, transition_down, start_up, start_down, step) = match quality {
            OversamplingQuality::Nova => {
                return Self::both(match filter {
                    OversamplingFilter::Iir => HalfBand::Polyphase {
                        transition: IIR_TRANSITION as f32,
                        attenuation_db: IIR_ATTENUATION_DB as f32,
                    },
                    _ => HalfBand::WindowedSinc,
                });
            }
            OversamplingQuality::Standard => (0.12, 0.15, 70.0, 60.0, 8.0),
            OversamplingQuality::Maximum => (0.10, 0.12, 90.0, 75.0, 10.0),
        };
        // Each later stage needs `step` dB less; keep at least 10 dB.
        let up_db = (start_up - step * n).max(10.0);
        let down_db = (start_down - step * n).max(10.0);
        let (up, down) = match filter {
            OversamplingFilter::Iir => (
                HalfBand::Polyphase {
                    transition: transition_up * first,
                    attenuation_db: up_db,
                },
                HalfBand::Polyphase {
                    transition: transition_down * first,
                    attenuation_db: down_db,
                },
            ),
            _ => (
                HalfBand::Equiripple {
                    transition: transition_up * first,
                    attenuation_db: up_db,
                },
                HalfBand::Equiripple {
                    transition: transition_down * first,
                    attenuation_db: down_db,
                },
            ),
        };
        Self { up, down }
    }
}

/// What [`Oversampler::with_options`] builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OversamplerOptions {
    /// FIR (linear phase) or IIR (low latency) halfbands.
    pub filter: OversamplingFilter,
    /// How the halfbands are designed.
    pub quality: OversamplingQuality,
    /// Delay the output to the next whole sample, so [`Oversampler::latency`] is a whole
    /// number to report to the host as it is. Adds up to 1.6 samples.
    pub integer_latency: bool,
}

/// A [`HalfBand`]'s FIR taps or IIR coefficients, inputs clamped to their ranges.
enum Designed {
    Fir(Vec<f32>),
    Iir(Vec<f64>),
}

fn design(half_band: HalfBand) -> Designed {
    match half_band {
        HalfBand::WindowedSinc => Designed::Fir(halfband()),
        HalfBand::Equiripple {
            transition,
            attenuation_db,
        } => Designed::Fir(crate::fir::half_band_equiripple(
            if transition.is_finite() {
                transition
            } else {
                0.1
            },
            if attenuation_db.is_finite() {
                attenuation_db.abs()
            } else {
                90.0
            },
        )),
        HalfBand::Polyphase {
            transition,
            attenuation_db,
        } => {
            let transition = if transition.is_finite() {
                f64::from(transition).clamp(0.005, 0.45)
            } else {
                IIR_TRANSITION
            };
            let attenuation = if attenuation_db.is_finite() {
                f64::from(attenuation_db.abs()).clamp(10.0, 200.0)
            } else {
                IIR_ATTENUATION_DB
            };
            Designed::Iir(iir_coefficients(attenuation, transition))
        }
    }
}

#[derive(Debug, Clone)]
enum Up {
    Fir(FirUp),
    Iir(IirUp),
}

impl Up {
    fn new(half_band: HalfBand, low_block: usize) -> Self {
        match design(half_band) {
            Designed::Fir(taps) => Self::Fir(FirUp::new(&taps, low_block)),
            Designed::Iir(coefficients) => Self::Iir(IirUp {
                branches: branches(&coefficients),
                delay: iir_delay(&coefficients),
            }),
        }
    }

    fn delay(&self) -> f64 {
        match self {
            Self::Fir(filter) => filter.delay,
            Self::Iir(filter) => filter.delay,
        }
    }

    fn process(&mut self, source: &[f32], target: &mut [f32]) {
        match self {
            Self::Fir(filter) => filter.process(source, target),
            Self::Iir(filter) => filter.process(source, target),
        }
    }

    fn reset(&mut self, value: f32) {
        match self {
            Self::Fir(filter) => filter.reset(value),
            Self::Iir(filter) => reset_branches(&mut filter.branches, value),
        }
    }
}

#[derive(Debug, Clone)]
enum Down {
    Fir(FirDown),
    Iir(IirDown),
}

impl Down {
    fn new(half_band: HalfBand, low_block: usize) -> Self {
        match design(half_band) {
            Designed::Fir(taps) => Self::Fir(FirDown::new(&taps, low_block)),
            Designed::Iir(coefficients) => Self::Iir(IirDown {
                branches: branches(&coefficients),
                previous_odd: 0.0,
                delay: iir_delay(&coefficients),
            }),
        }
    }

    fn delay(&self) -> f64 {
        match self {
            Self::Fir(filter) => filter.delay,
            Self::Iir(filter) => filter.delay,
        }
    }

    fn process(&mut self, source: &[f32], target: &mut [f32]) {
        match self {
            Self::Fir(filter) => filter.process(source, target),
            Self::Iir(filter) => filter.process(source, target),
        }
    }

    fn reset(&mut self, value: f32) {
        match self {
            Self::Fir(filter) => filter.reset(value),
            Self::Iir(filter) => {
                reset_branches(&mut filter.branches, value);
                filter.previous_odd = value;
            }
        }
    }
}

/// One 2× stage.
#[derive(Debug, Clone)]
struct Stage {
    up: Up,
    down: Down,
}

/// The Thiran allpass that rounds the latency up to a whole sample.
#[derive(Debug, Clone)]
struct Compensation {
    line: DelayLine,
    reader: ThiranReader,
    /// In 0.618..1.618 samples, where a first-order Thiran's delay is flattest.
    delay: f32,
}

/// Most stages (16×).
const MAX_STAGES: usize = 4;

/// One channel of oversampling. Allocates in its constructors only.
#[derive(Debug, Clone)]
pub struct Oversampler {
    stages: Vec<Stage>,
    designs: Vec<StageDesign>,
    /// The latency of the stages alone, at the host rate.
    stage_latency: f64,
    compensation: Option<Compensation>,
    integer_latency: bool,
    /// One buffer per rate: `buffers[k]` holds `max_block << (k + 1)` samples.
    buffers: Vec<Vec<f32>>,
    max_block: usize,
}

impl Oversampler {
    /// `stages` 1 to 4 for 2×, 4×, 8× or 16×; `max_block` the largest host block.
    /// Linear-phase FIR halfbands.
    pub fn new(stages: usize, max_block: usize) -> Self {
        Self::with_filter(stages, max_block, OversamplingFilter::Fir)
    }

    /// As [`new`](Self::new), with `filter` halfbands.
    pub fn with_filter(stages: usize, max_block: usize, filter: OversamplingFilter) -> Self {
        Self::with_options(
            stages,
            max_block,
            OversamplerOptions {
                filter,
                ..OversamplerOptions::default()
            },
        )
    }

    /// As [`new`](Self::new) (`stages` 1 to 4), choosing the filter, the quality of its
    /// design (see [`OversamplingQuality`]) and an integer latency.
    pub fn with_options(stages: usize, max_block: usize, options: OversamplerOptions) -> Self {
        let designs: Vec<StageDesign> = (0..stages.clamp(1, MAX_STAGES))
            .map(|index| StageDesign::for_quality(options.filter, options.quality, index))
            .collect();
        Self::from_stages(&designs, max_block, options.integer_latency)
    }

    /// Oversamples through the stages given, first the one next to the host rate; up to 4
    /// (more are ignored). No stages is a 1× pass-through with no latency.
    pub fn from_stages(designs: &[StageDesign], max_block: usize, integer_latency: bool) -> Self {
        let max_block = max_block.max(1);
        let designs = &designs[..designs.len().min(MAX_STAGES)];
        let stages: Vec<Stage> = designs
            .iter()
            .enumerate()
            .map(|(k, design)| Stage {
                up: Up::new(design.up, max_block << k),
                down: Down::new(design.down, max_block << k),
            })
            .collect();
        let stage_latency = stages
            .iter()
            .enumerate()
            .map(|(k, stage)| (stage.up.delay() + stage.down.delay()) / (1 << (k + 1)) as f64)
            .sum::<f64>();
        // Delay to the next whole sample, keeping the Thiran's delay in 0.618..1.618,
        // where a first-order Thiran is flattest.
        let compensation = integer_latency
            .then(|| {
                let mut delay = 1.0 - (stage_latency - stage_latency.floor());
                if (delay - 1.0).abs() < 1e-6 {
                    return None;
                }
                if delay < 0.618 {
                    delay += 1.0;
                }
                Some(Compensation {
                    line: DelayLine::new(4),
                    reader: ThiranReader::new(),
                    delay: delay as f32,
                })
            })
            .flatten();
        Self {
            buffers: (0..stages.len())
                .map(|k| vec![0.0; max_block << (k + 1)])
                .collect(),
            stages,
            designs: designs.to_vec(),
            stage_latency,
            compensation,
            integer_latency,
            max_block,
        }
    }

    /// The oversampling factor: 2 to 16, or 1 with no stages.
    pub fn factor(&self) -> usize {
        1 << self.stages.len()
    }

    /// [`OversamplingFilter::Iir`] when every stage is polyphase IIR both ways, otherwise
    /// [`OversamplingFilter::Fir`] (see [`stages`](Self::stages) for mixed designs).
    pub fn filter(&self) -> OversamplingFilter {
        if !self.designs.is_empty()
            && self
                .designs
                .iter()
                .all(|design| design.up.is_iir() && design.down.is_iir())
        {
            OversamplingFilter::Iir
        } else {
            OversamplingFilter::Fir
        }
    }

    /// The stages' designs, first the one next to the host rate.
    pub fn stages(&self) -> &[StageDesign] {
        &self.designs
    }

    /// Whether it was built with `integer_latency`.
    pub fn uses_integer_latency(&self) -> bool {
        self.integer_latency
    }

    /// Delay added at the host rate, in whole samples: what `Dsp::latency` reports.
    /// Exact when the oversampler was built with `integer_latency`; otherwise rounded
    /// from [`latency_exact`](Self::latency_exact).
    pub fn latency(&self) -> u32 {
        self.latency_exact().round() as u32
    }

    /// Delay added at the host rate, in samples (up and down filters at each stage's
    /// rate); fractional unless built with `integer_latency`. For IIR stages it's the
    /// delay at low frequencies; higher ones are delayed more.
    pub fn latency_exact(&self) -> f64 {
        let compensation = self
            .compensation
            .as_ref()
            .map_or(0.0, |compensation| f64::from(compensation.delay));
        let total = self.stage_latency + compensation;
        // The compensation lands on the next whole sample by construction; rounding
        // drops what its f32 delay can't hold.
        if self.integer_latency {
            total.round()
        } else {
            total
        }
    }

    /// Upsamples `samples`, runs `process` on the oversampled block, and writes the
    /// downsampled result back. A block longer than `max_block` is processed in pieces
    /// of `max_block`, with `process` called once per piece.
    pub fn process_block(&mut self, samples: &mut [f32], mut process: impl FnMut(&mut [f32])) {
        for chunk in samples.chunks_mut(self.max_block) {
            self.process_chunk(chunk, &mut process);
        }
    }

    /// One piece of at most `max_block` samples: what the buffers were sized for.
    fn process_chunk(&mut self, samples: &mut [f32], process: &mut impl FnMut(&mut [f32])) {
        if self.stages.is_empty() {
            process(samples);
            return;
        }
        self.up(samples);
        process(self.top(samples.len()));
        self.down(samples);
    }

    /// Host rate → `buffers[0]` → `buffers[1]` → ... (at least one stage).
    fn up(&mut self, samples: &[f32]) {
        let len = samples.len();
        for k in 0..self.stages.len() {
            let (before, after) = self.buffers.split_at_mut(k);
            let source = if k == 0 {
                samples
            } else {
                &before[k - 1][..len << k]
            };
            self.stages[k]
                .up
                .process(source, &mut after[0][..len << (k + 1)]);
        }
    }

    /// The block at the highest rate for `len` host samples (at least one stage).
    fn top(&mut self, len: usize) -> &mut [f32] {
        let stage_count = self.stages.len();
        &mut self.buffers[stage_count - 1][..len << stage_count]
    }

    /// The highest rate → ... → host rate, into `samples` (at least one stage).
    fn down(&mut self, samples: &mut [f32]) {
        let len = samples.len();
        for k in (0..self.stages.len()).rev() {
            let (before, after) = self.buffers.split_at_mut(k);
            let source = &after[0][..len << (k + 1)];
            let target = if k == 0 {
                &mut *samples
            } else {
                &mut before[k - 1][..len << k]
            };
            self.stages[k].down.process(source, target);
        }
        if let Some(compensation) = &mut self.compensation {
            for sample in samples {
                compensation.line.push(*sample);
                *sample = compensation
                    .reader
                    .read(&compensation.line, compensation.delay);
            }
            compensation.reader.snap_to_zero();
        }
    }

    /// Upsamples `samples` and hands the oversampled block to `read`, without the way
    /// back down: for detectors that only look at the higher rate (inter-sample peaks).
    /// What `read` sees lags the input by the way up's share of the latency. A block
    /// longer than `max_block` comes in pieces, as in
    /// [`process_block`](Self::process_block).
    pub fn analyze(&mut self, samples: &[f32], mut read: impl FnMut(&[f32])) {
        for chunk in samples.chunks(self.max_block) {
            if self.stages.is_empty() {
                read(chunk);
            } else {
                self.up(chunk);
                read(self.top(chunk.len()));
            }
        }
    }

    /// Runs `f` on every oversampled sample of `samples` (a waveshaper, say), in place.
    pub fn process_each(&mut self, samples: &mut [f32], mut f: impl FnMut(f32) -> f32) {
        self.process_block(samples, |block| {
            for sample in block {
                *sample = f(*sample);
            }
        });
    }

    /// One sample in, one out, with `f` run `factor()` times at the higher rate: for
    /// processing inside a per-sample loop, such as a filter whose drive changes every
    /// sample. The same result as block processing, at a higher cost per sample.
    pub fn process_sample(&mut self, x: f32, f: impl FnMut(f32) -> f32) -> f32 {
        let mut one = [x];
        self.process_each(&mut one, f);
        one[0]
    }

    /// Fills `out` with what `f` generates at the higher rate, filtered and decimated: a
    /// naive oscillator generated 8× and brought down aliases far less than one generated
    /// at the host rate. It skips the way up, so it comes out delayed by the way down's
    /// share of [`latency`](Self::latency) (half of it with the same design both ways).
    pub fn generate(&mut self, out: &mut [f32], mut f: impl FnMut() -> f32) {
        for chunk in out.chunks_mut(self.max_block) {
            if self.stages.is_empty() {
                chunk.fill_with(&mut f);
            } else {
                self.top(chunk.len()).fill_with(&mut f);
                self.down(chunk);
            }
        }
    }

    /// Clears the filter state to silence.
    pub fn reset(&mut self) {
        self.reset_to(0.0);
    }

    /// Starts every filter in its steady state for a constant signal at `value`, instead
    /// of at silence. When the input sits at `value` (a DC offset, a control signal, or the
    /// last output when a stream restarts), the first output is `value` rather than a step
    /// up from 0 ringing through the halfbands. Use it after changing the factor (a new
    /// `Oversampler`) or on a reset mid-stream, with the level the signal is at.
    /// Real-time safe.
    ///
    /// The way down is primed for `value` too, which assumes the processing passes a
    /// constant through unchanged; otherwise prime with what it would output. Nova's own
    /// halfbands (windowed sinc, polyphase IIR) pass DC exactly and start exactly in the
    /// steady state. The equiripple designs pass it within their passband ripple, so they
    /// start within about that much of it (1.4% at 16× [`OversamplingQuality::Standard`],
    /// against a full step after [`reset`](Self::reset)).
    pub fn reset_to(&mut self, value: f32) {
        let value = if value.is_finite() { value } else { 0.0 };
        for stage in &mut self.stages {
            stage.up.reset(value);
            stage.down.reset(value);
        }
        if let Some(compensation) = &mut self.compensation {
            compensation.line.reset_to(value);
            compensation.reader.reset_to(value);
        }
    }
}

#[cfg(test)]
mod tests;
