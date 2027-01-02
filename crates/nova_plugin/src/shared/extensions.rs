//! The smaller capabilities: latency, presets, render, voice/track info, remote
//! controls, note names, tail, audio and note ports, surround.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_plugin_api::layout::{AmbisonicConfig, SpeakerMask};
use nova_plugin_api::{
    AudioPortConfigRequest, AudioPortFlags, AudioPortInfo, ContextMenuItem, ContextMenuTarget,
    MidiController, NoteDialects, NotePortInfo, PluginAudioPortsExtension,
    PluginConfigurableAudioPortsExtension, PluginError, PluginLatencyExtension,
    PluginNotePortsExtension, PluginPresetLoadExtension, PluginRenderExtension, PluginRenderMode,
    PluginResult, PluginTailExtension,
};

use super::Shared;
use crate::info::{BusDirection, ChannelLayout, IoConfig, LayoutKind, PluginInfo};

pub(crate) struct LatencyExtension(pub(crate) Arc<Shared>);

impl PluginLatencyExtension for LatencyExtension {
    fn latency_frames(&self) -> u32 {
        self.0.active.latency.load(Ordering::Acquire)
    }
}

/// Preset loading: factory presets, and user preset files the host found.
pub(crate) struct PresetLoadExtension(pub(crate) Arc<Shared>);

impl PluginPresetLoadExtension for PresetLoadExtension {
    fn load_preset(&self, location: Option<&str>, load_key: &str) -> PluginResult<()> {
        if let Some(path) = location {
            // A user preset file the host found in the user preset folder.
            return self
                .0
                .load_user_preset(std::path::Path::new(path))
                .map(|_| ())
                .map_err(|error| {
                    log::warn!("{}: preset file not loaded: {error}", self.0.info.id);
                    PluginError::InvalidState
                });
        }
        // A factory preset. The adapter tells the host it loaded.
        self.0.apply_preset(load_key).map_err(|error| {
            log::warn!("{}: preset not loaded: {error}", self.0.info.id);
            PluginError::InvalidState
        })
    }

    fn user_presets(&self) -> Vec<nova_plugin_api::UserPreset> {
        crate::user_presets::list(self.0.info)
            .into_iter()
            .map(|preset| nova_plugin_api::UserPreset {
                name: preset.name,
                path: preset.path,
            })
            .collect()
    }

    fn user_preset_values(&self, path: &std::path::Path) -> Vec<(u32, f64)> {
        let Ok((_, state)) = crate::user_presets::read(self.0.info, path) else {
            return Vec::new();
        };
        let saved = &state["params"];
        self.0
            .info
            .params
            .iter()
            .filter_map(|spec| Some((spec.id, saved.get(spec.key)?.as_f64()?)))
            .collect()
    }

    fn user_preset_folder(&self) -> Option<std::path::PathBuf> {
        crate::user_presets::dir(self.0.info)
    }

    fn save_user_preset(&self, name: &str, path: &std::path::Path) -> PluginResult<()> {
        self.0
            .save_user_preset(name, "", Some(path.to_path_buf()))
            .map(|_| ())
            .map_err(|error| PluginError::Message(error.into()))
    }
}

/// CLAP render mode: tells the DSP (`Block::is_offline`) when the host renders offline.
pub(crate) struct RenderExtension(pub(crate) Arc<Shared>);

impl PluginRenderExtension for RenderExtension {
    fn has_hard_realtime_requirement(&self) -> bool {
        self.0.constants.hard_realtime
    }

    fn set_render_mode(&self, mode: PluginRenderMode) -> PluginResult<()> {
        self.0
            .host
            .offline
            .store(mode == PluginRenderMode::Offline, Ordering::Relaxed);
        Ok(())
    }
}

/// CLAP audio-ports-activation: hosts switch unused buses off (and VST3 hosts through
/// `activateBus`); `Block::aux_input` and `aux_output_mut` return `None` for them.
pub(crate) struct AudioPortsActivation(pub(crate) Arc<Shared>);

