//! A stereo ping-pong delay with damping in the feedback path and a slow tape-like drift.

nova::include_generated!();

use nova::plugin::dsp::{DelayLine, Lfo, LfoShape, OnePole};
use nova::prelude::{Block, Dsp, DspContext, Tail};
use nova_generated::param_index as p;

/// Longest delay plus headroom for drift and interpolation.
const MAX_DELAY_SECONDS: f32 = 2.1;
/// Drift modulates the delay time by up to this many seconds.
const DRIFT_DEPTH_SECONDS: f32 = 0.004;
const DRIFT_RATE_HZ: f32 = 0.35;

/// The plugin.
#[derive(Debug)]
pub struct SpaceDelay {
    lines: [DelayLine; 2],
    sample_rate: f64,
    /// Every control at each frame of the block, smoothed by Nova.
    controls: Controls,
    /// The feedback and the delay time (in ms) at the end of the last block, for the tail.
    feedback: f32,
    time_ms: f32,
    /// Damping: a low-pass in each feedback path, so every repeat is darker.
    lowpass: [OnePole; 2],
    /// Tape-like drift of the delay time.
    lfo: Lfo,
}

/// One block of each smoothed control, `max_block` long.
#[derive(Debug)]
struct Controls {
    time_ms: Vec<f32>,
    feedback: Vec<f32>,
    mix: Vec<f32>,
    spread: Vec<f32>,
    damping: Vec<f32>,
    drift: Vec<f32>,
}

impl Controls {
    fn new(max_block: usize) -> Self {
        let ramp = || vec![0.0; max_block];
        Self {
            time_ms: ramp(),
            feedback: ramp(),
            mix: ramp(),
            spread: ramp(),
            damping: ramp(),
            drift: ramp(),
        }
    }

    fn fill(&mut self, block: &mut Block<'_>) {
        let frames = block.len();
        block.fill_smoothed(p::TIME, &mut self.time_ms[..frames]);
        block.fill_smoothed(p::FEEDBACK, &mut self.feedback[..frames]);
        block.fill_smoothed(p::MIX, &mut self.mix[..frames]);
        block.fill_smoothed(p::SPREAD, &mut self.spread[..frames]);
        block.fill_smoothed(p::DAMPING, &mut self.damping[..frames]);
        block.fill_smoothed(p::DRIFT, &mut self.drift[..frames]);
    }
}

/// Gentle saturation for the feedback path (a rational tanh approximation, scaled):
/// within 3 % of linear below 0.5, bounded at ±1.5, so repeats can never run away. The
/// input itself is never clipped.
#[inline]
fn soft_clip(x: f32) -> f32 {
    const SCALE: f32 = 1.5;
    let x = (x / SCALE).clamp(-3.0, 3.0);
    SCALE * x * (27.0 + x * x) / (27.0 + 9.0 * x * x)
}

impl SpaceDelay {
    fn set_damping(&mut self, cutoff: f32) {
        for lowpass in &mut self.lowpass {
            lowpass.set(cutoff, self.sample_rate);
        }
    }

