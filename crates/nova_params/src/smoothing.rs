//! Parameter smoothing for the audio thread. Allocation-free.
//!
//! [`Smoother::new`] smooths linearly in the value; [`Smoother::logarithmic`] smooths the
//! logarithm, for frequencies and gains, so a sweep moves evenly in octaves instead of
//! rushing through the top and crawling through the bottom. [`Ramp`] and [`LogRamp`]
//! reach a target in an exact time; [`ParamSmoother`] is the one `Block::smoothed` runs.

mod declick;

pub use declick::{Declick, Switch};

/// Distance (relative to the target, or absolute below 1) at which the smoother lands on
/// its target: -80 dB of the step, after about 9.2 time constants.
const SNAP: f64 = 1e-4;

/// Exponential smoother: moves `current` toward `target` with a time constant set from a
/// smoothing time in milliseconds. Call [`Smoother::reset`] at activation.
///
/// The time is a time constant: a step is 63% done after it and about 99% after five
/// times it (a 20 ms smoother settles in roughly 100 ms). For a change that must finish
/// in an exact time, use [`Ramp`]. A settled smoother costs a copy per sample.
///
/// The state is f64: in f32 each step `distance × coefficient` falls below the value's
/// precision long before it arrives, so long times or high sample rates would stall short
/// of the target (a 20 ms smoother at 192 kHz would never settle; 1 s at 48 kHz would stop
/// 0.14% short).
#[derive(Debug, Clone, Copy)]
pub struct Smoother {
    current: f64,
    target: f64,
    /// `target` as a plain value, returned as-is once settled (no `exp` per sample).
    target_plain: f32,
    coefficient: f64,
    /// `ln(1 - coefficient)`, kept from `set_time`: `fill` needs it on every moving block.
    log_decay: f64,
    /// Smooths `ln(value)`; `current` and `target` are stored as logarithms.
    log: bool,
}

/// Values a logarithmic smoother clamps to, so `ln` stays finite.
const LOG_FLOOR: f32 = 1e-9;

impl Smoother {
    /// A smoother resting at `value`, with no smoothing time yet
    /// ([`set_time`](Self::set_time)).
    pub fn new(value: f32) -> Self {
        Self {
            current: value as f64,
            target: value as f64,
            target_plain: value,
            coefficient: 1.0,
            log_decay: f64::NEG_INFINITY,
            log: false,
        }
    }

    /// Smooths in the log domain. For positive values (Hz, linear gain); values below
    /// 1e-9 are treated as 1e-9.
    pub fn logarithmic(value: f32) -> Self {
        let plain = value.max(LOG_FLOOR);
        let value = (plain as f64).ln();
        Self {
            current: value,
            target: value,
            target_plain: plain,
            coefficient: 1.0,
            log_decay: f64::NEG_INFINITY,
            log: true,
        }
    }

    /// A smoother for `spec`: logarithmic for log-taper parameters, with the spec's
    /// smoothing time (`smoothing_ms` in plugin.toml).
    pub fn for_param(spec: &crate::ParamSpec, value: f32, sample_rate: f64) -> Self {
        let mut smoother = if spec.taper == crate::Taper::Log && spec.min > 0.0 {
            Self::logarithmic(value)
        } else {
            Self::new(value)
        };
        smoother.set_time(spec.smoothing_ms, sample_rate);
        smoother
    }

    #[inline]
    fn encode(&self, value: f32) -> f64 {
        if self.log {
            (value.max(LOG_FLOOR) as f64).ln()
        } else {
            value as f64
        }
    }

    #[inline]
    fn decode(&self, value: f64) -> f32 {
        // f64 exp, then round: never above the target on the way up (an f32 exp of the
        // rounded log can be), so log smoothers stay monotonic.
        if self.log {
            value.exp() as f32
        } else {
            value as f32
        }
    }