impl nova_plugin_api::PluginAudioPortsActivationExtension for AudioPortsActivation {
    fn set_active(&self, is_input: bool, port_index: u32, active: bool) -> bool {
        let ports = AudioPorts(self.0.clone());
        use nova_plugin_api::PluginAudioPortsExtension;
        if port_index >= ports.audio_port_count(is_input) || port_index >= 64 {
            return false;
        }
        let bit = 1u64 << port_index;
        let mask = &self.0.ports.active[usize::from(!is_input)];
        if active {
            mask.fetch_or(bit, Ordering::AcqRel);
        } else {
            mask.fetch_and(!bit, Ordering::AcqRel);
        }
        true
    }
}

/// CLAP param-indication: kept per parameter and pushed to the editor
/// (`useParamIndication`).
pub(crate) struct ParamIndicationExtension(pub(crate) Arc<Shared>);

impl ParamIndicationExtension {
    fn update(&self, param_id: u32, change: impl FnOnce(&mut nova_plugin_api::ParamIndication)) {
        let Some(index) = self
            .0
            .info
            .params
            .iter()
            .position(|spec| spec.id == param_id)
        else {
            return;
        };
        let mut indications = self.0.host.indications.lock();
        let entry = indications.entry(index).or_default();
        let before = entry.clone();
        change(entry);
        if *entry == before {
            return;
        }
        if *entry == Default::default() {
            indications.remove(&index);
        }
        let automation = super::host_services::indicated_automation(indications.values());
        self.0
            .host
            .indicated_automation
            .store(automation, Ordering::Release);
        drop(indications);
        self.0
            .host
            .indication_generation
            .fetch_add(1, Ordering::AcqRel);
    }
}

impl nova_plugin_api::PluginParamIndicationExtension for ParamIndicationExtension {
    fn set_mapping(
        &self,
        param_id: u32,
        mapped: bool,
        color: Option<[u8; 4]>,
        label: Option<String>,
        description: Option<String>,
    ) {
        self.update(param_id, |entry| {
            entry.mapped = mapped;
            // CLAP: without a mapping the colour and labels mean nothing.
            entry.mapping_color = color.filter(|_| mapped);
            entry.label = label.filter(|_| mapped);
            entry.description = description.filter(|_| mapped);
        });
    }

    fn set_automation(
        &self,
        param_id: u32,
        state: nova_plugin_api::ParamAutomation,
        color: Option<[u8; 4]>,
    ) {
        self.update(param_id, |entry| {
            entry.automation = state;
            entry.automation_color =
                color.filter(|_| state != nova_plugin_api::ParamAutomation::None);
        });
    }
}

/// CLAP voice-info (`[midi] voices`).
pub(crate) struct VoiceInfoExtension(pub(crate) Arc<Shared>);

impl nova_plugin_api::PluginVoiceInfoExtension for VoiceInfoExtension {
    fn voice_info(&self) -> (u32, u32, bool) {
        let capacity = self.0.info.voices;
        let count = self
            .0
            .active
            .voice_count
            .load(Ordering::Relaxed)
            .min(capacity);
        (count, capacity, true)
    }
}

/// Nova's automation-state extension: the host's automation mode (VST3 `IAutomationState`).
pub(crate) struct HostAutomationExtension(pub(crate) Arc<Shared>);

impl nova_plugin_api::PluginAutomationStateExtension for HostAutomationExtension {
    fn set_automation_state(&self, state: nova_plugin_api::HostAutomationState) {
        let bits = u8::from(state.read) | u8::from(state.write) << 1;
        self.0.host.automation.store(bits, Ordering::Release);
    }
}

/// CLAP track-info: the host says the track changed.
pub(crate) struct TrackInfoExtension(pub(crate) Arc<Shared>);

impl nova_plugin_api::PluginTrackInfoExtension for TrackInfoExtension {
    fn changed(&self) {
        self.0.host.refresh_track();
    }
}