    /// Processes one stretch in place. `right` is `None` for mono, where spread is ignored.
    /// `damping_moving` recomputes the low-passes' coefficient (an `exp`) at every frame.
    fn run(&mut self, left: &mut [f32], mut right: Option<&mut [f32]>, damping_moving: bool) {
        let max_delay = (self.lines[0].capacity() - 3) as f32;
        let stereo = right.is_some();
        let sample_rate = self.sample_rate as f32;
        for index in 0..left.len() {
            let in_l = left[index];
            let in_r = right.as_deref().map_or(in_l, |r| r[index]);
            let time = self.controls.time_ms[index] * 0.001 * sample_rate;
            let feedback = self.controls.feedback[index];
            let mix = self.controls.mix[index];
            let spread = if stereo {
                self.controls.spread[index]
            } else {
                0.0
            };
            if damping_moving {
                self.set_damping(self.controls.damping[index]);
            }
            let drift = self.controls.drift[index] * DRIFT_DEPTH_SECONDS * sample_rate;
            let wobble = self.lfo.next_sample();
            // The two sides drift in opposite directions, which widens the image.
            let delay_l = (time + drift * wobble).clamp(1.0, max_delay);
            let delay_r = (time - drift * wobble).clamp(1.0, max_delay);
            // A delay of d reads the sample pushed d - 1 samples ago (0 is the latest).
            let wet_l = self.lines[0].read_linear(delay_l - 1.0);
            let wet_r = self.lines[1].read_linear(delay_r - 1.0);

            let damped_l = self.lowpass[0].low_pass(wet_l);
            let damped_r = self.lowpass[1].low_pass(wet_r);
            let fb_l = feedback * ((1.0 - spread) * damped_l + spread * damped_r);
            let fb_r = feedback * ((1.0 - spread) * damped_r + spread * damped_l);
            // At full spread the input enters on the left only and every repeat crosses
            // over: a ping-pong. At zero spread each side echoes on itself.
            let mono_in = 0.5 * (in_l + in_r);
            let feed_l = in_l + (mono_in - in_l) * spread;
            let feed_r = in_r * (1.0 - spread);
            self.lines[0].push(feed_l + soft_clip(fb_l));
            self.lines[1].push(feed_r + soft_clip(fb_r));

            left[index] = in_l + (wet_l - in_l) * mix;
            if let Some(right) = right.as_deref_mut() {
                right[index] = in_r + (wet_r - in_r) * mix;
            }
        }
    }
}

impl Dsp for SpaceDelay {
    type Sample = f32;

    fn new(context: &DspContext, params: &[f32]) -> Self {
        let sr = context.sample_rate;
        let max_delay = (f64::from(MAX_DELAY_SECONDS) * sr).ceil() as usize;
        let mut lfo = Lfo::new(LfoShape::Sine);
        lfo.set_rate(DRIFT_RATE_HZ, sr);
        Self {
            lines: [DelayLine::new(max_delay), DelayLine::new(max_delay)],
            sample_rate: sr,
            controls: Controls::new(context.max_block),
            feedback: params[p::FEEDBACK],
            time_ms: params[p::TIME],
            lowpass: [OnePole::new(params[p::DAMPING], sr); 2],
            lfo,
        }
    }

    // Where a settled damping lands (a loaded state included); while it glides there,
    // `run` follows the smoothed value.
    fn param_changed(&mut self, index: usize, value: f32) {
        if index == p::DAMPING {
            self.set_damping(value);
        }
    }

    fn process(&mut self, block: &mut Block<'_>) {
        let frames = block.len();
        if frames == 0 {
            return;
        }
        // Read before the fill moves the smoother on.
        let damping_moving = block.is_smoothing(p::DAMPING);
        self.controls.fill(block);
        if let Some((left, right)) = block.stereo_mut() {
            self.run(left, Some(right), damping_moving);
        } else if let Some(mono) = block.channel_mut(0) {
            self.run(mono, None, damping_moving);
        }
        self.feedback = self.controls.feedback[frames - 1];
        self.time_ms = self.controls.time_ms[frames - 1];
    }

    /// Repeats until they fall 80 dB below the input (feedback^n = 1e-4), one delay time
    /// apart. Finite: plugin.toml caps the feedback at 0.95.
    fn tail(&self) -> Tail {
        let repeats = if self.feedback <= 1.0e-3 {
            1.0
        } else {
            (1.0e-4_f32).ln() / self.feedback.ln() + 1.0
        };
        let delay = (self.time_ms * 0.001 + DRIFT_DEPTH_SECONDS) * self.sample_rate as f32;
        Tail::Samples((repeats * delay).min(u32::MAX as f32 / 2.0) as u32)
    }

    fn reset(&mut self) {
        for line in &mut self.lines {
            line.reset();
        }
        for lowpass in &mut self.lowpass {
            lowpass.reset();
        }
        self.lfo.set_phase(0.0);
    }
}

nova::export_plugin!(SpaceDelay);