    /// Sets the smoothing time; `ms <= 0` disables smoothing.
    pub fn set_time(&mut self, ms: f32, sample_rate: f64) {
        // Written so NaN or infinite times and rates mean "no smoothing", not a NaN state.
        let smoothing = ms > 0.0 && ms.is_finite() && sample_rate > 0.0 && sample_rate.is_finite();
        self.coefficient = if !smoothing {
            1.0
        } else {
            // Reaches ~63% of a step after `ms`. `-expm1(-x)` keeps the precision that
            // `1 - exp(-x)` loses for the small x of long times.
            -(-1.0 / (f64::from(ms) * 0.001 * sample_rate)).exp_m1()
        };
        self.log_decay = (1.0 - self.coefficient).ln();
    }

    /// Jumps to `value`. NaN and infinities are ignored (the smoother keeps its value).
    pub fn reset(&mut self, value: f32) {
        if !value.is_finite() {
            return;
        }
        self.target = self.encode(value);
        self.target_plain = if self.log {
            value.max(LOG_FLOOR)
        } else {
            value
        };
        self.current = self.target;
    }

    /// Moves toward `value` from now on (NaN and infinities are ignored). Cheap when the
    /// target is unchanged (Nova calls this for every parameter at every automation split).
    #[inline]
    pub fn set_target(&mut self, value: f32) {
        // NaN and infinities are ignored: once in the state they would never leave.
        if value == self.target_plain || !value.is_finite() {
            return;
        }
        self.target = self.encode(value);
        self.target_plain = if self.log {
            value.max(LOG_FLOOR)
        } else {
            value
        };
        // Without smoothing it jumps now, as `Ramp` does, so `is_settled` stays true.
        if self.coefficient == 1.0 {
            self.current = self.target;
        }
    }

    /// The next sample's value, moving one sample toward the target.
    #[inline]
    pub fn next_value(&mut self) -> f32 {
        if self.current == self.target {
            return self.target_plain;
        }
        let distance = self.target - self.current;
        // In f32 a one-pole filter stalls a few ULPs short of its target once the step
        // drops below the float resolution; snap so it actually settles.
        if distance.abs() <= self.snap_distance() {
            self.current = self.target;
            return self.target_plain;
        }
        // The distance shrinks by `1 - coefficient` per sample: the same recurrence
        // `fill` evaluates in closed form.
        self.current = self.target - distance * (1.0 - self.coefficient);
        self.decode(self.current)
    }

    /// The distance at which the smoother lands on its target.
    #[inline]
    fn snap_distance(&self) -> f64 {
        SNAP * self.target.abs().max(1.0)
    }

    /// Fills `out` with the next values: the same curve as calling
    /// [`next_value`](Self::next_value) per sample, evaluated in closed form so it has no
    /// per-sample branch and vectorizes. A log-domain smoother takes exact points (one
    /// `exp` each) spaced so that straight lines between them stay within 1e-4 of the
    /// value (the -80 dB it snaps at), and interpolates linearly between them.
    #[inline]
    pub fn fill(&mut self, out: &mut [f32]) {
        if self.current == self.target || out.is_empty() {
            out.fill(self.target_plain);
            return;
        }
        let distance = self.target - self.current;
        let snap = self.snap_distance();
        if distance.abs() <= snap {
            self.current = self.target;
            out.fill(self.target_plain);
            return;
        }
        let decay = 1.0 - self.coefficient;
        // Samples still moving: sample n moves while |distance| × decay^n > snap.
        let moving = if decay <= 0.0 {
            1
        } else {
            let steps = ((snap / distance.abs()).ln() / self.log_decay).ceil();
            if steps >= out.len() as f64 {
                out.len()
            } else {
                (steps as usize).max(1)
            }
        };
        let (curve, settled) = out.split_at_mut(moving);
        if self.log {
            fill_log_curve(curve, self.target, distance, decay, self.log_decay);
        } else {
            fill_linear_curve(curve, self.target, distance, decay);
        }
        settled.fill(self.target_plain);
        self.current = if settled.is_empty() {
            self.target - distance * decay.powi(moving as i32)
        } else {
            self.target
        };
    }

    /// The value now, without moving.
    pub fn current(&self) -> f32 {
        if self.current == self.target {
            self.target_plain
        } else {
            self.decode(self.current)
        }
    }

    /// The value it is moving toward (or rests at).
    pub fn target(&self) -> f32 {
        self.target_plain
    }