/// CLAP remote-controls pages from plugin.toml.
pub(crate) struct RemoteControlsExtension(pub(crate) Arc<Shared>);

impl nova_plugin_api::PluginRemoteControlsExtension for RemoteControlsExtension {
    fn pages(&self) -> &'static [nova_plugin_api::RemoteControlsPage] {
        self.0.info.remote_pages
    }

    /// The pages the host was last told of (`Shared::refresh_host_info`).
    fn current_pages(&self) -> Vec<nova_plugin_api::CurrentRemoteControlsPage> {
        self.0.remote_pages.lock().clone()
    }
}

/// CLAP note-name: plugin.toml's, or `Dsp::note_names`'.
pub(crate) struct NoteNameExtension(pub(crate) Arc<Shared>);

impl nova_plugin_api::PluginNoteNameExtension for NoteNameExtension {
    fn names(&self) -> &'static [nova_plugin_api::NoteName] {
        self.0.info.note_names
    }

    /// The names the host was last told of (`Shared::refresh_host_info`).
    fn current_names(&self) -> Vec<nova_plugin_api::CurrentNoteName> {
        self.0.note_names.lock().clone()
    }
}

pub(crate) struct TailExtension(pub(crate) Arc<Shared>);

impl PluginTailExtension for TailExtension {
    fn tail_frames(&self) -> u32 {
        self.0.active.tail.load(Ordering::Relaxed)
    }
}

/// The main bus (mono or stereo, chosen by the host; effects only have a main input) plus
/// any `[[bus]]` declared in plugin.toml. Port order: main first, then extra buses in
/// declaration order. Note effects have no audio ports.
pub(crate) struct AudioPorts(pub(crate) Arc<Shared>);

impl Shared {
    /// The main bus configuration the host chose (the first declared until it chooses).
    pub(crate) fn main_config(&self) -> &'static IoConfig {
        let configs = self.info.io_configs;
        configs
            .get(self.ports.layout.load(Ordering::Acquire) as usize)
            .or(configs.first())
            .unwrap_or(&IoConfig::STEREO)
    }

    /// The main output layout.
    pub(crate) fn main_layout(&self) -> &'static ChannelLayout {
        self.main_config().output
    }

    /// The main input layout (effects; the output layout otherwise, unused).
    pub(crate) fn main_input_layout(&self) -> &'static ChannelLayout {
        let config = self.main_config();
        config.input.unwrap_or(config.output)
    }
}

/// Port IDs: main input 1, main output 2, extra inputs 100+, extra outputs 200+.
const AUX_INPUT_ID: u32 = 100;
const AUX_OUTPUT_ID: u32 = 200;

impl AudioPorts {
    /// An f64 DSP asks for 64-bit buffers (and gets them where the host has them).
    fn sample_flags(&self) -> AudioPortFlags {
        let f64 = self.0.constants.precision == crate::Precision::F64;
        AudioPortFlags {
            supports_64bits: f64,
            prefers_64bits: f64,
            ..AudioPortFlags::default()
        }
    }

    fn has_main(&self, is_input: bool) -> bool {
        if is_input {
            self.0.info.has_main_input()
        } else {
            self.0.info.has_main_output()
        }
    }

    fn direction(is_input: bool) -> BusDirection {
        if is_input {
            BusDirection::Input
        } else {
            BusDirection::Output
        }
    }

    /// The selected `[audio] bus_configs` entry.
    fn bus_config(&self) -> crate::BusConfig {
        let info = self.0.info;
        info.bus_config(self.0.ports.bus_config.load(Ordering::Acquire) as usize)
            .or_else(|| info.bus_config(0))
            .unwrap_or(crate::BusConfig {
                name: "",
                inputs: 0,
                outputs: 0,
            })
    }

    /// Extra buses of one direction with a port in `config`.
    fn visible_aux(config: crate::BusConfig, is_input: bool) -> u32 {
        if is_input {
            config.inputs
        } else {
            config.outputs
        }
    }

