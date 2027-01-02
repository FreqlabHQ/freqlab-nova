//! DSP building blocks for Nova plugins: filters, delays, oscillators, envelopes,
//! dynamics, spectral processing, resampling and the buffers they run on.
//!
//! Everything here follows the same rules as [`Dsp::process`](../nova_plugin/trait.Dsp.html):
//! constructors and `prepare`/`set_*` calls that change sizes allocate (call them from
//! `Dsp::new`, or from a background task); per-sample and per-block processing never
//! allocates, locks or blocks. Mono units process one channel; keep one per channel.
//!
//! # Conventions
//!
//! Names mean the same thing on every type.
//!
//! - **Processing.** `process_sample(x)` is one sample, `process_block(&mut samples)` one
//!   mono block in place, `process_stereo` and `process_channels` the layouts they name.
//!   Generators (oscillators, noise, envelopes) have `next_sample()` and `fill(&mut out)`.
//!   A unit with several outputs at once has `tick`, which returns them all.
//! - **Settings.** `set(..)` takes all of a unit's settings at once and redesigns it,
//!   keeping its state so a change doesn't click; `set_<name>(..)` changes one setting,
//!   and `<name>()` reads it back where there is something to read. `reset()` clears the
//!   state and keeps the settings.
//! - **Block sizes.** A unit built with a `max_block` takes longer blocks too, working
//!   through them in pieces of `max_block` (the one exception is the two-call form of
//!   [`DryWetMixer`], which holds one block between its calls).
//! - **Sample rates** are `f64`. A unit built before activation can be handed 0 or NaN:
//!   constructors take an unusable rate as 48 kHz, a filter's setter given one keeps its
//!   last design, an oscillator's stops it, and an envelope's or a dynamics unit's times
//!   become instant. None of them panics or stores a NaN.
//! - **Latency.** `latency()` is whole samples as a `u32` (what `Dsp::latency` reports),
//!   with `latency_exact()` where the delay can be fractional.
//! - **Bad input.** Settings are clamped to their documented ranges, NaN included. A NaN
//!   or infinite sample never stays in the feedback path of a delay effect or the
//!   reverb, nor in the limiter, which take it as silence; filters and the oversampler
//!   clear a NaN from their state at the end of the block.
//! - **Tiny state.** Recursive state below about -160 dB is set to zero, so a decaying
//!   tail ends in silence instead of running on subnormal floats, whatever the host's
//!   floating-point mode: `process_block` does it at the end of each block, and units
//!   run per sample (through `process_sample`, `next_gain` or a [`ThiranReader`]) have a
//!   `snap_to_zero()` to call once per block.
//!
//! | Module | What |
//! | --- | --- |
//! | [`filter`] | RBJ biquads, a modulatable state-variable filter (TPT), first-order TPT filter, Moog ladder, Linkwitz–Riley crossover, one-pole, DC blocker |
//! | [`design`] | High-order Butterworth, Chebyshev I and II, elliptic and Linkwitz–Riley low/high-pass as cascaded biquads, by order or by spec |
//! | [`fir`] | FIR design (windowed sinc with Kaiser or any window, least squares, equiripple, transition method, half-band) and a vectorized FIR processor |
//! | [`window`] | Rectangular, triangular, Hann, Hamming, Blackman, Blackman–Harris, flat top and Kaiser windows; normalising |
//! | [`fft`] | Real and complex FFTs, an overlap-add STFT with a per-frame spectrum callback, and a multi-channel STFT helper with zero padding, a sidechain and analysis-only use |
//! | [`interpolate`] | Zero-order hold, linear, Hermite, Lagrange and windowed-sinc fractional reads; a sample player with loops |
//! | [`resample`] | Streaming resampling at any ratio, a push/pull resampler, and running a block process at a fixed inner rate |
//! | [`delay`] | Delay line with linear, cubic, Lagrange and Thiran (allpass) fractional reads |
//! | [`osc`] | Band-limited (polyBLEP) oscillators, LFO, white noise, an oscillator of any function, a phase accumulator |
//! | [`wavetable`] | Mip-mapped, band-limited wavetable oscillator from a single cycle |
//! | [`env`](mod@env) | ADSR envelope (per sample or applied to a buffer), peak/RMS envelope follower |
//! | [`dynamics`] | Compressor gain computer, noise gate, lookahead limiter, soft clipping |
//! | [`formant`] | Vowel formant filter morphing between A, E, I, O and U |
//! | [`granular`] | Granular synthesis from live input (granular delay, freeze) or a loaded sample, with position, pitch and pan spreads |
//! | [`modulation`] | Chorus/flanger and phaser |
//! | [`modmatrix`] | A modulation matrix: sources to destinations by an amount, optionally scaled by another source |
//! | [`reverb`] | Freeverb-style algorithmic reverb, and a feedback delay network reverb set by decay time |
//! | [`oversample`] | 2×, 4×, 8× and 16× oversampling: linear-phase FIR (windowed sinc or equiripple) or low-latency IIR halfbands, per-stage quality presets, integer latency, custom stages |
//! | [`convolution`] | Non-uniformly partitioned FFT convolution (reverbs, cabinets), IR helpers, IR loading off the audio thread with a crossfaded swap |
//! | [`mixer`] | Dry/wet mixer with latency compensation |
//! | [`buffer`] | Whole-block vector operations: gains, ramps, mixing, arithmetic, clipping, levels, mono sums, interleaving |
//! | [`audio_block`] | An owned multi-channel [`AudioBuffer`] and borrowed [`AudioBlock`]/[`AudioBlockMut`] views with sub-blocks and arithmetic |
//! | [`convert`] | Float ↔ 8/16/24/32-bit integer and float PCM, either byte order |
//! | [`source`] | Pull-model sources (memory, tone, mixer, resampling, channel remap, processor) |
//! | [`pan`] | Stereo panner with seven pan rules; constant-power and linear pan gains |
//! | [`load`] | CPU load and overrun measurement for the audio callback |
//! | [`math`] | Matrix with a solver, polynomials, Bessel and elliptic special functions |
//! | [`chain`] | Processor chains as tuples, with gain (fixed or ramped), bias, function and bypass stages; per-channel duplicators |
//! | [`simd`] | Portable SIMD lane types, vectorized dot product, peak, min/max and sum of squares, four-channel biquad and state-variable filters |
//! | [`fast`] | Lookup tables and fast tanh/sin/cos/tan/exp/exp2/ln_1p/sinh/cosh approximations with stated error bounds |
//! | [`level`] | Decibels to gain and back, with a chosen floor that reads as silence |
//! | [`pitch`] | MIDI notes to hertz and back; log-spaced frequencies for response curves; pitch detection (YIN); pitch shifting, exact (phase vocoder) or cheap and low-latency (delay line) |

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod audio_block;
pub mod buffer;
pub mod chain;
pub mod convert;
pub mod convolution;
pub mod delay;
pub mod design;
pub mod dynamics;
pub mod env;
pub mod fast;
pub mod fft;
pub mod filter;
pub mod fir;
pub mod formant;
pub mod granular;
pub mod interpolate;
pub mod level;
mod limits;
pub mod load;
pub mod math;
pub mod mixer;
pub mod modmatrix;
pub mod modulation;
pub mod osc;
pub mod oversample;
pub mod pan;
pub mod pitch;
pub mod resample;
pub mod reverb;
pub mod simd;
mod smooth;
pub mod source;
pub mod wavetable;
pub mod window;

