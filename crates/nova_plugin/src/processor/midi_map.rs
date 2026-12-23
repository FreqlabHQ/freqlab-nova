//! MIDI controllers the plugin maps to its parameters, in the host's events
//! ([`crate::midi_map`]).

use nova_plugin_api::InputEvent;

use super::NovaProcessor;
use crate::plugin_dsp::Dsp;

/// What a mapped MIDI controller did. Either way the message isn't MIDI for the DSP.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum MappedController {
    /// It moved parameter `index` to `value`, already stored.
    Set { index: usize, value: f64 },
    /// It completed a MIDI learn, which sets nothing.
    Learned,
}

impl<D: Dsp> NovaProcessor<D> {
    /// A MIDI controller the plugin maps to a parameter (`[[midi_map]]`, learned ones);
    /// `None` for anything else, which stays MIDI. `[audio-thread]`
    pub(super) fn midi_controller(&self, event: &InputEvent<'_>) -> Option<MappedController> {
        let map = &self.shared.midi.map;
        if !map.is_enabled() {
            return None;
        }
        let (channel, controller, normalized) = match event {
            InputEvent::Midi(midi) => crate::midi_map::controller_message(midi.data)?,
            InputEvent::Midi2(midi) => crate::midi_map::controller_packet(midi.data)?,
            _ => return None,
        };
        if map.take_learn(channel, controller) {
            return Some(MappedController::Learned);
        }
        let index = map.param_for(channel, controller)?;
        let spec = &self.shared.info.params[index];
        if spec.readonly {
            return None;
        }
        let value = self
            .shared
            .params
            .set_at(index, spec.denormalize(normalized));
        Some(MappedController::Set { index, value })
    }
}
