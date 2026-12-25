//! A sidechain compressor: turns the main signal down while the sidechain, an extra input
//! bus declared in plugin.toml, is loud.

nova::include_generated!();

use nova::plugin::dsp::{Compressor, CompressorSettings};
use nova::prelude::{Block, Dsp, DspContext};
use nova_generated::{bus, param_index as p};

/// `nova_dsp::Compressor` does the detection and gain computing; the plugin routes the
/// signals.
#[derive(Debug)]
pub struct Ducker {
    sample_rate: f64,
    compressor: Compressor,
}

impl Ducker {
    /// The current gain reduction in dB, for tests and meters.
    pub fn reduction_db(&self) -> f32 {
        self.compressor.reduction_db()
    }
}

impl Dsp for Ducker {
    type Sample = f32;

    // Compressed session state (Nova's NOVAZ chunk); old plain chunks still load.
    const COMPRESS_STATE: bool = true;

    /// The compressor's static curves, for hosts that draw them (AAX): hard knee, no
    /// makeup gain.
    fn response_curve(
        kind: nova::plugin::CurveKind,
        params: &[f32],
        x: &[f32],
        y: &mut [f32],
    ) -> bool {
        let (threshold, ratio) = (params[p::THRESHOLD], params[p::RATIO]);
        let reduction = |input: f32| (input - threshold).max(0.0) * (1.0 - 1.0 / ratio);
        for (input, out) in x.iter().zip(y.iter_mut()) {
            *out = match kind {
                nova::plugin::CurveKind::Dynamics => input - reduction(*input),
                nova::plugin::CurveKind::GainReduction => reduction(*input),
                // An EQ curve, or a kind added since: nothing to draw.
                _ => return false,
            };
        }
        true
    }

    fn new(context: &DspContext, _params: &[f32]) -> Self {
        Self {
            sample_rate: context.sample_rate,
            compressor: Compressor::new(context.sample_rate),
        }
    }

    fn process(&mut self, block: &mut Block<'_>) {
        self.compressor.set(
            CompressorSettings {
                threshold_db: block.param(p::THRESHOLD),
                ratio: block.param(p::RATIO),
                knee_db: 0.0,
                attack_ms: block.param(p::ATTACK),
                release_ms: block.param(p::RELEASE),
                makeup_db: 0.0,
            },
            self.sample_rate,
        );
        let listen = block.bool(p::LISTEN);
        let main_channels = block.channel_count();
        for index in 0..block.len() {
            // Detect on the louder sidechain channel.
            let mut side = 0.0_f32;
            for channel in 0..2 {
                if let Some(samples) = block.aux_input(bus::SIDECHAIN, channel) {
                    side = side.max(samples[index].abs());
                }
            }
            let gain = self.compressor.next_gain(side);
            for channel in 0..main_channels {
                let side_sample = block
                    .aux_input(bus::SIDECHAIN, channel.min(1))
                    .map_or(0.0, |samples| samples[index]);
                if let Some(samples) = block.channel_mut(channel) {
                    samples[index] = if listen {
                        side_sample
                    } else {
                        samples[index] * gain
                    };
                }
            }
        }
        // The host's meter (a read-only parameter, clamped to its range). Dropped when the
        // queue is full; the next block sends another.
        block.set_output(p::REDUCTION, self.compressor.reduction_db());
    }

    fn reset(&mut self) {
        self.compressor.reset();
    }
}

nova::export_plugin!(Ducker);