pub use audio_block::{AudioBlock, AudioBlockMut, AudioBuffer};
pub use convolution::{Convolution, Convolver, IrLoader, IrOptions};
pub use delay::{DelayLine, ThiranReader};
pub use design::{Cascade, Design, Pass};
pub use dynamics::{
    Compressor, CompressorSettings, Limiter, NoiseGate, NoiseGateSettings, soft_clip,
};
pub use env::{Adsr, EnvelopeFollower};
pub use fast::LookupTable;
pub use fft::{Complex32, Complex64, ComplexFft, Fft, Stft, StftHelper};
pub use filter::{
    Biquad, BiquadKind, DcBlocker, FirstOrder, FirstOrderTpt, Ladder, LadderMode, LinkwitzRiley,
    OnePole, Svf, SvfMode,
};
pub use fir::{Fir, FirLength};
pub use formant::FormantFilter;
pub use granular::Granulator;
pub use interpolate::{Interpolation, Loop, SamplePlayer, Sinc};
pub use limits::clamp;
pub use load::LoadMeasurer;
pub use mixer::{DryWetMixer, MixCurve};
pub use modmatrix::{ModMatrix, Route};
pub use modulation::{Chorus, Phaser};
pub use osc::{FnOscillator, Lfo, LfoShape, Noise, Oscillator, Phase, Waveform};
pub use oversample::{
    HalfBand, Oversampler, OversamplerOptions, OversamplingFilter, OversamplingQuality, StageDesign,
};
pub use pan::{PanRule, Panner};
pub use pitch::{Pitch, PitchDetector, PitchShifter, SpectralPitchShifter, log_frequencies};
pub use resample::{FixedRate, Interpolator, Resampler};
pub use reverb::{FdnReverb, Reverb};
pub use simd::{Biquad4, Svf4};
pub use wavetable::{Wavetable, WavetableOscillator};
pub use window::Window;
