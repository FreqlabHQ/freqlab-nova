//! A gain plugin whose editor is plain C++ (`cpp/`), written against the C ABI in
//! `crates/nova_plugin/include/nova_editor.h` and compiled by `build.rs`.

nova::include_generated!();

use nova::prelude::{Block, Dsp, DspContext, Message, Smoother, db_to_gain, message_tag};
use nova_generated::param_index as p;

/// A block's output peak (linear), sent to the editor.
const LEVEL: u32 = message_tag("level");

/// The plugin.
#[derive(Debug)]
pub struct NativeGainCpp {
    gain: Smoother,
    ramp: Vec<f32>,
}

impl Dsp for NativeGainCpp {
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
        let ramp = &mut self.ramp[..block.len()];
        self.gain.fill(ramp);
        let mut peak = 0.0_f32;
        for channel in 0..block.channel_count() {
            if let Some(samples) = block.channel_mut(channel) {
                for (sample, gain) in samples.iter_mut().zip(ramp.iter()) {
                    *sample *= gain;
                    peak = peak.max(sample.abs());
                }
            }
        }
        // Dropped when the queue is full (no editor draining it); the next block sends
        // another.
        block.send_to_editor(Message::new(LEVEL, &[peak]));
    }

    fn reset(&mut self) {
        self.gain.snap_to_target();
    }

    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    fn editor() -> Option<Box<dyn nova::plugin::Editor>> {
        // SAFETY: cpp/editor.cpp returns a static `nova_editor` that follows the header.
        let editor = unsafe { nova::plugin::CEditor::from_raw(nova_native_gain_cpp_editor()) }?;
        Some(Box::new(editor))
    }
}

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
unsafe extern "C" {
    /// The C++ editor (cpp/editor.cpp).
    fn nova_native_gain_cpp_editor() -> *const nova::plugin::native_editor::c_abi::NovaEditor;
}

nova::export_plugin!(NativeGainCpp);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_bindings_match_plugin_toml() {
        assert_eq!(
            nova_generated::PLUGIN.id,
            "com.freqlab.nova-native-gain-cpp"
        );
        assert_eq!(
            nova_generated::PLUGIN.ui.option,
            nova::plugin::UiOption::Native
        );
        assert_eq!(nova_generated::PARAMS[p::GAIN].unit, "dB");
    }

    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    #[test]
    fn the_cpp_editor_is_accepted() {
        // SAFETY: as in `Dsp::editor`.
        let editor = unsafe { nova::plugin::CEditor::from_raw(nova_native_gain_cpp_editor()) };
        assert!(
            editor.is_some(),
            "built for this nova_editor.h, with a create function"
        );
    }
}
