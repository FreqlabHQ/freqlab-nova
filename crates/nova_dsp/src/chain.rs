//! Processor chains: mono processors in series, as a tuple.
//!
//! ```
//! use nova_dsp::chain::{Bypassable, Gain, Map, Processor};
//! use nova_dsp::{Biquad, BiquadKind, DcBlocker, soft_clip};
//!
//! let mut drive = (
//!     Gain::from_db(12.0),
//!     Map(soft_clip::tanh),
//!     DcBlocker::new(48_000.0),
//!     Bypassable::new(Biquad::new(BiquadKind::LowPass, 8_000.0, 0.7, 48_000.0)),
//! );
//! drive.3.bypassed = true; // stages are the tuple's fields
//! let mut block = [0.25_f32; 64];
//! drive.process_block(&mut block);
//! ```
//!
//! A tuple runs each stage over the whole block in turn (which vectorizes better than
//! sample by sample); [`Processor::process_sample`] goes through the stages one sample at
//! a time. Tuples of up to eight stages chain, and a chain is itself a [`Processor`], so
//! chains nest. Everything here is real-time safe.
//!
//! A chain also knows its frequency response and latency. [`Processor::response`] is the
//! product of the stages' responses, `None` as soon as one stage has none (a waveshaper,
//! a modulated or dynamic effect), and [`Processor::latency`] is the sum of the stages'
//! delays. An EQ built as a chain can draw its own curve:
//!
//! ```
//! use nova_dsp::chain::{Gain, Processor};
//! use nova_dsp::{Biquad, BiquadKind};
//!
//! let eq = (
//!     Biquad::new(BiquadKind::LowShelf { gain_db: 3.0 }, 120.0, 0.7, 48_000.0),
//!     Biquad::new(BiquadKind::Peak { gain_db: -4.0 }, 2_500.0, 1.5, 48_000.0),
//!     Gain::from_db(-1.0),
//! );
//! let curve: Vec<f32> = nova_dsp::log_frequencies(128, 20.0, 20_000.0)
//!     .map(|hz| eq.response(hz, 48_000.0).map_or(0.0, |h| h.norm() as f32))
//!     .collect();
//! assert_eq!(eq.latency(), 0);
//! # assert_eq!(curve.len(), 128);
//! ```

use crate::{
    Biquad, Cascade, Chorus, Complex64, DcBlocker, Fir, FirstOrderTpt, Ladder, Limiter, Phaser,
    Reverb, Svf, SvfMode, level, limits, smooth::LinearRamp,
};

/// A mono audio processor.
pub trait Processor {
    /// One sample through the stage.
    fn process_sample(&mut self, x: f32) -> f32;

    /// In place. The default runs [`process_sample`](Self::process_sample) per sample.
    fn process_block(&mut self, samples: &mut [f32]) {
        for sample in samples {
            *sample = self.process_sample(*sample);
        }
    }

    /// Clears the state (delay lines, filter memories), keeping the settings.
    fn reset(&mut self) {}

    /// The complex frequency response at `frequency` with the current settings (`.norm()`
    /// the gain, `.arg()` the phase), for stages that have one: linear time-invariant
    /// stages report it exactly, the ladder its small-signal (linearised) response.
    /// Nonlinear and time-varying stages return `None`, the default.
    fn response(&self, frequency: f32, sample_rate: f64) -> Option<Complex64> {
        let _ = (frequency, sample_rate);
        None
    }

    /// The delay this stage adds, in whole samples (what `Dsp::latency` reports). The
    /// default is 0.
    fn latency(&self) -> u32 {
        0
    }
}

const UNITY: Complex64 = Complex64::new(1.0, 0.0);

/// A fixed gain (linear).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gain(pub f32);

impl Gain {
    /// A fixed gain of `db` decibels.
    pub fn from_db(db: f32) -> Self {
        Self(level::db_to_gain(db))
    }
}

impl Processor for Gain {
    #[inline]
    fn process_sample(&mut self, x: f32) -> f32 {
        x * self.0
    }

    fn process_block(&mut self, samples: &mut [f32]) {
        let gain = self.0;
        samples.iter_mut().for_each(|sample| *sample *= gain);
    }

    fn response(&self, _frequency: f32, _sample_rate: f64) -> Option<Complex64> {
        Some(Complex64::new(f64::from(self.0), 0.0))
    }
}

/// A gain that glides linearly to each new value over a fixed time, so automation
/// doesn't click.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RampedGain {
    gain: LinearRamp,
    ramp_samples: usize,
}

