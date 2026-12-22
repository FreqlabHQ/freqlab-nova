//! A spectral gate on `nova_dsp::StftHelper`: 2048-sample Hann frames every 512 samples,
//! zero-padded to a 4096-point FFT so the gate's ringing doesn't wrap around the frame.
//! Bins below the threshold or above the cutoff are silenced; the STFT's delay is reported
//! to the host as latency.

nova::include_generated!();

use nova::plugin::dsp::{Complex32, StftHelper, Window};
use nova::prelude::{Block, Dsp, DspContext, db_to_gain};
use nova_generated::param_index as p;

/// Frame size and hop.
const SIZE: usize = 2048;
const HOP: usize = SIZE / 4;

/// The plugin.
#[derive(Debug)]
pub struct Spectral {
    stft: StftHelper,
    sample_rate: f64,
}

impl Dsp for Spectral {
    type Sample = f32;

    fn new(context: &DspContext, _params: &[f32]) -> Self {
        Self {
            stft: StftHelper::new(context.channels, 0, SIZE, HOP, 1, Window::Hann),
            sample_rate: context.sample_rate,
        }
    }

    fn process(&mut self, block: &mut Block<'_>) {
        // A full-scale sine filling one bin reads `SIZE / 4` (Hann's coherent gain of a
        // half, times half the frame), so the threshold is relative to that.
        let threshold = db_to_gain(block.param(p::THRESHOLD)) * (SIZE / 4) as f32;
        let cutoff_bin = (f64::from(block.param(p::CUTOFF)) / self.sample_rate
            * self.stft.fft_size() as f64) as usize;
        let gate = |_: usize, spectrum: &mut [Complex32]| {
            for (bin, value) in spectrum.iter_mut().enumerate() {
                if bin > cutoff_bin || value.norm() < threshold {
                    *value = Default::default();
                }
            }
        };
        // plugin.toml takes the default layouts: stereo, or mono on a mono track.
        if let Some((left, right)) = block.stereo_mut() {
            self.stft.process_channels(&mut [left, right], gate);
        } else if let Some(mono) = block.channel_mut(0) {
            self.stft.process_channels(&mut [mono], gate);
        }
    }

    /// The STFT delays everything by one frame.
    fn latency(&self) -> u32 {
        self.stft.latency()
    }

    fn reset(&mut self) {
        self.stft.reset();
    }
}

nova::export_plugin!(Spectral);
