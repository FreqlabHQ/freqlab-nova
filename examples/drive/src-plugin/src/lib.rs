//! Soft, hard or folding saturation with a tone control. The point of the example is its
//! editor, an image skin (`src-gui`).

nova::include_generated!();

use nova::plugin::ChoiceParam;
use nova::plugin::dsp::OnePole;
use nova::prelude::{Block, Dsp, DspContext, Smoother, db_to_gain};
use nova_generated::param_index as p;

/// How the drive stage bends the signal: plugin.toml's `mode` choices.
pub use nova_generated::choice::Mode;

impl Mode {
    /// The shaped sample: every curve passes through 0 with unit slope and stays in -1..1.
    pub fn shape(self, x: f32) -> f32 {
        match self {
            Self::Soft => x.tanh(),
            Self::Hard => x.clamp(-1.0, 1.0),
            // Folds back past ±π/2 instead of flattening.
            Self::Fold => x.sin(),
        }
    }
}

/// The plugin.
#[derive(Debug)]
pub struct Drive {
    sample_rate: f64,
    /// The two levels as linear gains, smoothed after the dB conversion
    /// (`Block::smoothed` would smooth the dB).
    drive: Smoother,
    output: Smoother,
    /// Drive, output and mix at every frame of the block, shared by every channel.
    ramps: [Vec<f32>; 3],
    mode: Mode,
    /// One tone filter per channel (the default layouts: stereo or mono).
    tone: [OnePole; 2],
}

impl Dsp for Drive {
    type Sample = f32;

    fn new(context: &DspContext, params: &[f32]) -> Self {
        let sr = context.sample_rate;
        let spec = |index: usize| &nova_generated::PARAMS[index];
        Self {
            sample_rate: sr,
            drive: Smoother::for_param(spec(p::DRIVE), db_to_gain(params[p::DRIVE]), sr),
            output: Smoother::for_param(spec(p::OUTPUT), db_to_gain(params[p::OUTPUT]), sr),
            ramps: std::array::from_fn(|_| vec![0.0; context.max_block]),
            mode: Mode::from_plain(params[p::MODE]),
            tone: [OnePole::new(params[p::TONE], sr); 2],
        }
    }

    // Conversions and the filter coefficient run when a value changes, not every block.
    fn param_changed(&mut self, index: usize, value: f32) {
        match index {
            p::DRIVE => self.drive.set_target(db_to_gain(value)),
            p::OUTPUT => self.output.set_target(db_to_gain(value)),
            p::MODE => self.mode = Mode::from_plain(value),
            p::TONE => {
                for filter in &mut self.tone {
                    filter.set(value, self.sample_rate);
                }
            }
            _ => {}
        }
    }

    fn process(&mut self, block: &mut Block<'_>) {
        let frames = block.len();
        let [drive, output, wet] = &mut self.ramps;
        self.drive.fill(&mut drive[..frames]);
        self.output.fill(&mut output[..frames]);
        // The mix is used as the parameter gives it: Nova smooths it.
        block.fill_smoothed(p::MIX, &mut wet[..frames]);
        let mode = self.mode;
        for (channel, filter) in (0..block.channel_count()).zip(self.tone.iter_mut()) {
            if let Some(samples) = block.channel_mut(channel) {
                for (frame, sample) in samples.iter_mut().enumerate() {
                    let shaped = filter.low_pass(mode.shape(*sample * drive[frame]));
                    *sample = (*sample * (1.0 - wet[frame]) + shaped * wet[frame]) * output[frame];
                }
            }
        }
    }

    fn reset(&mut self) {
        self.drive.snap_to_target();
        self.output.snap_to_target();
        for filter in &mut self.tone {
            filter.reset();
        }
    }
}

nova::export_plugin!(Drive);