    /// Jumps to the target, ending any move in progress. For `Dsp::reset`: the host's
    /// reset clears the ramp but the parameter keeps its value.
    pub fn snap_to_target(&mut self) {
        self.current = self.target;
    }

    /// Whether it has reached its target.
    pub fn is_settled(&self) -> bool {
        self.current == self.target
    }
}

/// `out[n] = target - distance × decay^(n + 1)`: a one-pole curve in the value domain.
/// Four independent lanes (each stepping by decay⁴), so it vectorizes.
#[inline]
fn fill_linear_curve(out: &mut [f32], target: f64, distance: f64, decay: f64) {
    let decay2 = decay * decay;
    let decay4 = decay2 * decay2;
    let mut lanes = [
        distance * decay,
        distance * decay2,
        distance * decay2 * decay,
        distance * decay4,
    ];
    let mut chunks = out.chunks_exact_mut(4);
    for chunk in &mut chunks {
        for (sample, lane) in chunk.iter_mut().zip(&mut lanes) {
            *sample = (target - *lane) as f32;
            *lane *= decay4;
        }
    }
    for (sample, lane) in chunks.into_remainder().iter_mut().zip(&lanes) {
        *sample = (target - *lane) as f32;
    }
}

/// The same curve in the log domain: `out[n] = exp(target - distance × decay^(n + 1))`.
/// Exact at the end of each run of samples and linear in between. A chord over `h`
/// samples strays from the curve by at most `h² × curvature / 8` of the value, where
/// `curvature = ln²(decay) × |d| × (|d| + 1)` bounds `|v''| / v` for the remaining
/// log-domain distance `d` (which only shrinks); runs are as long as keeps that within
/// [`SNAP`], at most 16 samples. Monotonic, as the exact curve is.
#[inline]
fn fill_log_curve(out: &mut [f32], target: f64, distance: f64, decay: f64, log_decay: f64) {
    const MAX_RUN: usize = 16;
    let log_decay_squared = log_decay.powi(2);
    let mut distance = distance;
    let mut value = (target - distance).exp();
    let mut index = 0;
    while index < out.len() {
        let curvature = log_decay_squared * distance.abs() * (distance.abs() + 1.0);
        let run = if curvature * (MAX_RUN * MAX_RUN) as f64 <= 8.0 * SNAP {
            MAX_RUN
        } else {
            ((8.0 * SNAP / curvature).sqrt() as usize).clamp(1, MAX_RUN)
        }
        .min(out.len() - index);
        let end_distance = distance * decay.powi(run as i32);
        let end_value = (target - end_distance).exp();
        let step = (end_value - value) / run as f64;
        for (offset, sample) in out[index..index + run].iter_mut().enumerate() {
            *sample = if offset + 1 == run {
                end_value as f32
            } else {
                (value + step * (offset + 1) as f64) as f32
            };
        }
        distance = end_distance;
        value = end_value;
        index += run;
    }
}

/// Fixed-time ramp: reaches a new target in exactly the set time, in equal steps or,
/// from [`Ramp::multiplicative`], in equal ratios (even in octaves or decibels). Use it
/// where the length of a change matters: crossfades, gain changes that must finish within
/// a block count, click-free mutes.
#[derive(Debug, Clone, Copy)]
pub struct Ramp {
    current: f32,
    target: f32,
    /// Added per sample (linear) or multiplied by per sample (multiplicative).
    step: f64,
    remaining: u32,
    length: u32,
    multiplicative: bool,
}

impl Ramp {
    /// A linear ramp resting at `value`, with no length yet (a new target jumps until
    /// [`set_time`](Self::set_time) or [`set_length`](Self::set_length)).
    pub fn new(value: f32) -> Self {
        Self {
            current: value,
            target: value,
            step: 0.0,
            remaining: 0,
            length: 0,
            multiplicative: false,
        }
    }

    /// A ramp that moves in equal ratios. For positive values (Hz, linear gain); values
    /// below 1e-9 are treated as 1e-9.
    pub fn multiplicative(value: f32) -> Self {
        Self {
            multiplicative: true,
            ..Self::new(value.max(LOG_FLOOR))
        }
    }

