//! A widener: mid/side width for stereo input, and for mono input a short-delay
//! (Haas-style) decorrelation that turns one channel into two. The input layout comes
//! from `Block::input_channel_count`; the output is always stereo.
//!
//! It also shows double-precision processing: `type Sample = f64` offers hosts 64-bit
//! buffers (32-bit hosts are converted at the boundary).

nova_plugin::include_generated!();

use nova_generated::param_index as p;
use nova_plugin::{Block, Dsp, DspContext};

/// The plugin.
#[derive(Debug)]
pub struct Widener {
    sample_rate: f64,
    /// A short f64 delay line for the mono spread, as long as the longest spread.
    delay: Vec<f64>,
    write: usize,
}

impl Widener {
    fn delayed(&self, samples: f64) -> f64 {
        let len = self.delay.len();
        let samples = samples.clamp(0.0, (len - 2) as f64);
        let whole = samples as usize;
        let fraction = samples - whole as f64;
        let at = |back: usize| self.delay[(self.write + len - 1 - back) % len];
        at(whole) + (at(whole + 1) - at(whole)) * fraction
    }
}

impl Dsp for Widener {
    type Sample = f64;

    fn new(context: &DspContext, _params: &[f32]) -> Self {
        let longest = nova_generated::PARAMS[p::SPREAD].max * 0.001 * context.sample_rate;
        Self {
            sample_rate: context.sample_rate,
            // Two more samples for the interpolation around the longest spread.
            delay: vec![0.0; longest.ceil() as usize + 2],
            write: 0,
        }
    }

    fn process(&mut self, block: &mut Block<'_, f64>) {
        let mono_in = block.input_channel_count() == 1;
        for frame in 0..block.len() {
            // Smoothed per sample: a moving width or spread doesn't zip.
            let width = f64::from(block.smoothed(p::WIDTH)) * 0.01;
            let spread = f64::from(block.smoothed(p::SPREAD)) * 0.001 * self.sample_rate;
            let (left, right) = if mono_in {
                // One channel in: the right side hears it a few ms later.
                let x = block.input(0).map_or(0.0, |input| input[frame]);
                self.delay[self.write] = x;
                self.write = (self.write + 1) % self.delay.len();
                (x, self.delayed(spread))
            } else {
                let l = block.input(0).map_or(0.0, |input| input[frame]);
                let r = block.input(1).map_or(l, |input| input[frame]);
                (l, r)
            };
            let mid = (left + right) * 0.5;
            let side = (left - right) * 0.5 * width;
            if let Some((out_left, out_right)) = block.stereo_mut() {
                out_left[frame] = mid + side;
                out_right[frame] = mid - side;
            }
        }
    }

    fn reset(&mut self) {
        self.delay.fill(0.0);
    }
}

nova_plugin::export_plugin!(Widener);