    fn port_count_in(&self, config: crate::BusConfig, is_input: bool) -> u32 {
        u32::from(self.has_main(is_input)) + Self::visible_aux(config, is_input)
    }

    /// Port `index` as it is (or would be) with bus set `config` selected.
    fn port_info_in(
        &self,
        config: crate::BusConfig,
        index: u32,
        is_input: bool,
    ) -> Option<AudioPortInfo> {
        let main = self.has_main(is_input);
        if main && index == 0 {
            let layout = if is_input {
                self.0.main_input_layout()
            } else {
                self.0.main_layout()
            };
            return Some(AudioPortInfo {
                id: if is_input { 1 } else { 2 },
                name: match (is_input, self.0.info.main_port_names) {
                    (true, ("", _)) => "Main In",
                    (false, (_, "")) => "Main Out",
                    (true, (name, _)) | (false, (_, name)) => name,
                }
                .to_string(),
                flags: AudioPortFlags {
                    is_main: true,
                    ..self.sample_flags()
                },
                channel_count: layout.channels,
                port_type: layout.port_type(),
                in_place_pair: None,
                default_active: true,
            });
        }
        let aux_index = index.checked_sub(u32::from(main))?;
        if aux_index >= Self::visible_aux(config, is_input) {
            return None;
        }
        let bus = self
            .0
            .info
            .aux_buses(Self::direction(is_input))
            .nth(aux_index as usize)?;
        Some(AudioPortInfo {
            id: if is_input {
                AUX_INPUT_ID
            } else {
                AUX_OUTPUT_ID
            } + aux_index,
            name: bus.name.to_string(),
            flags: self.sample_flags(),
            channel_count: bus.channels,
            port_type: bus.layout.port_type(),
            in_place_pair: None,
            default_active: bus.default_active,
        })
    }

    /// Ports of `config` as an activation mask (CLAP: ports start active, and selecting a
    /// configuration resets them). Ports past the set's count stay off, so the DSP sees
    /// buses without a port as inactive.
    pub(crate) fn reset_activation(&self, config: crate::BusConfig) {
        for (slot, is_input) in [(0, true), (1, false)] {
            let count = self.port_count_in(config, is_input);
            let mask = if count >= 64 {
                u64::MAX
            } else {
                (1u64 << count) - 1
            };
            self.0.ports.active[slot].store(mask, Ordering::Release);
        }
    }

    /// The `[audio]` configuration index the requests ask for. Main input and output are
    /// matched separately (by channel count, since AU only gives a count, and, for a
    /// surround request with a channel map, by speakers), and a configuration must fit
    /// both. A request that names only one side keeps the other as it is when it can.
    fn requested_layout(&self, requests: &[AudioPortConfigRequest]) -> Option<usize> {
        let mut main_input = None;
        let mut main_output = None;
        for request in requests {
            let main = self.has_main(request.is_input);
            if !main || request.port_index != 0 {
                // Extra buses keep their declared layout.
                let aux_index = request.port_index.checked_sub(u32::from(main))?;
                if aux_index >= Self::visible_aux(self.bus_config(), request.is_input) {
                    return None;
                }
                let aux_index = aux_index as usize;
                let bus = self
                    .0
                    .info
                    .aux_buses(Self::direction(request.is_input))
                    .nth(aux_index)?;
                if request.channel_count != bus.channels {
                    return None;
                }
                continue;
            }
            if request.is_input {
                main_input = Some(request);
            } else {
                main_output = Some(request);
            }
        }
        let current = self.0.ports.layout.load(Ordering::Acquire) as usize;
        if main_input.is_none() && main_output.is_none() {
            return Some(current);
        }
        let configs = self.0.info.io_configs;
        let candidates: Vec<usize> = (0..configs.len())
            .filter(|&index| {
                let config = &configs[index];
                main_input.is_none_or(|request| {
                    config.input.is_some_and(|layout| layout.accepts(request))
                }) && main_output.is_none_or(|request| config.output.accepts(request))
            })
            .collect();
        // Configs whose layouts name the requested speakers come before those that only
        // accept them (a discrete layout taking a channel map).
        let names = |&index: &usize| {
            let config = &configs[index];
            main_input.is_none_or(|request| {
                config
                    .input
                    .is_some_and(|layout| layout.names_speakers_of(request))
            }) && main_output.is_none_or(|request| config.output.names_speakers_of(request))
        };
        let named: Vec<usize> = candidates.iter().copied().filter(names).collect();
        let candidates = if named.is_empty() { candidates } else { named };
        // Moving one side only: keep the other side's current layout if a config allows it.
        candidates
            .iter()
            .copied()
            .find(|&index| {
                let config = &configs[index];
                let now = self.0.main_config();
                (main_input.is_some() || config.input == now.input)
                    && (main_output.is_some() || config.output == now.output)
            })
            .or(candidates.first().copied())
    }

