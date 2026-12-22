//! A gain whose editor is a native view the plugin draws itself (`[ui] option = "native"`):
//! no WebView, toolkit or web code. `Panel` is the editor's logic for every platform; each
//! `view_*.rs` only draws it and passes it mouse events.

nova::include_generated!();

use nova::prelude::{Block, Dsp, DspContext, Message, Smoother, db_to_gain, message_tag};
use nova_generated::param_index as p;

/// A block's output peak (linear), sent to the editor.
const LEVEL: u32 = message_tag("level");

/// The plugin.
#[derive(Debug)]
pub struct NativeGain {
    gain: Smoother,
    ramp: Vec<f32>,
}

impl Dsp for NativeGain {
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
        Some(Box::new(NativeEditor))
    }
}

nova::export_plugin!(NativeGain);

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod panel;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
use panel::Panel;
#[cfg(target_os = "macos")]
mod view_macos;
#[cfg(target_os = "macos")]
use view_macos::View;
#[cfg(windows)]
mod view_windows;
#[cfg(windows)]
use view_windows::View;
#[cfg(target_os = "linux")]
mod view_x11;
#[cfg(target_os = "linux")]
use view_x11::View;

/// Opens a [`View`] for each time the host shows the editor.
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
struct NativeEditor;

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
impl nova::plugin::Editor for NativeEditor {
    fn open(
        &self,
        parent: nova::plugin::ParentWindow,
        size: nova::plugin::LogicalSize<f64>,
        scale: f64,
        context: nova::plugin::EditorContext,
    ) -> Result<Box<dyn nova::plugin::EditorWindow>, Box<dyn std::error::Error>> {
        Ok(Box::new(View::open(
            &parent,
            size,
            scale,
            Panel::new(context),
        )?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_bindings_match_plugin_toml() {
        assert_eq!(nova_generated::PLUGIN.id, "com.freqlab.nova-native-gain");
        assert_eq!(
            nova_generated::PLUGIN.ui.option,
            nova::plugin::UiOption::Native
        );
        assert_eq!(nova_generated::PARAMS[p::GAIN].unit, "dB");
    }
}
