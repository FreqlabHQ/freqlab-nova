//! The rack's ports as hosts see them: its buses at the layouts the host chose, the
//! requests that choose them, their speakers, and the switch that turns a bus off.

use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use nova_plugin_api::layout::{AmbisonicConfig, LayoutKind, SpeakerMask};
use nova_plugin_api::{
    AudioPortConfigRequest, AudioPortFlags, AudioPortInfo, NoteDialects, NotePortInfo,
    PluginAudioPortsActivationExtension, PluginAudioPortsExtension,
    PluginConfigurableAudioPortsExtension, PluginError, PluginNotePortsExtension, PluginResult,
    PluginSurroundExtension,
};

use super::layout::{RackLayout, has_main};
use super::shared::Shared;

/// The audio ports, their layouts and their on/off switches.
pub(crate) struct Ports(pub(crate) Arc<Shared>);

impl Ports {
    fn layout(&self) -> std::sync::MutexGuard<'_, RackLayout> {
        self.0.layout.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn port_layout(
        &self,
        is_input: bool,
        index: u32,
    ) -> Option<&'static nova_plugin_api::layout::ChannelLayout> {
        let spec = self.0.spec;
        let (layout, _) = self
            .layout()
            .port(spec.kind, &spec.audio, is_input, index)?;
        Some(layout)
    }

    /// Whether any bus may take a surround or ambisonic layout.
    pub(crate) fn beyond_stereo(shared: &Shared) -> bool {
        RackLayout::every_layout(&shared.spec.audio)
            .iter()
            .any(|layout| {
                matches!(
                    layout.kind,
                    LayoutKind::Surround(_) | LayoutKind::Ambisonic(_)
                )
            })
    }
}

impl PluginAudioPortsExtension for Ports {
    fn audio_port_count(&self, is_input: bool) -> u32 {
        let layout = self.layout();
        let side = if is_input {
            &layout.inputs
        } else {
            &layout.outputs
        };
        side.len() as u32
    }

    fn audio_port_info(&self, index: u32, is_input: bool) -> Option<AudioPortInfo> {
        let spec = self.0.spec;
        let (layout, bus) = self
            .layout()
            .port(spec.kind, &spec.audio, is_input, index)?;
        let main = index == 0 && has_main(spec.kind, &spec.audio, is_input);
        let name = RackLayout::names(spec.kind, &spec.audio, is_input)
            .get(index as usize)
            .copied()?;
        Some(AudioPortInfo {
            id: index,
            name: name.into(),
            flags: AudioPortFlags {
                is_main: main,
                ..AudioPortFlags::default()
            },
            channel_count: layout.channels,
            port_type: layout.port_type(),
            in_place_pair: None,
            default_active: bus.is_none_or(|bus| bus.default_active),
        })
    }
}

impl PluginConfigurableAudioPortsExtension for Ports {
    fn can_apply_audio_port_configuration(&self, requests: &[AudioPortConfigRequest]) -> bool {
        let spec = self.0.spec;
        self.layout()
            .requested(spec.kind, &spec.audio, requests)
            .is_some()
    }

    fn apply_audio_port_configuration(
        &self,
        requests: &[AudioPortConfigRequest],
    ) -> PluginResult<()> {
        let spec = self.0.spec;
        let mut layout = self.layout();
        // The slot takes the new layout when the rack next activates (`Main::activate`).
        *layout = layout
            .requested(spec.kind, &spec.audio, requests)
            .ok_or(PluginError::InvalidState)?;
        Ok(())
    }
}

// ACN ordering with SN3D normalisation is the only ambisonic format the rack offers.
impl PluginSurroundExtension for Ports {
    fn supports_speakers(&self, speakers: SpeakerMask) -> bool {
        RackLayout::every_layout(&self.0.spec.audio)
            .iter()
            .any(|layout| {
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
            && RackLayout::every_layout(&self.0.spec.audio)
                .iter()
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

/// Hosts switch buses off (CLAP audio-ports-activation, VST3 `activateBus`); the
/// processor reads an inactive input as silence and leaves an inactive output alone.
impl PluginAudioPortsActivationExtension for Ports {
    fn set_active(&self, is_input: bool, port_index: u32, active: bool) -> bool {
        // Not `audio_port_count`: hosts may call this on the audio thread, where the
        // layout's lock isn't taken. The bus count is fixed by the rack's declaration.
        if port_index >= self.0.bus_count(is_input) || port_index >= 64 {
            return false;
        }
        let bit = 1u64 << port_index;
        let mask = &self.0.bus_active[usize::from(!is_input)];
        if active {
            mask.fetch_or(bit, Ordering::AcqRel);
        } else {
            mask.fetch_and(!bit, Ordering::AcqRel);
        }
        true
    }
}

/// One note port each way. In: every dialect, translated for the hosted plugin
/// (`crate::dialect`). Out: what the hosted plugin sends, as it sends it.
pub(crate) struct NotePorts;

impl PluginNotePortsExtension for NotePorts {
    fn note_port_count(&self, _is_input: bool) -> u32 {
        1
    }

    fn note_port_info(&self, index: u32, is_input: bool) -> Option<NotePortInfo> {
        (index == 0).then(|| NotePortInfo {
            id: 0,
            supported_dialects: NoteDialects::NOTE | NoteDialects::MIDI | NoteDialects::MIDI2,
            preferred_dialect: if is_input {
                NoteDialects::NOTE
            } else {
                NoteDialects::MIDI
            },
            name: if is_input { "Notes" } else { "Notes out" }.into(),
            midi_channels: 1,
        })
    }
}