    /// Ramp length; `ms <= 0` jumps straight to each target. Takes effect at the next
    /// `set_target`.
    pub fn set_time(&mut self, ms: f32, sample_rate: f64) {
        self.length =
            if !(ms > 0.0 && sample_rate > 0.0 && (f64::from(ms) * sample_rate).is_finite()) {
                0
            } else {
                (f64::from(ms) * 0.001 * sample_rate).round().max(1.0) as u32
            };
    }

    /// Ramp length in samples (0 jumps). Takes effect at the next `set_target`.
    pub fn set_length(&mut self, samples: u32) {
        self.length = samples;
    }

    /// Jumps to `value` with no ramp. NaN and infinities are ignored.
    pub fn reset(&mut self, value: f32) {
        if !value.is_finite() {
            return;
        }
        let value = self.legal(value);
        self.current = value;
        self.target = value;
        self.remaining = 0;
    }

    fn legal(&self, value: f32) -> f32 {
        if self.multiplicative {
            value.max(LOG_FLOOR)
        } else {
            value
        }
    }

    /// Starts a ramp from the current value. Setting the same target again does not
    /// restart it; NaN and infinities are ignored.
    #[inline]
    pub fn set_target(&mut self, value: f32) {
        if !value.is_finite() {
            return;
        }
        let value = self.legal(value);
        if value == self.target {
            return;
        }
        self.target = value;
        if self.length == 0 {
            self.current = value;
            self.remaining = 0;
        } else {
            self.remaining = self.length;
            self.step = if self.multiplicative {
                (value as f64 / self.current as f64).powf(1.0 / self.length as f64)
            } else {
                (value as f64 - self.current as f64) / self.length as f64
            };
        }
    }

    /// The next sample's value, one step along the ramp.
    #[inline]
    pub fn next_value(&mut self) -> f32 {
        if self.remaining > 0 {
            self.remaining -= 1;
            // The last step lands exactly on the target, whatever rounding did before.
            self.current = if self.remaining == 0 {
                self.target
            } else if self.multiplicative {
                (self.current as f64 * self.step) as f32
            } else {
                (self.current as f64 + self.step) as f32
            };
        }
        self.current
    }

    /// Moves `samples` ahead in one step and returns the value there: the same as calling
    /// [`Ramp::next_value`] `samples` times, up to rounding.
    pub fn skip(&mut self, samples: u32) -> f32 {
        if samples >= self.remaining {
            self.current = self.target;
            self.remaining = 0;
        } else if samples > 0 {
            self.remaining -= samples;
            self.current = if self.multiplicative {
                (self.current as f64 * self.step.powi(samples as i32)) as f32
            } else {
                (self.current as f64 + self.step * samples as f64) as f32
            };
        }
        self.current
    }

    /// Fills `out` with the next values.
    #[inline]
    pub fn fill(&mut self, out: &mut [f32]) {
        let mut index = 0;
        while index < out.len() && self.remaining > 0 {
            out[index] = self.next_value();
            index += 1;
        }
        out[index..].fill(self.current);
    }

    /// Multiplies `samples` by the next values: a click-free gain change. A settled ramp
    /// at 1 leaves them untouched.
    pub fn apply_gain(&mut self, samples: &mut [f32]) {
        let mut index = 0;
        while index < samples.len() && self.remaining > 0 {
            samples[index] *= self.next_value();
            index += 1;
        }
        if self.current != 1.0 {
            for sample in &mut samples[index..] {
                *sample *= self.current;
            }
        }
    }

    /// The value now, without moving.
    pub fn current(&self) -> f32 {
        self.current
    }

    /// The value it is ramping toward (or rests at).
    pub fn target(&self) -> f32 {
        self.target
    }

    /// Jumps to the target, ending any ramp in progress.
    pub fn snap_to_target(&mut self) {
        self.current = self.target;
        self.remaining = 0;
    }

    /// Whether it has reached its target.
    pub fn is_settled(&self) -> bool {
        self.remaining == 0
    }

    /// Samples left in the current ramp.
    pub fn remaining(&self) -> u32 {
        self.remaining
    }
}

