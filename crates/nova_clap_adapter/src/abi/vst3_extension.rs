//! clap-wrapper's `clap_plugin_as_vst3` (`clapwrapper/vst3.h`): what a VST3 build needs
//! that CLAP doesn't state.

use clap_sys::plugin::clap_plugin;

use super::ffi::{ffi_u32, ffi_u32_or};
use super::{PluginInstanceState, Via};
use crate::clap_wrapper_h::{
    AS_VST3_NOTE_EXPRESSION_BRIGHTNESS, AS_VST3_NOTE_EXPRESSION_PRESSURE,
    AS_VST3_NOTE_EXPRESSION_TUNING, ClapPluginAsVst3,
};
use crate::quirks;

pub(super) static VST3: ClapPluginAsVst3 = ClapPluginAsVst3 {
    get_num_midi_channels: Some(get_num_midi_channels),
    supported_note_expressions: Some(supported_note_expressions),
};

unsafe extern "C" fn get_num_midi_channels(plugin: *const clap_plugin, note_port: u32) -> u32 {
    // 1 after a panic too: the wrapper reads 0 as "not stated" and makes sixteen channels
    // of controller proxies.
    ffi_u32_or(1, || {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let initialized = unsafe {
            PluginInstanceState::initialized(plugin, "vst3.get_num_midi_channels", Via::MainThread)
        };
        let port = initialized
            .and_then(|(_, runtime)| runtime.note_ports.as_ref())
            .and_then(|ports| ports.note_port_info(note_port, true));
        quirks::vst3_midi_channels(port.as_ref())
    })
}

unsafe extern "C" fn supported_note_expressions(plugin: *const clap_plugin) -> u32 {
    // A plugin that plays MPE (`[midi] mpe = true`) takes per-note pitch, pressure and
    // brightness, which VST3 hosts send as note expressions only when the plugin lists them
    // (INoteExpressionController). The wrapper delivers them as CLAP note expressions, which
    // Nova hands the DSP like MPE.
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let initialized = unsafe {
            PluginInstanceState::initialized(
                plugin,
                "vst3.supported_note_expressions",
                Via::MainThread,
            )
        };
        let Some(ports) = initialized.and_then(|(_, runtime)| runtime.note_ports.as_ref()) else {
            return 0;
        };
        let mpe = (0..ports.note_port_count(true)).any(|index| {
            ports.note_port_info(index, true).is_some_and(|info| {
                info.supported_dialects
                    .contains(nova_plugin_api::NoteDialects::MIDI_MPE)
            })
        });
        if mpe {
            AS_VST3_NOTE_EXPRESSION_TUNING
                | AS_VST3_NOTE_EXPRESSION_PRESSURE
                | AS_VST3_NOTE_EXPRESSION_BRIGHTNESS
        } else {
            0
        }
    })
}