impl RampedGain {
    /// Starts at `gain` (linear); changes glide over `ramp_seconds` at `sample_rate` (an
    /// unusable rate counts as 48 kHz).
    pub fn new(gain: f32, ramp_seconds: f32, sample_rate: f64) -> Self {
        let rate = limits::usable_rate_or_default(sample_rate);
        let seconds = if ramp_seconds.is_finite() {
            ramp_seconds.max(0.0)
        } else {
            0.0
        };
        let gain = if gain.is_finite() { gain } else { 1.0 };
        Self {
            gain: LinearRamp::new(gain),
            ramp_samples: (f64::from(seconds) * rate).round() as usize,
        }
    }

    /// Glides to `gain` (linear; NaN or infinite is ignored).
    pub fn set_gain(&mut self, gain: f32) {
        if gain.is_finite() {
            self.gain.retarget(gain, self.ramp_samples);
        }
    }

    /// [`set_gain`](Self::set_gain) in decibels.
    pub fn set_gain_db(&mut self, db: f32) {
        self.set_gain(level::db_to_gain(db));
    }

    /// The gain now (mid-ramp, the current value).
    pub fn gain(&self) -> f32 {
        self.gain.value()
    }

    /// Whether the gain is still on its way to the last one set.
    pub fn is_ramping(&self) -> bool {
        self.gain.is_ramping()
    }
}

impl Processor for RampedGain {
    #[inline]
    fn process_sample(&mut self, x: f32) -> f32 {
        x * self.gain.next()
    }

    fn process_block(&mut self, samples: &mut [f32]) {
        if !self.gain.is_ramping() {
            let gain = self.gain.value();
            samples.iter_mut().for_each(|sample| *sample *= gain);
        } else {
            for sample in samples {
                *sample = self.process_sample(*sample);
            }
        }
    }

    /// Jumps to the target.
    fn reset(&mut self) {
        self.gain.snap();
    }

    /// Flat, at the current gain (mid-ramp included).
    fn response(&self, _frequency: f32, _sample_rate: f64) -> Option<Complex64> {
        Some(Complex64::new(f64::from(self.gain.value()), 0.0))
    }
}

/// A DC offset: adds a constant, e.g. before an asymmetric shaper.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bias(pub f32);

impl Processor for Bias {
    #[inline]
    fn process_sample(&mut self, x: f32) -> f32 {
        x + self.0
    }

    fn process_block(&mut self, samples: &mut [f32]) {
        crate::buffer::add_scalar(samples, self.0);
    }

    /// Unity: a constant offset doesn't change how the signal passes.
    fn response(&self, _frequency: f32, _sample_rate: f64) -> Option<Complex64> {
        Some(UNITY)
    }
}

/// A state-variable filter with its output chosen, as a stage.
#[derive(Debug, Clone, Copy)]
pub struct SvfStage {
    /// The filter; set it up through this field.
    pub filter: Svf,
    /// Which of the filter's outputs the stage passes on.
    pub mode: SvfMode,
}

impl Processor for SvfStage {
    #[inline]
    fn process_sample(&mut self, x: f32) -> f32 {
        self.filter.process_sample(x, self.mode)
    }

    fn process_block(&mut self, samples: &mut [f32]) {
        self.filter.process_block(samples, self.mode);
    }

    fn reset(&mut self) {
        self.filter.reset();
    }

    fn response(&self, frequency: f32, sample_rate: f64) -> Option<Complex64> {
        Some(self.filter.response(self.mode, frequency, sample_rate))
    }
}

/// One copy of a mono processor per channel, set up together: each channel keeps its
/// own state, and [`set_all`](Self::set_all) applies the same settings to every copy.
#[derive(Debug, Clone)]
pub struct Duplicator<P> {
    channels: Vec<P>,
}

impl<P: Processor + Clone> Duplicator<P> {
    /// `channels` copies of `prototype` (allocates).
    pub fn new(prototype: P, channels: usize) -> Self {
        Self {
            channels: vec![prototype; channels],
        }
    }

    /// Changes every copy the same way (new coefficients, a new cutoff).
    pub fn set_all(&mut self, mut change: impl FnMut(&mut P)) {
        self.channels.iter_mut().for_each(&mut change);
    }

    /// Channel `index`'s copy, to set it apart from the others.
    pub fn channel_mut(&mut self, index: usize) -> Option<&mut P> {
        self.channels.get_mut(index)
    }

    /// How many copies there are.
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// Channel `i` through copy `i` (channels beyond the copies are left alone).
    pub fn process_channels<C: AsMut<[f32]>>(&mut self, channels: &mut [C]) {
        for (channel, processor) in channels.iter_mut().zip(&mut self.channels) {
            processor.process_block(channel.as_mut());
        }
    }

    /// Clears every copy's state.
    pub fn reset(&mut self) {
        self.channels.iter_mut().for_each(P::reset);
    }
}

