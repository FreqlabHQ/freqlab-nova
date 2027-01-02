//! MIDI 2.0 registered and assignable controllers from the host's MIDI (CLAP, AU) move
//! mapped and learned parameters, as MIDI 1.0 controllers do.

use nova_params::{ParamKind, ParamSpec};
use nova_plugin_api::{
    InputEvent, Midi2Event, PluginMidiLearnExtension, PluginMidiMappingExtension,
};

use super::shared_for;
use crate::processor::MappedController;
use crate::processor::NovaProcessor;
use crate::{MidiController, MidiMapEntry};

struct Silent;

impl crate::Dsp for Silent {
    type Sample = f32;

    fn new(_: &crate::DspContext, _: &[f32]) -> Self {
        Silent
    }
    fn process(&mut self, _: &mut crate::Block<'_>) {}
}

const PORTAMENTO: MidiController = MidiController::Registered { bank: 0, index: 5 };
const MACRO: MidiController = MidiController::Assignable { bank: 2, index: 9 };

static MAP: [MidiMapEntry; 1] = [MidiMapEntry {
    param: 0,
    channel: None,
    controller: PORTAMENTO,
}];
static PARAMS: [ParamSpec; 2] = [
    ParamSpec::new("glide", ParamKind::Float, 0.0, 2.0, 1.0),
    ParamSpec::new("macro", ParamKind::Float, 0.0, 1.0, 0.5),
];
static INFO: crate::PluginInfo = crate::PluginInfo {
    params: &PARAMS,
    midi_input: true,
    midi_learn: true,
    midi_map: &MAP,
    ..crate::offline::tests::INFO
};

/// A MIDI 2.0 registered (status 2) or assignable (status 3) controller packet on
/// channel 1.
fn packet(status: u32, bank: u32, index: u32, value: u32) -> InputEvent<'static> {
    InputEvent::Midi2(Midi2Event {
        time: 0,
        port_index: 0,
        data: [0x4000_0000 | status << 20 | bank << 8 | index, value, 0, 0],
    })
}

#[test]
fn midi_2_controllers_move_mapped_and_learned_parameters() {
    let shared = shared_for(&INFO);
    let processor = NovaProcessor::<Silent>::new(shared.clone(), 48_000.0, 64, None);
    assert_eq!(
        processor.midi_controller(&packet(2, 0, 5, u32::MAX)),
        Some(MappedController::Set {
            index: 0,
            value: PARAMS[0].max
        }),
        "plugin.toml's mapping"
    );
    assert_eq!(processor.midi_controller(&packet(2, 0, 6, 0)), None);

    // A learn takes the next one, from the host's MIDI or its live controller (VST3).
    let mapping = crate::shared::MidiMappingExtension(shared.clone());
    let learn = crate::shared::MidiLearnExtension(shared);
    assert!(learn.learn(Some(PARAMS[1].id)));
    assert_eq!(
        processor.midi_controller(&packet(3, 2, 9, 0)),
        Some(MappedController::Learned)
    );
    assert_eq!(
        processor.midi_controller(&packet(3, 2, 9, u32::MAX)),
        Some(MappedController::Set {
            index: 1,
            value: 1.0
        })
    );
    assert_eq!(mapping.controller_param(0, 0, MACRO), Some(PARAMS[1].id));
    assert_eq!(mapping.controller_param(0, 1, MACRO), None, "channel 1's");
    assert!(learn.learn(Some(PARAMS[1].id)));
    assert!(learn.on_live_controller(0, 3, MACRO));
    assert_eq!(mapping.controller_param(0, 3, MACRO), Some(PARAMS[1].id));
    assert_eq!(mapping.controller_param(0, 0, MACRO), None, "moved");
    assert!(
        mapping
            .mappings()
            .iter()
            .any(|m| m.controller == MACRO && m.channel == Some(3))
    );
}
