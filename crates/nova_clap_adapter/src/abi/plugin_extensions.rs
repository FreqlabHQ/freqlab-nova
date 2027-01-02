//! The plugin extensions `clap_plugin.get_extension` answers with.
//!
//! Adding an extension is one [`PluginExtension`] entry in [`EXTENSIONS`].

use std::ffi::{CStr, c_void};

use clap_sys::ext::ambisonic::{CLAP_EXT_AMBISONIC, CLAP_EXT_AMBISONIC_COMPAT};
use clap_sys::ext::audio_ports::CLAP_EXT_AUDIO_PORTS;
use clap_sys::ext::audio_ports_activation::{
    CLAP_EXT_AUDIO_PORTS_ACTIVATION, CLAP_EXT_AUDIO_PORTS_ACTIVATION_COMPAT,
};
use clap_sys::ext::audio_ports_config::{
    CLAP_EXT_AUDIO_PORTS_CONFIG, CLAP_EXT_AUDIO_PORTS_CONFIG_INFO,
    CLAP_EXT_AUDIO_PORTS_CONFIG_INFO_COMPAT,
};
use clap_sys::ext::configurable_audio_ports::{
    CLAP_EXT_CONFIGURABLE_AUDIO_PORTS, CLAP_EXT_CONFIGURABLE_AUDIO_PORTS_COMPAT,
};
use clap_sys::ext::context_menu::{CLAP_EXT_CONTEXT_MENU, CLAP_EXT_CONTEXT_MENU_COMPAT};
use clap_sys::ext::gui::CLAP_EXT_GUI;
use clap_sys::ext::latency::CLAP_EXT_LATENCY;
use clap_sys::ext::note_name::CLAP_EXT_NOTE_NAME;
use clap_sys::ext::note_ports::CLAP_EXT_NOTE_PORTS;
use clap_sys::ext::param_indication::{
    CLAP_EXT_PARAM_INDICATION, CLAP_EXT_PARAM_INDICATION_COMPAT,
};
use clap_sys::ext::params::CLAP_EXT_PARAMS;
use clap_sys::ext::posix_fd_support::CLAP_EXT_POSIX_FD_SUPPORT;
use clap_sys::ext::preset_load::CLAP_EXT_PRESET_LOAD;
use clap_sys::ext::remote_controls::{CLAP_EXT_REMOTE_CONTROLS, CLAP_EXT_REMOTE_CONTROLS_COMPAT};
use clap_sys::ext::render::CLAP_EXT_RENDER;
use clap_sys::ext::state::CLAP_EXT_STATE;
use clap_sys::ext::state_context::CLAP_EXT_STATE_CONTEXT;
use clap_sys::ext::surround::{CLAP_EXT_SURROUND, CLAP_EXT_SURROUND_COMPAT};
use clap_sys::ext::tail::CLAP_EXT_TAIL;
use clap_sys::ext::timer_support::CLAP_EXT_TIMER_SUPPORT;
use clap_sys::ext::track_info::{CLAP_EXT_TRACK_INFO, CLAP_EXT_TRACK_INFO_COMPAT};
use clap_sys::ext::voice_info::CLAP_EXT_VOICE_INFO;

use crate::clap_draft::{CLAP_EXT_GAIN_ADJUSTMENT_METERING, CLAP_EXT_MINI_CURVE_DISPLAY};
#[cfg(target_os = "macos")]
use crate::clap_wrapper_h::AU_HOST_IDENTIFIER_EXTENSION;
use crate::clap_wrapper_h::CLAP_PLUGIN_AS_VST3;

use super::{
    PluginRuntime, audio_ports, audio_ports_activation_extension, audio_ports_config_extension,
    automation_state_extension, configurable_audio_ports, context_menu_extension,
    curve_display_extension, gain_adjustment_extension, gui_extension, latency_extension,
    note_name_extension, note_ports, nova_au_extensions as nova_au,
    nova_midi_extensions as nova_midi, nova_param_extensions as nova_params,
    param_indication_extension, params_extension, preset_discovery, remote_controls_extension,
    render_extension, run_loop_extensions, state_extension, surround_extension, tail_extension,
    track_info_extension, transport_context_extension, voice_info_extension, vst3_extension,
};
use crate::nova_h;

/// When `get_extension` hands out an extension.
#[derive(Clone, Copy)]
enum Availability {
    /// From instance creation on, before `plugin.init`.
    #[cfg(target_os = "macos")]
    Always,
    /// Once `plugin.init` succeeded.
    Initialized,
    /// Once `plugin.init` succeeded, if the plugin provides it.
    Provided(fn(&PluginRuntime) -> bool),
}

struct PluginExtension {
    /// The stable ID first, then any draft (compat) IDs hosts still query.
    ids: &'static [&'static CStr],
    availability: Availability,
    /// The extension's `static` vtable; immutable, so handing it to any thread is sound.
    vtable: *const c_void,
}