/// A memoryless function as a stage: a waveshaper (`Map(soft_clip::tanh)`), a clipper.
#[derive(Debug, Clone, Copy)]
pub struct Map<F>(pub F);

impl<F: FnMut(f32) -> f32> Processor for Map<F> {
    #[inline]
    fn process_sample(&mut self, x: f32) -> f32 {
        (self.0)(x)
    }
}

/// A stage that can be switched out of the chain (it keeps its state while bypassed, so
/// switching back doesn't start from silence; `reset` it if that matters).
#[derive(Debug, Clone, Copy)]
pub struct Bypassable<P> {
    /// The wrapped stage.
    pub processor: P,
    /// Whether the stage is skipped.
    pub bypassed: bool,
}

impl<P> Bypassable<P> {
    /// Wraps `processor`, switched in.
    pub fn new(processor: P) -> Self {
        Self {
            processor,
            bypassed: false,
        }
    }
}

impl<P: Processor> Processor for Bypassable<P> {
    #[inline]
    fn process_sample(&mut self, x: f32) -> f32 {
        if self.bypassed {
            x
        } else {
            self.processor.process_sample(x)
        }
    }

    fn process_block(&mut self, samples: &mut [f32]) {
        if !self.bypassed {
            self.processor.process_block(samples);
        }
    }

    fn reset(&mut self) {
        self.processor.reset();
    }

    /// Unity while bypassed.
    fn response(&self, frequency: f32, sample_rate: f64) -> Option<Complex64> {
        if self.bypassed {
            Some(UNITY)
        } else {
            self.processor.response(frequency, sample_rate)
        }
    }

    /// 0 while bypassed: the stage's delay goes with it, so report the change to the host
    /// (or keep the stage in and fade it out instead).
    fn latency(&self) -> u32 {
        if self.bypassed {
            0
        } else {
            self.processor.latency()
        }
    }
}

macro_rules! linear {
    ($($ty:ty),*) => {$(
        impl Processor for $ty {
            #[inline]
            fn process_sample(&mut self, x: f32) -> f32 {
                <$ty>::process_sample(self, x)
            }
            fn process_block(&mut self, samples: &mut [f32]) {
                <$ty>::process_block(self, samples)
            }
            fn reset(&mut self) {
                <$ty>::reset(self)
            }
            fn response(&self, frequency: f32, sample_rate: f64) -> Option<Complex64> {
                Some(<$ty>::response(self, frequency, sample_rate))
            }
        }
    )*};
}
linear!(Biquad, Cascade, DcBlocker, FirstOrderTpt, Ladder);

impl Processor for Fir {
    #[inline]
    fn process_sample(&mut self, x: f32) -> f32 {
        Fir::process_sample(self, x)
    }
    fn process_block(&mut self, samples: &mut [f32]) {
        Fir::process_block(self, samples)
    }
    fn reset(&mut self) {
        Fir::reset(self)
    }
    fn response(&self, frequency: f32, sample_rate: f64) -> Option<Complex64> {
        Some(Fir::response(self, frequency, sample_rate))
    }
    /// The delay of a linear-phase (symmetric) design.
    fn latency(&self) -> u32 {
        Fir::latency(self)
    }
}

macro_rules! block_only {
    ($($ty:ty => $latency:expr),*) => {$(
        impl Processor for $ty {
            fn process_sample(&mut self, x: f32) -> f32 {
                let mut one = [x];
                <$ty>::process_block(self, &mut one);
                one[0]
            }
            fn process_block(&mut self, samples: &mut [f32]) {
                <$ty>::process_block(self, samples)
            }
            fn reset(&mut self) {
                <$ty>::reset(self)
            }
            fn latency(&self) -> u32 {
                let latency: fn(&$ty) -> u32 = $latency;
                latency(self)
            }
        }
    )*};
}
block_only!(
    Chorus => |_| 0,
    Phaser => |_| 0,
    Limiter => Limiter::latency,
    Reverb => |_| 0
);