/// A fixed-time ramp along a curve instead of a straight line:
/// with `rate_increases` it starts shallow and gets steeper (a fade-in that swells),
/// without it starts steep and flattens (a natural-sounding fade-out). `midpoint_db` sets
/// the bend: the level, relative to the step, the ramp has reached halfway through
/// (-40 dB by default; nearer 0 is straighter). Built for gain fades.
#[derive(Debug, Clone, Copy)]
pub struct LogRamp {
    current: f64,
    target: f64,
    source: f64,
    remaining: u32,
    length: u32,
    midpoint_gain: f64,
    rate_increases: bool,
    /// Curve state: `temp = temp × r + d` each sample, mapped from 0..1 onto source..target.
    temp: f64,
    r: f64,
    d: f64,
}

impl LogRamp {
    /// A ramp resting at `value`, with no length yet.
    pub fn new(value: f32) -> Self {
        Self {
            current: value as f64,
            target: value as f64,
            source: value as f64,
            remaining: 0,
            length: 0,
            midpoint_gain: 0.01,
            rate_increases: true,
            temp: 0.0,
            r: 1.0,
            d: 1.0,
        }
    }

    /// Sets the curve: the level halfway through, in dB below the target (must be < 0;
    /// other values are ignored), and whether the rate of change increases.
    pub fn set_curve(&mut self, midpoint_db: f32, rate_increases: bool) {
        if midpoint_db < 0.0 && midpoint_db.is_finite() {
            self.midpoint_gain = 10f64.powf(midpoint_db as f64 / 20.0);
        }
        self.rate_increases = rate_increases;
    }

    /// Ramp length; `ms <= 0` jumps. It also ends any ramp in progress at its target.
    pub fn set_time(&mut self, ms: f32, sample_rate: f64) {
        self.length =
            if !(ms > 0.0 && sample_rate > 0.0 && (f64::from(ms) * sample_rate).is_finite()) {
                0
            } else {
                (f64::from(ms) * 0.001 * sample_rate).floor() as u32
            };
        self.reset(self.target as f32);
    }

    /// Jumps to `value`. NaN and infinities are ignored.
    pub fn reset(&mut self, value: f32) {
        if !value.is_finite() {
            return;
        }
        self.current = value as f64;
        self.target = value as f64;
        self.remaining = 0;
    }

    /// Starts a ramp from the current value. The same target again doesn't restart it.
    pub fn set_target(&mut self, value: f32) {
        if !value.is_finite() || value as f64 == self.target {
            return;
        }
        if self.length == 0 {
            self.reset(value);
            return;
        }
        self.target = value as f64;
        self.source = self.current;
        self.remaining = self.length;
        // A geometric series that sums to 1 over the length.
        let bend = if self.rate_increases {
            self.midpoint_gain
        } else {
            1.0 - self.midpoint_gain
        };
        self.r = (1.0 / bend - 1.0).powf(2.0 / self.length as f64);
        let r_n = self.r.powi(self.length as i32);
        self.d = if (r_n - 1.0).abs() > f64::EPSILON {
            (self.r - 1.0) / (r_n - 1.0)
        } else {
            1.0 / self.length as f64
        };
        self.temp = 0.0;
    }

    /// The next sample's value, one step along the curve.
    pub fn next_value(&mut self) -> f32 {
        if self.remaining == 0 {
            return self.target as f32;
        }
        self.remaining -= 1;
        if self.remaining == 0 {
            self.current = self.target;
        } else {
            self.temp = self.temp * self.r + self.d;
            self.current = self.source + self.temp * (self.target - self.source);
        }
        self.current as f32
    }

    /// Moves `samples` ahead in one step and returns the value there.
    pub fn skip(&mut self, samples: u32) -> f32 {
        if samples >= self.remaining {
            self.reset(self.target as f32);
            return self.target as f32;
        }
        if samples > 0 {
            self.remaining -= samples;
            let r_n = self.r.powi(samples as i32);
            self.temp = self.temp * r_n
                + if (self.r - 1.0).abs() > f64::EPSILON {
                    self.d * (r_n - 1.0) / (self.r - 1.0)
                } else {
                    self.d * samples as f64
                };
            self.current = self.source + self.temp * (self.target - self.source);
        }
        self.current as f32
    }