const fn vtable<T>(vtable: &'static T) -> *const c_void {
    (vtable as *const T).cast()
}

/// Every extension `get_extension` answers with. The IDs are distinct across entries.
const EXTENSIONS: &[PluginExtension] = &[
    // The AU wrapper reports its host identifier while constructing its native object,
    // before `plugin.init`.
    #[cfg(target_os = "macos")]
    PluginExtension {
        ids: &[AU_HOST_IDENTIFIER_EXTENSION],
        availability: Availability::Always,
        vtable: vtable(&super::identity_extension::AU_HOST_IDENTIFIER_EXTENSION),
    },
    PluginExtension {
        ids: &[CLAP_EXT_AUDIO_PORTS],
        availability: Availability::Provided(|r| r.audio_ports.is_some()),
        vtable: vtable(&audio_ports::AUDIO_PORTS),
    },
    PluginExtension {
        ids: &[
            CLAP_EXT_CONFIGURABLE_AUDIO_PORTS,
            CLAP_EXT_CONFIGURABLE_AUDIO_PORTS_COMPAT,
        ],
        availability: Availability::Provided(|r| r.configurable_audio_ports.is_some()),
        vtable: vtable(&configurable_audio_ports::CONFIGURABLE_AUDIO_PORTS),
    },
    PluginExtension {
        ids: &[CLAP_EXT_NOTE_PORTS],
        availability: Availability::Provided(|r| r.note_ports.is_some()),
        vtable: vtable(&note_ports::NOTE_PORTS),
    },
    PluginExtension {
        ids: &[CLAP_EXT_PARAMS],
        availability: Availability::Initialized,
        vtable: vtable(&params_extension::PARAMS),
    },
    PluginExtension {
        ids: &[CLAP_EXT_STATE],
        availability: Availability::Provided(|r| r.state.is_some()),
        vtable: vtable(&state_extension::STATE),
    },
    PluginExtension {
        ids: &[CLAP_EXT_STATE_CONTEXT],
        availability: Availability::Provided(|r| r.state.is_some()),
        vtable: vtable(&state_extension::STATE_CONTEXT),
    },
    PluginExtension {
        ids: &[CLAP_EXT_GUI],
        availability: Availability::Provided(|r| r.gui.is_some()),
        vtable: vtable(&gui_extension::GUI),
    },
    PluginExtension {
        ids: &[CLAP_EXT_TRACK_INFO, CLAP_EXT_TRACK_INFO_COMPAT],
        availability: Availability::Provided(|r| r.track_info.is_some()),
        vtable: vtable(&track_info_extension::TRACK_INFO),
    },
    PluginExtension {
        ids: &[CLAP_EXT_SURROUND, CLAP_EXT_SURROUND_COMPAT],
        availability: Availability::Provided(|r| r.surround.is_some()),
        vtable: vtable(&surround_extension::SURROUND),
    },
    // One extension serves both surround and ambisonic layouts.
    PluginExtension {
        ids: &[CLAP_EXT_AMBISONIC, CLAP_EXT_AMBISONIC_COMPAT],
        availability: Availability::Provided(|r| r.surround.is_some()),
        vtable: vtable(&surround_extension::AMBISONIC),
    },
    PluginExtension {
        ids: &[CLAP_EXT_CONTEXT_MENU, CLAP_EXT_CONTEXT_MENU_COMPAT],
        availability: Availability::Provided(|r| r.context_menu.is_some()),
        vtable: vtable(&context_menu_extension::CONTEXT_MENU),
    },
    PluginExtension {
        ids: &[CLAP_EXT_NOTE_NAME],
        availability: Availability::Provided(note_name_extension::provided),
        vtable: vtable(&note_name_extension::NOTE_NAME),
    },
    PluginExtension {
        ids: &[CLAP_EXT_REMOTE_CONTROLS, CLAP_EXT_REMOTE_CONTROLS_COMPAT],
        availability: Availability::Provided(|r| r.remote_controls.is_some()),
        vtable: vtable(&remote_controls_extension::REMOTE_CONTROLS),
    },
    PluginExtension {
        ids: &[CLAP_EXT_VOICE_INFO],
        availability: Availability::Provided(|r| r.voice_info.is_some()),
        vtable: vtable(&voice_info_extension::VOICE_INFO),
    },
    PluginExtension {
        ids: &[
            CLAP_EXT_AUDIO_PORTS_ACTIVATION,
            CLAP_EXT_AUDIO_PORTS_ACTIVATION_COMPAT,
        ],
        availability: Availability::Provided(|r| r.audio_ports_activation.is_some()),
        vtable: vtable(&audio_ports_activation_extension::AUDIO_PORTS_ACTIVATION),
    },
    PluginExtension {
        ids: &[CLAP_EXT_AUDIO_PORTS_CONFIG],
        availability: Availability::Provided(|r| r.audio_ports_config.is_some()),
        vtable: vtable(&audio_ports_config_extension::AUDIO_PORTS_CONFIG),
    },
    PluginExtension {
        ids: &[
            CLAP_EXT_AUDIO_PORTS_CONFIG_INFO,
            CLAP_EXT_AUDIO_PORTS_CONFIG_INFO_COMPAT,
        ],
        availability: Availability::Provided(|r| r.audio_ports_config.is_some()),
        vtable: vtable(&audio_ports_config_extension::AUDIO_PORTS_CONFIG_INFO),
    },
    // clap-wrapper's VST3 IAutomationState.
    PluginExtension {
        ids: &[nova_h::PLUGIN_AUTOMATION_STATE],
        availability: Availability::Provided(|r| r.automation_state.is_some()),
        vtable: vtable(&automation_state_extension::AUTOMATION_STATE),
    },
    PluginExtension {
        ids: &[nova_h::PLUGIN_AUDIO_PORTS_DEFAULT_ACTIVE],
        availability: Availability::Provided(|r| r.audio_ports.is_some()),
        vtable: vtable(&audio_ports_config_extension::AUDIO_PORTS_DEFAULT_ACTIVE),
    },
    PluginExtension {
        ids: &[CLAP_EXT_PARAM_INDICATION, CLAP_EXT_PARAM_INDICATION_COMPAT],
        availability: Availability::Provided(|r| r.param_indication.is_some()),
        vtable: vtable(&param_indication_extension::PARAM_INDICATION),
    },
    PluginExtension {
        ids: &[CLAP_EXT_PRESET_LOAD],
        availability: Availability::Provided(|r| r.preset_load.is_some()),
        vtable: vtable(&preset_discovery::PRESET_LOAD),
    },
    // A draft extension: Bitwig shows the gain reduction in its mixer.
    PluginExtension {
        ids: &[CLAP_EXT_GAIN_ADJUSTMENT_METERING],
        availability: Availability::Provided(gain_adjustment_extension::provided),
        vtable: vtable(&gain_adjustment_extension::GAIN_ADJUSTMENT_METERING),
    },
    // A draft extension: Bitwig draws the curves in its mixer.
    PluginExtension {
        ids: &[CLAP_EXT_MINI_CURVE_DISPLAY],
        availability: Availability::Provided(curve_display_extension::provided),
        vtable: vtable(&curve_display_extension::MINI_CURVE_DISPLAY),
    },
    PluginExtension {
        ids: &[CLAP_EXT_RENDER],
        availability: Availability::Provided(|r| r.render.is_some()),
        vtable: vtable(&render_extension::RENDER),
    },
    PluginExtension {
        ids: &[CLAP_EXT_TAIL],
        availability: Availability::Provided(|r| r.tail.is_some()),
        vtable: vtable(&tail_extension::TAIL),
    },
    PluginExtension {
        ids: &[CLAP_EXT_TIMER_SUPPORT],
        availability: Availability::Provided(|r| r.timer_support.is_some()),
        vtable: vtable(&run_loop_extensions::TIMER_SUPPORT),
    },
    PluginExtension {
        ids: &[CLAP_EXT_POSIX_FD_SUPPORT],
        availability: Availability::Provided(|r| r.posix_fd_support.is_some()),
        vtable: vtable(&run_loop_extensions::POSIX_FD_SUPPORT),
    },
    // Offered even when `PluginInstance::latency()` returned `None`, answering zero: the
    // AAX wrapper entry in `quirks`.
    PluginExtension {
        ids: &[CLAP_EXT_LATENCY],
        availability: Availability::Initialized,
        vtable: vtable(&latency_extension::LATENCY),
    },
    PluginExtension {
        ids: &[CLAP_PLUGIN_AS_VST3],
        availability: Availability::Initialized,
        vtable: vtable(&vst3_extension::VST3),
    },
    // clap-wrapper's VST3 short titles and AAX short names.
    PluginExtension {
        ids: &[nova_h::PLUGIN_PARAM_SHORT_NAMES],
        availability: Availability::Initialized,
        vtable: vtable(&nova_params::SHORT_NAMES),
    },
    // clap-wrapper's VST3 IRemapParamID.
    PluginExtension {
        ids: &[nova_h::PLUGIN_VST3_PARAM_REMAP],
        availability: Availability::Provided(|r| r.parameters.has_vst3_old_ids()),
        vtable: vtable(&nova_params::VST3_REMAP),
    },
    // clap-wrapper's VST3 IParameterFunctionName.
    PluginExtension {
        ids: &[nova_h::PLUGIN_PARAM_ROLES],
        availability: Availability::Provided(|r| r.parameters.has_param_roles()),
        vtable: vtable(&nova_params::ROLES),
    },
    // Meta, orientation, generic-UI and reversed flags for the AU, VST3 and AAX wrappers.
    PluginExtension {
        ids: &[nova_h::PLUGIN_PARAM_INFO],
        availability: Availability::Initialized,
        vtable: vtable(&nova_params::PARAM_INFO_EXTENSION),
    },
    // Response curves for the AAX wrapper's displays (`GetCurveData`).
    PluginExtension {
        ids: &[nova_h::PLUGIN_RESPONSE_CURVE],
        availability: Availability::Initialized,
        vtable: vtable(&nova_params::RESPONSE),
    },
    // clap-wrapper's VST3 IParameterFinder: the control under a point of the editor.
    PluginExtension {
        ids: &[nova_h::PLUGIN_PARAM_AT_POINT],
        availability: Availability::Provided(|r| r.gui.is_some()),
        vtable: vtable(&nova_params::PARAM_AT_POINT_EXTENSION),
    },
    // The AU wrapper's parameter order (Logic stores automation by position).
    PluginExtension {
        ids: &[nova_h::PLUGIN_PARAM_RELEASE_ORDER],
        availability: Availability::Provided(nova_au::has_release_order),
        vtable: vtable(&nova_au::RELEASE_ORDER),
    },
    // The AU wrapper's units and display curves.
    PluginExtension {
        ids: &[nova_h::PLUGIN_AU_PARAM_UNIT],
        availability: Availability::Initialized,
        vtable: vtable(&nova_au::AU_PARAM_UNIT),
    },
    // The AU wrapper's `MIDIXMLNames`.
    PluginExtension {
        ids: &[nova_h::PLUGIN_MIDNAM],
        availability: Availability::Provided(nova_au::has_note_names),
        vtable: vtable(&nova_au::MIDNAM),
    },
    // The AU wrapper's `.aupreset` files that name a user preset.
    PluginExtension {
        ids: &[nova_h::PLUGIN_USER_PRESET_FILE],
        availability: Availability::Provided(|r| r.preset_load.is_some()),
        vtable: vtable(&nova_au::USER_PRESET_FILE),
    },
    // The AU wrapper's render context observer.
    PluginExtension {
        ids: &[nova_h::PLUGIN_AUDIO_WORKGROUP],
        availability: Availability::Provided(|r| r.audio_workgroup.is_some()),
        vtable: vtable(&nova_au::AUDIO_WORKGROUP),
    },
    // The VST3 and AU wrappers' MIDI controller maps.
    PluginExtension {
        ids: &[nova_h::PLUGIN_MIDI_MAPPING],
        availability: Availability::Provided(|r| r.midi_mapping.is_some()),
        vtable: vtable(&nova_midi::MIDI_MAPPING),
    },
    PluginExtension {
        ids: &[nova_h::PLUGIN_MIDI_LEARN],
        availability: Availability::Provided(|r| r.midi_learn.is_some()),
        vtable: vtable(&nova_midi::MIDI_LEARN),
    },
    // The VST3 wrapper's IKeyswitchController.
    PluginExtension {
        ids: &[nova_h::PLUGIN_KEYSWITCHES],
        availability: Availability::Provided(nova_midi::has_keyswitches),
        vtable: vtable(&nova_midi::KEYSWITCHES),
    },
    // The VST3 wrapper's chord, scale, timecode, system time and clock.
    PluginExtension {
        ids: &[nova_h::PLUGIN_TRANSPORT_CONTEXT],
        availability: Availability::Initialized,
        vtable: vtable(&transport_context_extension::TRANSPORT_CONTEXT),
    },
];

/// The vtable for `id`, or null when the plugin doesn't offer it in its current state.
/// `runtime` is `None` before `plugin.init` succeeded. `[thread-safe]`, realtime-safe.
pub(super) fn find(id: &CStr, runtime: Option<&PluginRuntime>) -> Option<*const c_void> {
    let extension = EXTENSIONS.iter().find(|e| e.ids.contains(&id))?;
    let available = match (extension.availability, runtime) {
        #[cfg(target_os = "macos")]
        (Availability::Always, _) => true,
        (Availability::Initialized, runtime) => runtime.is_some(),
        (Availability::Provided(provided), runtime) => runtime.is_some_and(provided),
    };
    available.then_some(extension.vtable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_ids_are_distinct_across_entries() {
        let ids: Vec<&CStr> = EXTENSIONS
            .iter()
            .flat_map(|e| e.ids.iter().copied())
            .collect();
        let unique: std::collections::HashSet<&CStr> = ids.iter().copied().collect();
        assert_eq!(ids.len(), unique.len());
    }
}