macro_rules! tuple_chain {
    ($($name:ident $index:tt),+) => {
        impl<$($name: Processor),+> Processor for ($($name,)+) {
            #[inline]
            fn process_sample(&mut self, x: f32) -> f32 {
                let y = x;
                $(let y = self.$index.process_sample(y);)+
                y
            }
            fn process_block(&mut self, samples: &mut [f32]) {
                $(self.$index.process_block(samples);)+
            }
            fn reset(&mut self) {
                $(self.$index.reset();)+
            }
            fn response(&self, frequency: f32, sample_rate: f64) -> Option<Complex64> {
                let h = UNITY;
                $(let h = h * self.$index.response(frequency, sample_rate)?;)+
                Some(h)
            }
            fn latency(&self) -> u32 {
                0 $(+ self.$index.latency())+
            }
        }
    };
}
tuple_chain!(A 0);
tuple_chain!(A 0, B 1);
tuple_chain!(A 0, B 1, C 2);
tuple_chain!(A 0, B 1, C 2, D 3);
tuple_chain!(A 0, B 1, C 2, D 3, E 4);
tuple_chain!(A 0, B 1, C 2, D 3, E 4, F 5);
tuple_chain!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
tuple_chain!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BiquadKind, soft_clip};

    #[test]
    fn a_chain_equals_its_stages_in_order_by_sample_and_by_block() {
        let make = || {
            (
                Gain::from_db(6.0),
                Map(soft_clip::tanh),
                Biquad::new(BiquadKind::LowPass, 2_000.0, 0.7, 48_000.0),
                Bypassable::new(Gain(0.5)),
            )
        };
        let input: Vec<f32> = (0..256).map(|n| (n as f32 * 0.05).sin()).collect();
        let mut by_hand = input.clone();
        let mut gain = Gain::from_db(6.0);
        let mut filter = Biquad::new(BiquadKind::LowPass, 2_000.0, 0.7, 48_000.0);
        for sample in &mut by_hand {
            *sample = filter.process_sample(soft_clip::tanh(gain.process_sample(*sample))) * 0.5;
        }
        let mut by_block = input.clone();
        make().process_block(&mut by_block);
        let mut chain = make();
        let by_sample: Vec<f32> = input.iter().map(|&x| chain.process_sample(x)).collect();
        for ((a, b), c) in by_hand.iter().zip(&by_block).zip(&by_sample) {
            assert!((a - b).abs() < 1e-6 && (a - c).abs() < 1e-6);
        }
        // Bypassing the last stage skips it.
        let mut chain = make();
        chain.3.bypassed = true;
        let mut bypassed = input;
        chain.process_block(&mut bypassed);
        assert!((bypassed[200] - 2.0 * by_hand[200]).abs() < 1e-5);
        // Nested chains and reset.
        let mut nested = ((Gain(2.0), Gain(3.0)), Gain(0.5));
        assert_eq!(nested.process_sample(1.0), 3.0);
        nested.reset();
    }

    #[test]
    fn ramped_gain_bias_svf_stages_and_duplicators() {
        let mut gain = RampedGain::new(1.0, 0.001, 4_000.0); // 4-sample ramp
        gain.set_gain(0.0);
        let mut block = [1.0_f32; 6];
        gain.process_block(&mut block);
        assert_eq!(block, [0.75, 0.5, 0.25, 0.0, 0.0, 0.0]);
        assert!(!gain.is_ramping());
        gain.set_gain_db(0.0);
        gain.set_gain(f32::NAN);
        assert_eq!(gain.process_sample(1.0), 0.25);
        gain.reset();
        assert_eq!(gain.gain(), 1.0);
        let mut instant = RampedGain::new(2.0, 0.0, f64::NAN);
        instant.set_gain(3.0);
        assert_eq!(instant.process_sample(1.0), 3.0);

        let mut chain = (Bias(0.5), Gain(2.0));
        let mut block = [0.0_f32, 1.0];
        chain.process_block(&mut block);
        assert_eq!(block, [1.0, 3.0]);

        let svf = crate::Svf::new(1_000.0, 0.707, 48_000.0);
        let mut stage = SvfStage {
            filter: svf,
            mode: SvfMode::LowPass,
        };
        let mut by_hand = svf;
        let input: Vec<f32> = (0..64).map(|n| (n as f32 * 0.3).sin()).collect();
        let mut by_block = input.clone();
        stage.process_block(&mut by_block);
        for (x, y) in input.iter().zip(&by_block) {
            assert_eq!(*y, by_hand.process_sample(*x, SvfMode::LowPass));
        }

        // Each channel has its own state; set_all changes every copy.
        let filter = Biquad::new(crate::BiquadKind::LowPass, 1_000.0, 0.7, 48_000.0);
        let mut bank = Duplicator::new(filter, 2);
        let mut channels = vec![input.clone(), vec![0.0; 64]];
        bank.process_channels(&mut channels);
        let mut reference = filter;
        let expected: Vec<f32> = input.iter().map(|&x| reference.process_sample(x)).collect();
        assert_eq!(channels[0], expected);
        assert!(
            channels[1].iter().all(|&y| y == 0.0),
            "no state leaks across channels"
        );
        bank.set_all(|b| b.set(crate::BiquadKind::HighPass, 500.0, 0.7, 48_000.0));
        bank.reset();
        assert_eq!(bank.channel_count(), 2);
        assert!(bank.channel_mut(2).is_none());
    }
}