    /// Fills `out` with the next values.
    pub fn fill(&mut self, out: &mut [f32]) {
        for value in out {
            *value = self.next_value();
        }
    }

    /// Multiplies `samples` by the next values.
    pub fn apply_gain(&mut self, samples: &mut [f32]) {
        for sample in samples {
            *sample *= self.next_value();
        }
    }

    /// The value now, without moving.
    pub fn current(&self) -> f32 {
        self.current as f32
    }

    /// The value it is ramping toward (or rests at).
    pub fn target(&self) -> f32 {
        self.target as f32
    }

    /// Jumps to the target, ending any ramp in progress.
    pub fn snap_to_target(&mut self) {
        self.current = self.target;
        self.remaining = 0;
    }

    /// Whether it has reached its target.
    pub fn is_settled(&self) -> bool {
        self.remaining == 0
    }
}

/// One parameter's smoother, as plugin.toml `smoothing` and `smoothing_ms` describe it:
/// what `Block::smoothed` runs. Exponential is a [`Smoother`] (log-domain for log
/// tapers); linear and multiplicative are a [`Ramp`] of exactly `smoothing_ms`.
#[derive(Debug, Clone, Copy)]
pub enum ParamSmoother {
    /// `smoothing = "exponential"`.
    Exponential(Smoother),
    /// `smoothing = "linear"` or `"multiplicative"`.
    Ramp(Ramp),
}

impl ParamSmoother {
    /// The smoother `spec` declares, resting at `value`.
    pub fn for_param(spec: &crate::ParamSpec, value: f32, sample_rate: f64) -> Self {
        let ramp = match spec.smoothing {
            crate::Smoothing::Exponential => {
                return Self::Exponential(Smoother::for_param(spec, value, sample_rate));
            }
            crate::Smoothing::Linear => Ramp::new(value),
            crate::Smoothing::Multiplicative => Ramp::multiplicative(value),
        };
        let mut ramp = ramp;
        ramp.set_time(spec.smoothing_ms, sample_rate);
        Self::Ramp(ramp)
    }

    /// Moves toward `value` from now on.
    #[inline]
    pub fn set_target(&mut self, value: f32) {
        match self {
            Self::Exponential(smoother) => smoother.set_target(value),
            Self::Ramp(ramp) => ramp.set_target(value),
        }
    }

    /// Jumps to `value`.
    pub fn reset(&mut self, value: f32) {
        match self {
            Self::Exponential(smoother) => smoother.reset(value),
            Self::Ramp(ramp) => ramp.reset(value),
        }
    }

    /// The next sample's value, moving one sample toward the target.
    #[inline]
    pub fn next_value(&mut self) -> f32 {
        match self {
            Self::Exponential(smoother) => smoother.next_value(),
            Self::Ramp(ramp) => ramp.next_value(),
        }
    }

    /// Fills `out` with the next values, as [`next_value`](Self::next_value) per sample.
    #[inline]
    pub fn fill(&mut self, out: &mut [f32]) {
        match self {
            Self::Exponential(smoother) => smoother.fill(out),
            Self::Ramp(ramp) => ramp.fill(out),
        }
    }

    /// The value now, without moving.
    pub fn current(&self) -> f32 {
        match self {
            Self::Exponential(smoother) => smoother.current(),
            Self::Ramp(ramp) => ramp.current(),
        }
    }

    /// The value it is moving toward (or rests at).
    pub fn target(&self) -> f32 {
        match self {
            Self::Exponential(smoother) => smoother.target(),
            Self::Ramp(ramp) => ramp.target(),
        }
    }

    /// Jumps to the target, ending any move in progress.
    pub fn snap_to_target(&mut self) {
        match self {
            Self::Exponential(smoother) => smoother.snap_to_target(),
            Self::Ramp(ramp) => ramp.snap_to_target(),
        }
    }

    /// Whether it has reached its target.
    pub fn is_settled(&self) -> bool {
        match self {
            Self::Exponential(smoother) => smoother.is_settled(),
            Self::Ramp(ramp) => ramp.is_settled(),
        }
    }
}

#[cfg(test)]
mod tests;
