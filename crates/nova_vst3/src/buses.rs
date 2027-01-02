//! The VST3 bus model: audio buses from the plugin's ports (the largest bus set when it has
//! several), event buses from its note ports, and each bus's arrangement and on/off state.
//!
//! The rules are clap-wrapper's, so hosts see the buses its builds showed: outputs are
//! always `kMain`, inputs `kAux` unless they are the plugin's main; a port the plugin marks
//! inactive by default (`[[bus]] active = false`) is offered off; with bus sets, the buses
//! outside the plugin's default set are offered off too.

use std::sync::Arc;

use nova_plugin_api::{
    AudioPortInfo, NoteDialects, NotePortInfo, PluginAudioPortsConfigExtension,
    PluginAudioPortsExtension, PluginNotePortsExtension, PluginSurroundExtension,
};
use vst3::Steinberg::Vst::BusInfo_::BusFlags_::kDefaultActive;
use vst3::Steinberg::Vst::SpeakerArrangement;

use crate::convert::arrangement_for_port;

#[derive(Clone)]
pub(crate) struct AudioBus {
    pub(crate) name: String,
    pub(crate) channels: u32,
    pub(crate) is_main: bool,
    pub(crate) default_active: bool,
    pub(crate) active: bool,
    pub(crate) arrangement: SpeakerArrangement,
}

#[derive(Clone)]
pub(crate) struct EventBus {
    pub(crate) name: String,
    pub(crate) channels: i32,
}

/// The capabilities the bus model reads.
#[derive(Clone)]
pub(crate) struct PortSources {
    pub(crate) audio: Option<Arc<dyn PluginAudioPortsExtension>>,
    pub(crate) config: Option<Arc<dyn PluginAudioPortsConfigExtension>>,
    pub(crate) notes: Option<Arc<dyn PluginNotePortsExtension>>,
    pub(crate) surround: Option<Arc<dyn PluginSurroundExtension>>,
    /// The plugin is an instrument (`quirks::output_starts_active`).
    pub(crate) instrument: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Buses {
    pub(crate) inputs: Vec<AudioBus>,
    pub(crate) outputs: Vec<AudioBus>,
    pub(crate) event_inputs: Vec<EventBus>,
    pub(crate) event_outputs: Vec<EventBus>,
    /// The note input port each event input bus delivers to.
    pub(crate) input_port_by_bus: Vec<u16>,
    /// The event output bus each output note port writes to, if it has one.
    pub(crate) output_bus_by_port: Vec<Option<usize>>,
    set_chosen: bool,
    set_expanded: bool,
    instrument: bool,
    /// The port IDs of the plugin's own default set, when the largest set was selected.
    default_ids: [Vec<u32>; 2],
}

/// An event bus carries what VST3 can: notes or MIDI 1.
fn has_event_bus(dialects: NoteDialects) -> bool {
    dialects.intersects(NoteDialects::MIDI | NoteDialects::NOTE)
}

/// VST3 event buses state their channels; CLAP note ports don't. One, as the wrapper builds
/// reported (Nova's `clap_plugin_as_vst3::getNumMIDIChannels`), unless the port asks for
/// more (plugin.toml `[midi] channels`): sixteen for every plugin would add hundreds of
/// hidden controller proxies and stall the Windows validator. An MPE port (`[midi] mpe`)
/// has all sixteen: VST3 can't declare MPE, so a host in MPE mode (Live) sends each note's
/// bend, slide and pressure on its member channel, through that channel's controller
/// proxies.
pub(crate) fn event_bus_channels(info: &NotePortInfo) -> i32 {
    if info.supported_dialects.contains(NoteDialects::MIDI_MPE) {
        return 16;
    }
    i32::from(info.midi_channels.clamp(1, 16))
}

/// Output buses report one channel: hosts route by bus, and nothing maps an output's CCs.
const OUTPUT_EVENT_BUS_CHANNELS: i32 = 1;

impl Buses {
    pub(crate) fn new(sources: &PortSources) -> Self {
        let mut buses = Self::default();
        buses.rebuild_audio(sources);
        buses.rebuild_events(sources);
        buses
    }

    /// Re-reads the audio ports, keeping each bus's on/off state by position.
    pub(crate) fn rebuild_audio(&mut self, sources: &PortSources) {
        let Some(ports) = sources.audio.as_ref() else {
            self.inputs.clear();
            self.outputs.clear();
            return;
        };
        self.instrument = sources.instrument;
        if !self.set_chosen {
            self.expose_largest_set(sources);
        }
        for is_input in [true, false] {
            let previous: Vec<bool> = self.list(is_input).iter().map(|bus| bus.active).collect();
            let mut list = Vec::new();
            for index in 0..ports.audio_port_count(is_input) {
                let Some(info) = ports.audio_port_info(index, is_input) else {
                    continue;
                };
                let default_active = self.default_active(&info, is_input);
                list.push(AudioBus {
                    arrangement: arrangement_for_port(sources, &info, is_input, index),
                    name: info.name,
                    channels: info.channel_count,
                    is_main: info.flags.is_main,
                    default_active,
                    active: previous.get(list.len()).copied().unwrap_or(default_active),
                });
            }
            *self.list_mut(is_input) = list;
        }
    }

