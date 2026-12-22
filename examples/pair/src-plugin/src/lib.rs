//! Nova Pair: two plugins from one crate.
//!
//! plugin.toml lists a `[bundle]` of `trim` and `balance`; each has its own plugin.toml in
//! its directory, and its bindings in `nova_generated::trim` / `nova_generated::balance`.
//! `export_plugins!` puts both behind one CLAP entry, so one bundle per format lists both.

nova::include_generated!();

use nova::prelude::{Block, Dsp, DspContext, Smoother, db_to_gain};

/// The `trim` plugin.
#[derive(Debug)]
pub struct Trim {
    /// The linear gain, smoothed after the dB conversion.
    gain: Smoother,
    ramp: Vec<f32>,
}

impl Dsp for Trim {
    type Sample = f32;

    fn new(context: &DspContext, params: &[f32]) -> Self {
        use nova_generated::trim::param_index as p;
        Self {
            gain: Smoother::for_param(
                &nova_generated::trim::PARAMS[p::GAIN],
                db_to_gain(params[p::GAIN]),
                context.sample_rate,
            ),
            ramp: vec![0.0; context.max_block],
        }
    }

    // The dB conversion runs when the gain changes, not every block.
    fn param_changed(&mut self, index: usize, value: f32) {
        if index == nova_generated::trim::param_index::GAIN {
            self.gain.set_target(db_to_gain(value));
        }
    }

    fn process(&mut self, block: &mut Block<'_>) {
        let ramp = &mut self.ramp[..block.len()];
        self.gain.fill(ramp);
        for channel in 0..block.channel_count() {
            if let Some(samples) = block.channel_mut(channel) {
                for (sample, gain) in samples.iter_mut().zip(ramp.iter()) {
                    *sample *= gain;
                }
            }
        }
    }

    fn reset(&mut self) {
        self.gain.snap_to_target();
    }
}

/// The `balance` plugin: turns one stereo side down (full left at -1, full right at +1).
#[derive(Debug)]
pub struct Balance {
    /// The balance at every frame of the block, smoothed by Nova.
    ramp: Vec<f32>,
}

impl Balance {
    /// The left and right gains for a balance in -1..=1.
    pub fn gains(balance: f32) -> (f32, f32) {
        let balance = balance.clamp(-1.0, 1.0);
        ((1.0 - balance).min(1.0), (1.0 + balance).min(1.0))
    }
}

impl Dsp for Balance {
    type Sample = f32;

    fn new(context: &DspContext, _params: &[f32]) -> Self {
        Self {
            ramp: vec![0.0; context.max_block],
        }
    }

    fn process(&mut self, block: &mut Block<'_>) {
        use nova_generated::balance::param_index as p;
        let ramp = &mut self.ramp[..block.len()];
        block.fill_smoothed(p::BALANCE, ramp);
        for channel in 0..block.channel_count().min(2) {
            if let Some(samples) = block.channel_mut(channel) {
                for (sample, balance) in samples.iter_mut().zip(ramp.iter()) {
                    let (left, right) = Self::gains(*balance);
                    *sample *= if channel == 0 { left } else { right };
                }
            }
        }
    }
}

nova::export_plugins!(trim => Trim, balance => Balance);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balance_turns_one_side_down() {
        assert_eq!(Balance::gains(0.0), (1.0, 1.0));
        assert_eq!(Balance::gains(-1.0), (1.0, 0.0));
        assert_eq!(Balance::gains(0.5), (0.5, 1.0));
        assert_eq!(Balance::gains(4.0), (0.0, 1.0));
    }
}