    /// A port's layout: the main bus's or a `[[bus]]`'s.
    fn port_layout(&self, is_input: bool, port_index: u32) -> Option<&'static ChannelLayout> {
        let main = self.has_main(is_input);
        if main && port_index == 0 {
            // The input's own layout: in an `[audio] configs` pair it differs from the output's.
            return Some(if is_input {
                self.0.main_input_layout()
            } else {
                self.0.main_layout()
            });
        }
        let aux_index = port_index.checked_sub(u32::from(main))?;
        if aux_index >= Self::visible_aux(self.bus_config(), is_input) {
            return None;
        }
        let aux_index = aux_index as usize;
        self.0
            .info
            .aux_buses(Self::direction(is_input))
            .nth(aux_index)
            .map(|bus| bus.layout)
    }

    fn every_layout(&self) -> impl Iterator<Item = &'static ChannelLayout> {
        self.0
            .info
            .io_configs
            .iter()
            .flat_map(|config| config.input.into_iter().chain([config.output]))
            .chain(self.0.info.buses.iter().map(|bus| bus.layout))
    }
}

impl PluginAudioPortsExtension for AudioPorts {
    fn audio_port_count(&self, is_input: bool) -> u32 {
        self.port_count_in(self.bus_config(), is_input)
    }

    fn audio_port_info(&self, index: u32, is_input: bool) -> Option<AudioPortInfo> {
        self.port_info_in(self.bus_config(), index, is_input)
    }
}

/// CLAP audio-ports-config: `[audio] bus_configs`, the extra-bus sets a host may offer
/// ("Main only", "Multi-out"). Configuration ids are their indices.
impl nova_plugin_api::PluginAudioPortsConfigExtension for AudioPorts {
    fn config_count(&self) -> u32 {
        self.0.info.bus_config_count() as u32
    }

    fn config(&self, index: u32) -> Option<nova_plugin_api::AudioPortsConfig> {
        let config = self.0.info.bus_config(index as usize)?;
        let main = |is_input: bool| {
            self.has_main(is_input).then(|| {
                let layout = if is_input {
                    self.0.main_input_layout()
                } else {
                    self.0.main_layout()
                };
                (layout.channels, layout.port_type())
            })
        };
        Some(nova_plugin_api::AudioPortsConfig {
            id: index,
            name: config.name.to_string(),
            input_port_count: self.port_count_in(config, true),
            output_port_count: self.port_count_in(config, false),
            main_input: main(true),
            main_output: main(false),
        })
    }

    fn select(&self, config_id: u32) -> bool {
        let Some(config) = self.0.info.bus_config(config_id as usize) else {
            return false;
        };
        self.0.ports.bus_config.store(config_id, Ordering::Release);
        self.reset_activation(config);
        true
    }

    fn current_config(&self) -> Option<u32> {
        Some(self.0.ports.bus_config.load(Ordering::Acquire))
    }

