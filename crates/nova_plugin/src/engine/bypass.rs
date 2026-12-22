//! The bypass crossfade: to the dry input (delayed by the reported latency) for effects,
//! to silence for instruments.

use super::Buses;
use super::buffers::DryDelay;
use crate::info::PluginInfo;
use crate::plugin_dsp::fill_from_input;
use crate::sample::Sample;

const FADE_MS: f32 = 10.0;

pub(super) struct Bypass<S: Sample> {
    /// The bypass parameter, if the plugin declares one.
    index: Option<usize>,
    /// How much of the output is the dry signal: 0 (processed) to 1 (bypassed).
    mix: f32,
    /// How far `mix` moves per sample.
    step: f32,
    dry: Vec<Vec<S>>,
    delay: DryDelay<S>,
    is_instrument: bool,
}

/// `mix` one sample closer to `target`.
#[inline(always)]
fn next_mix(mix: f32, target: f32, step: f32) -> f32 {
    if mix < target {
        (mix + step).min(target)
    } else {
        (mix - step).max(target)
    }
}

impl<S: Sample> Bypass<S> {
    /// `dry` is one block of the main bus's shape; `values` are the starting parameter
    /// values (a plugin created bypassed starts bypassed, without a fade).
    pub(super) fn new(
        info: &PluginInfo,
        values: &[f32],
        dry: Vec<Vec<S>>,
        latency: usize,
        sample_rate: f64,
    ) -> Self {
        let index = info.bypass_index();
        let bypassed = index.is_some_and(|index| values[index] >= 0.5);
        Self {
            index,
            mix: if bypassed { 1.0 } else { 0.0 },
            step: 1.0 / (f64::from(FADE_MS) * 0.001 * sample_rate).max(1.0) as f32,
            delay: DryDelay::new(dry.len(), latency),
            dry,
            is_instrument: info.is_instrument(),
        }
    }

    /// Forgets the delayed dry signal.
    pub(super) fn clear(&mut self) {
        self.delay.clear();
    }

    pub(super) fn apply(&mut self, buses: &mut Buses<S>, values: &[f32], frames: usize) {
        let target = match self.index {
            Some(index) if values[index] >= 0.5 => 1.0,
            _ => 0.0,
        };
        let settled = target == 0.0 && self.mix == 0.0;
        // The DSP can't write `main_in`, so the dry signal is copied from it only when it
        // is heard, or when a latency delay line has to keep running so it is ready
        // (and in time) when bypass engages.
        if !self.is_instrument && (!settled || self.delay.is_active()) {
            fill_from_input(&mut self.dry, &buses.main_in, frames);
            self.delay.process(&mut self.dry, frames);
        }
        if settled {
            return;
        }
        let (start_mix, step) = (self.mix, self.step);
        // Extra outputs fade to silence along the same ramp.
        for bus in &mut buses.aux_out {
            for channel in bus.iter_mut() {
                let mut mix = start_mix;
                for sample in &mut channel[..frames] {
                    mix = next_mix(mix, target, step);
                    *sample = if mix >= 1.0 {
                        S::ZERO
                    } else {
                        *sample * S::from_f32(1.0 - mix)
                    };
                }
            }
        }
        for (channel, work) in buses.work.iter_mut().enumerate() {
            let mut mix = start_mix;
            let dry = &self.dry[channel];
            for (index, sample) in work[..frames].iter_mut().enumerate() {
                mix = next_mix(mix, target, step);
                let dry_sample = if self.is_instrument {
                    S::ZERO
                } else {
                    dry[index]
                };
                // Fully bypassed: the dry signal alone, so a NaN from the DSP (NaN × 0 is
                // still NaN) can't get through.
                *sample = if mix >= 1.0 {
                    dry_sample
                } else {
                    *sample * S::from_f32(1.0 - mix) + dry_sample * S::from_f32(mix)
                };
            }
            // Every channel walks the same ramp; the last one leaves it for the next block.
            if channel + 1 == self.dry.len() {
                self.mix = mix;
            }
        }
    }
}
