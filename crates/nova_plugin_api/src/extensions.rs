mod audio_ports;
mod audio_ports_activation;
mod audio_ports_config;
mod configurable_audio_ports;
mod context_menu;
mod gui;
mod host_info;
mod latency;
mod midi;
mod note_ports;
mod param_indication;
mod preset_load;
mod render;
mod run_loop;
mod state;
mod tail;
mod voice_info;

pub use audio_ports::PluginAudioPortsExtension;
pub use audio_ports_activation::PluginAudioPortsActivationExtension;
pub use audio_ports_config::{AudioPortsConfig, PluginAudioPortsConfigExtension};
pub use configurable_audio_ports::PluginConfigurableAudioPortsExtension;
pub use context_menu::{ContextMenuItem, ContextMenuTarget, PluginContextMenuExtension};
pub use gui::{
    PluginGuiApiSupportExtension, PluginGuiExtension, PluginGuiMainThreadExtension,
    PluginGuiQueryExtension,
};
pub use host_info::{
    CurrentNoteName, CurrentRemoteControlsPage, HostAutomationState, Keyswitch, NoteName,
    PluginAutomationStateExtension, PluginKeyswitchExtension, PluginNoteNameExtension,
    PluginRemoteControlsExtension, PluginSurroundExtension, PluginTrackInfoExtension,
    RemoteControlsPage, TrackInfo, TrackLocation,
};
pub use latency::PluginLatencyExtension;
pub use midi::{MidiController, MidiMapping, PluginMidiLearnExtension, PluginMidiMappingExtension};
pub use note_ports::PluginNotePortsExtension;
pub use param_indication::{ParamAutomation, ParamIndication, PluginParamIndicationExtension};
pub use preset_load::{PluginPresetLoadExtension, PresetDescriptor, UserPreset};
pub use render::PluginRenderExtension;
pub use run_loop::{PluginPosixFdSupportExtension, PluginTimerSupportExtension};
pub use state::{
    PluginStateExtension, PreparedStateSave, StateContext, StateKind, StateSaveCompletion,
    StateSaveOutcome,
};
pub use tail::PluginTailExtension;
pub use voice_info::PluginVoiceInfoExtension;