    fn config_port_info(
        &self,
        config_id: u32,
        port_index: u32,
        is_input: bool,
    ) -> Option<AudioPortInfo> {
        let config = self.0.info.bus_config(config_id as usize)?;
        self.port_info_in(config, port_index, is_input)
    }
}

impl PluginConfigurableAudioPortsExtension for AudioPorts {
    fn can_apply_audio_port_configuration(&self, requests: &[AudioPortConfigRequest]) -> bool {
        self.requested_layout(requests).is_some()
    }

    fn apply_audio_port_configuration(
        &self,
        requests: &[AudioPortConfigRequest],
    ) -> PluginResult<()> {
        let layout = self
            .requested_layout(requests)
            .ok_or(PluginError::InvalidState)?;
        self.0.ports.layout.store(layout as u32, Ordering::Release);
        Ok(())
    }
}

// ACN ordering with SN3D normalisation is the only ambisonic format Nova offers.
impl nova_plugin_api::PluginSurroundExtension for AudioPorts {
    fn supports_speakers(&self, speakers: SpeakerMask) -> bool {
        self.every_layout().any(|layout| {
            matches!(layout.kind, LayoutKind::Surround(_))
                && layout.channel_mask() == speakers.bits()
        })
    }

    fn channel_map(&self, is_input: bool, port_index: u32) -> Option<&'static [u8]> {
        match self.port_layout(is_input, port_index)?.kind {
            LayoutKind::Surround(positions) => Some(positions),
            _ => None,
        }
    }

    fn supports_ambisonic(&self, config: AmbisonicConfig) -> bool {
        config == AmbisonicConfig::ACN_SN3D
            && self
                .every_layout()
                .any(|layout| matches!(layout.kind, LayoutKind::Ambisonic(_)))
    }

    fn ambisonic_config(&self, is_input: bool, port_index: u32) -> Option<AmbisonicConfig> {
        matches!(
            self.port_layout(is_input, port_index)?.kind,
            LayoutKind::Ambisonic(_)
        )
        .then_some(AmbisonicConfig::ACN_SN3D)
    }
}

