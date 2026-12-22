use clap_sys::ext::audio_ports_activation::clap_plugin_audio_ports_activation;
use clap_sys::plugin::clap_plugin;

use super::ffi::ffi_bool;
use super::{PluginInstanceState, Via};

pub(super) static AUDIO_PORTS_ACTIVATION: clap_plugin_audio_ports_activation =
    clap_plugin_audio_ports_activation {
        can_activate_while_processing: Some(can_activate_while_processing),
        set_active: Some(set_active),
    };

unsafe extern "C" fn can_activate_while_processing(_: *const clap_plugin) -> bool {
    // The plugin only stores a flag the audio thread reads.
    ffi_bool(|| true)
}

/// `[audio-thread]` while the plugin is active, `[main-thread]` otherwise.
unsafe extern "C" fn set_active(
    plugin: *const clap_plugin,
    is_input: bool,
    port_index: u32,
    is_active: bool,
    _sample_size: u32,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let extension = unsafe {
            PluginInstanceState::extension(
                plugin,
                "audio_ports_activation.set_active",
                Via::Realtime,
                |runtime| runtime.audio_ports_activation.as_ref(),
            )
        };
        extension
            .is_some_and(|(_, extension)| extension.set_active(is_input, port_index, is_active))
    })
}