    fn rebuild_events(&mut self, sources: &PortSources) {
        self.event_inputs.clear();
        self.event_outputs.clear();
        self.input_port_by_bus.clear();
        self.output_bus_by_port.clear();
        let Some(notes) = sources.notes.as_ref() else {
            return;
        };
        for index in 0..notes.note_port_count(true) {
            if let Some(info) = notes.note_port_info(index, true)
                && has_event_bus(info.supported_dialects)
            {
                self.event_inputs.push(EventBus {
                    channels: event_bus_channels(&info),
                    name: info.name,
                });
                self.input_port_by_bus.push(index as u16);
            }
        }
        for index in 0..notes.note_port_count(false) {
            let bus = notes
                .note_port_info(index, false)
                .filter(|info| has_event_bus(info.supported_dialects))
                .map(|info| {
                    self.event_outputs.push(EventBus {
                        name: info.name,
                        channels: OUTPUT_EVENT_BUS_CHANNELS,
                    });
                    self.event_outputs.len() - 1
                });
            self.output_bus_by_port.push(bus);
        }
    }

    pub(crate) fn list(&self, is_input: bool) -> &[AudioBus] {
        if is_input {
            &self.inputs
        } else {
            &self.outputs
        }
    }

    pub(crate) fn list_mut(&mut self, is_input: bool) -> &mut Vec<AudioBus> {
        if is_input {
            &mut self.inputs
        } else {
            &mut self.outputs
        }
    }

    /// `kDefaultActive` or nothing, for `getBusInfo`.
    pub(crate) fn flags(bus: &AudioBus) -> u32 {
        if bus.default_active {
            kDefaultActive as u32
        } else {
            0
        }
    }

    fn default_active(&self, info: &AudioPortInfo, is_input: bool) -> bool {
        if !info.flags.is_main && !info.default_active {
            return false;
        }
        if !self.set_expanded || info.flags.is_main {
            return true;
        }
        let in_default_set = self.default_ids[usize::from(!is_input)].contains(&info.id);
        if is_input {
            in_default_set
        } else {
            crate::quirks::output_starts_active(self.instrument, in_default_set)
        }
    }

    /// Selects the plugin's largest bus set, so every bus it can have is a VST3 bus, with
    /// the ones outside its default set off by default: VST3 has no bus sets, only buses
    /// the host switches on and off. Done once, as the instance is set up.
    fn expose_largest_set(&mut self, sources: &PortSources) {
        self.set_chosen = true;
        let (Some(config), Some(ports)) = (sources.config.as_ref(), sources.audio.as_ref()) else {
            return;
        };
        if config.config_count() < 2 {
            return;
        }
        struct Current {
            ids: Vec<u32>,
            main_channels: Option<u32>,
        }
        let current = |is_input| {
            let mut ids = Vec::new();
            let mut main_channels = None;
            for index in 0..ports.audio_port_count(is_input) {
                if let Some(info) = ports.audio_port_info(index, is_input) {
                    ids.push(info.id);
                    if info.flags.is_main && main_channels.is_none() {
                        main_channels = Some(info.channel_count);
                    }
                }
            }
            Current { ids, main_channels }
        };
        let (input, output) = (current(true), current(false));
        let mut best = None;
        let mut best_ports = input.ids.len() + output.ids.len();
        for index in 0..config.config_count() {
            let Some(entry) = config.config(index) else {
                continue;
            };
            if (entry.input_port_count as usize) < input.ids.len()
                || (entry.output_port_count as usize) < output.ids.len()
                || entry.main_input.map(|(channels, _)| channels) != input.main_channels
                || entry.main_output.map(|(channels, _)| channels) != output.main_channels
            {
                continue;
            }
            let total = (entry.input_port_count + entry.output_port_count) as usize;
            if total > best_ports {
                best = Some(entry.id);
                best_ports = total;
            }
        }
        let Some(best) = best else {
            return;
        };
        if !config.select(best) {
            log::info!("vst3: the plugin refused bus set {best}, keeping its default");
            return;
        }
        self.set_expanded = true;
        for (slot, (is_input, previous)) in [(0, (true, input.ids)), (1, (false, output.ids))] {
            let now: Vec<u32> = (0..ports.audio_port_count(is_input))
                .filter_map(|index| ports.audio_port_info(index, is_input))
                .map(|info| info.id)
                .collect();
            if previous.iter().any(|id| !now.contains(id)) {
                self.set_expanded = false;
            }
            self.default_ids[slot] = previous;
        }
        log::info!("vst3: bus set {best} exposes every bus ({best_ports} ports)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(dialects: NoteDialects, midi_channels: u8) -> NotePortInfo {
        NotePortInfo {
            id: 0,
            supported_dialects: dialects,
            preferred_dialect: NoteDialects::MIDI,
            name: "In".into(),
            midi_channels,
        }
    }

    #[test]
    fn an_mpe_port_has_every_channel_and_others_the_ones_they_ask_for() {
        assert_eq!(event_bus_channels(&port(NoteDialects::MIDI, 0)), 1);
        assert_eq!(event_bus_channels(&port(NoteDialects::MIDI, 4)), 4);
        assert_eq!(event_bus_channels(&port(NoteDialects::MIDI, 40)), 16);
        let mpe = NoteDialects::MIDI | NoteDialects::MIDI_MPE;
        assert_eq!(event_bus_channels(&port(mpe, 1)), 16);
    }
}
