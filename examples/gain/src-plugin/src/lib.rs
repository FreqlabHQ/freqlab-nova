//! The smallest Nova plugin. Parameters and signals come from plugin.toml; this file is
//! only the DSP.

nova::include_generated!();

use nova::prelude::{Block, Dsp, DspContext, Smoother, db_to_gain};
use nova_generated::param_index as p;

/// The plugin.
#[derive(Debug)]
pub struct Gain {
    gain: Smoother,
    /// One block of smoothed gain, shared by every channel.
    ramp: Vec<f32>,
}

impl Dsp for Gain {
    type Sample = f32;

    fn new(context: &DspContext, params: &[f32]) -> Self {
        let gain = Smoother::for_param(
            &nova_generated::PARAMS[p::GAIN],
            db_to_gain(params[p::GAIN]),
            context.sample_rate,
        );
        Self {
            gain,
            ramp: vec![0.0; context.max_block],
        }
    }

    // The dB conversion runs when the gain changes, not every block.
    fn param_changed(&mut self, index: usize, value: f32) {
        if index == p::GAIN {
            self.gain.set_target(db_to_gain(value));
        }
    }

    fn process(&mut self, block: &mut Block<'_>) {
        // Settled: one gain for the whole block, no ramp to fill.
        if self.gain.is_settled() {
            let gain = self.gain.current();
            for channel in 0..block.channel_count() {
                if let Some(samples) = block.channel_mut(channel) {
                    for sample in samples.iter_mut() {
                        *sample *= gain;
                    }
                }
            }
            return;
        }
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

nova::export_plugin!(Gain);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_bindings_match_plugin_toml() {
        assert_eq!(nova_generated::PLUGIN.id, "com.freqlab.nova-gain");
        assert_eq!(nova_generated::PARAMS[p::GAIN].unit, "dB");
        assert!(nova_generated::PARAMS[p::BYPASS].bypass);
        assert_eq!(nova_generated::SIGNALS.len(), 4);
    }

    #[test]
    fn only_debug_builds_know_where_the_source_tree_is() {
        // The dev log folder is a path on the developer's machine: a release binary
        // must not carry it.
        assert_eq!(
            crate::__NOVA_DEV_LOG_DIRECTORY.is_some(),
            cfg!(debug_assertions)
        );
    }

    #[test]
    fn a_reset_in_the_middle_of_a_gain_change_lands_on_the_new_gain() {
        use nova::plugin::offline::OfflineRunner;
        let mut runner = OfflineRunner::<Gain>::new(&nova_generated::PLUGIN, 48_000.0, 16, 1);
        runner.set_param("gain", -12.0);
        // One short block: the smoother has only started toward -12 dB.
        runner.process_block(&mut [vec![1.0; 16]], &[]);
        runner.reset();
        let mut block = [vec![1.0; 16]];
        runner.process_block(&mut block, &[]);
        assert_eq!(block[0], [db_to_gain(-12.0); 16]);
    }
}