/// One note input when plugin.toml enables MIDI input (instruments and note effects by
/// default), one note output when it enables MIDI output.
pub(crate) struct NotePorts(pub(crate) &'static PluginInfo);

impl PluginNotePortsExtension for NotePorts {
    fn note_port_count(&self, is_input: bool) -> u32 {
        u32::from(if is_input {
            self.0.midi_input
        } else {
            self.0.midi_output
        })
    }

    fn note_port_info(&self, index: u32, is_input: bool) -> Option<NotePortInfo> {
        (index == 0 && self.note_port_count(is_input) == 1).then(|| NotePortInfo {
            id: if is_input { 1 } else { 2 },
            // MIDI-MPE only when the plugin plays it: hosts that see it (Logic, via
            // the AU's SupportsMPE) spread notes across channels with per-channel bends.
            supported_dialects: NoteDialects::NOTE
                | NoteDialects::MIDI
                // MIDI 2.0: hosts that speak it keep the resolution (16-bit
                // velocity, 32-bit controllers and bend, per-note bend), in from the
                // host and out from `Block::send_ump`.
                | NoteDialects::MIDI2
                | if is_input && self.0.mpe {
                    NoteDialects::MIDI_MPE
                } else {
                    NoteDialects::empty()
                },
            preferred_dialect: NoteDialects::NOTE,
            name: if is_input { "Notes In" } else { "Notes Out" }.to_string(),
            midi_channels: if is_input { self.0.midi_channels } else { 1 },
        })
    }
}

/// Controllers the MIDI map moves (`[[midi_map]]`, learned ones), for hosts that turn
/// controllers into parameters themselves (VST3 `IMidiMapping`).
pub(crate) struct MidiMappingExtension(pub(crate) Arc<Shared>);

impl nova_plugin_api::PluginMidiMappingExtension for MidiMappingExtension {
    fn controller_param(&self, port: u16, channel: u8, controller: MidiController) -> Option<u32> {
        // The plugin's one note input.
        if port != 0 {
            return None;
        }
        let index = self.0.midi.map.param_for(channel, controller)?;
        Some(self.0.info.params[index].id)
    }

    fn mappings(&self) -> Vec<nova_plugin_api::MidiMapping> {
        self.0
            .midi
            .map
            .assignments()
            .into_iter()
            .filter_map(|a| {
                Some(nova_plugin_api::MidiMapping {
                    channel: a.channel,
                    controller: a.controller,
                    param_id: self.0.info.params.get(a.param)?.id,
                })
            })
            .collect()
    }
}

/// A host's live controller completes a learn (VST3 `IMidiLearn`).
pub(crate) struct MidiLearnExtension(pub(crate) Arc<Shared>);

impl nova_plugin_api::PluginMidiLearnExtension for MidiLearnExtension {
    fn on_live_controller(&self, port: u16, channel: u8, controller: MidiController) -> bool {
        if port != 0 || !self.0.midi.map.take_learn(channel, controller) {
            return false;
        }
        self.0.save_midi_map_changes();
        true
    }

    fn assign(&self, mapping: nova_plugin_api::MidiMapping) -> bool {
        let assigned = self.learnable(mapping.param_id).is_some_and(|index| {
            self.0
                .midi
                .map
                .assign(mapping.channel, mapping.controller, index)
        });
        if assigned {
            self.0.save_midi_map_changes();
        }
        assigned
    }

    fn unassign(&self, mapping: nova_plugin_api::MidiMapping) -> bool {
        let removed = self.learnable(mapping.param_id).is_some_and(|index| {
            self.0
                .midi
                .map
                .unassign(mapping.channel, mapping.controller, index)
        });
        if removed {
            self.0.save_midi_map_changes();
        }
        removed
    }

    fn learn(&self, param_id: Option<u32>) -> bool {
        match param_id {
            Some(id) => match self.learnable(id) {
                Some(index) => {
                    self.0.midi.map.learn(Some(index));
                    true
                }
                None => false,
            },
            None => {
                self.0.midi.map.learn(None);
                true
            }
        }
    }

    fn learning(&self) -> Option<u32> {
        let index = self.0.midi.map.learning()?;
        Some(self.0.info.params.get(index)?.id)
    }
}

impl MidiLearnExtension {
    /// The parameter with host ID `id`, when it may follow a controller.
    fn learnable(&self, id: u32) -> Option<usize> {
        let index = self.0.params.index_of(id)?;
        (!self.0.info.params[index].readonly).then_some(index)
    }
}

/// Nova's own context-menu actions start here; the plugin's are below.
const NOVA_ACTIONS: u32 = 0x8000_0000;
const LEARN: u32 = 0x8000_0001;
const CANCEL_LEARN: u32 = 0x8000_0002;
const FORGET: u32 = 0x8000_0003;

/// The controller as a menu shows it: "CC 74", "Pitch Bend on channel 10".
fn describe(assignment: crate::MidiAssignment) -> String {
    let controller = match assignment.controller {
        MidiController::Cc(number) => format!("CC {number}"),
        MidiController::PitchBend => "Pitch Bend".into(),
        MidiController::ChannelPressure => "Channel Pressure".into(),
        MidiController::ProgramChange => "Program Change".into(),
        MidiController::PolyPressure => "Poly Pressure".into(),
        MidiController::Registered { bank, index } => format!("Registered {bank}:{index}"),
        MidiController::Assignable { bank, index } => format!("Assignable {bank}:{index}"),
    };
    match assignment.channel {
        Some(channel) => format!("{controller} on channel {}", channel + 1),
        None => controller,
    }
}

/// Items in hosts' context menus: MIDI learn's for a parameter (`[midi] learn`), then the
/// plugin's own ([`MainThread::context_menu`](crate::MainThread::context_menu)).
pub(crate) struct ContextMenuExtension(pub(crate) Arc<Shared>);

impl ContextMenuExtension {
    /// The learnable parameter a menu was opened on.
    fn learnable(&self, target: ContextMenuTarget) -> Option<usize> {
        let ContextMenuTarget::Param(id) = target else {
            return None;
        };
        let index = self.0.params.index_of(id)?;
        let spec = &self.0.info.params[index];
        (self.0.info.midi_learn && !spec.readonly).then_some(index)
    }
}

impl nova_plugin_api::PluginContextMenuExtension for ContextMenuExtension {
    fn items(&self, target: ContextMenuTarget) -> Vec<ContextMenuItem> {
        let mut items = Vec::new();
        if let Some(index) = self.learnable(target) {
            let learning = self.0.midi.map.learning() == Some(index);
            items.push(ContextMenuItem::Entry {
                label: if learning {
                    "Cancel MIDI Learn".into()
                } else {
                    "MIDI Learn".into()
                },
                action_id: if learning { CANCEL_LEARN } else { LEARN },
                enabled: true,
                checked: learning,
            });
            if let Some(assignment) = self.0.midi.map.assignment_of(index) {
                items.push(ContextMenuItem::Entry {
                    label: format!("Forget {}", describe(assignment)),
                    action_id: FORGET,
                    enabled: true,
                    checked: false,
                });
            }
        }
        let mut own = Vec::new();
        // Re-entered from inside the plugin's own main-thread code: its items are left out.
        if let Some(mut main) = self.0.main_thread.plugin.try_lock()
            && let Some(main) = main.as_mut()
        {
            main.context_menu(target, &mut own);
        }
        own.retain(|item| match item {
            ContextMenuItem::Entry { action_id, .. } => *action_id < NOVA_ACTIONS,
            _ => true,
        });
        if !items.is_empty() && !own.is_empty() {
            items.push(ContextMenuItem::Separator);
        }
        items.extend(own);
        items
    }

    fn perform(&self, target: ContextMenuTarget, action_id: u32) -> bool {
        match action_id {
            LEARN | CANCEL_LEARN | FORGET => {
                let Some(index) = self.learnable(target) else {
                    return false;
                };
                match action_id {
                    LEARN => self.0.midi.map.learn(Some(index)),
                    CANCEL_LEARN => self.0.midi.map.learn(None),
                    _ => {
                        self.0.midi.map.forget(index);
                        self.0.save_midi_map_changes();
                    }
                }
                true
            }
            action_id if action_id < NOVA_ACTIONS => {
                let Some(mut main) = self.0.main_thread.plugin.try_lock() else {
                    return false;
                };
                let Some(main) = main.as_mut() else {
                    return false;
                };
                self.0.with_main_context(|context| {
                    main.context_menu_action(target, action_id, context)
                });
                true
            }
            _ => false,
        }
    }
}

/// plugin.toml's `[[keyswitch]]` articulations.
pub(crate) struct KeyswitchExtension(pub(crate) &'static PluginInfo);

impl nova_plugin_api::PluginKeyswitchExtension for KeyswitchExtension {
    fn keyswitches(&self) -> &'static [nova_plugin_api::Keyswitch] {
        self.0.keyswitches
    }
}

/// The host's audio workgroup, for `Block::audio_workgroup`.
pub(crate) struct AudioWorkgroupExtension(pub(crate) Arc<Shared>);

impl nova_plugin_api::PluginAudioWorkgroupExtension for AudioWorkgroupExtension {
    fn workgroup_changed(&self, workgroup: Option<nova_plugin_api::AudioWorkgroup>) {
        // The render thread is the only writer: the lock is free unless re-entered.
        if let Some(mut slot) = self.0.host.workgroup.try_lock() {
            *slot = workgroup;
            self.0.host.workgroup_changes.fetch_add(1, Ordering::AcqRel);
        }
    }
}
