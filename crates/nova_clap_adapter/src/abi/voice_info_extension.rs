use clap_sys::ext::voice_info::{
    CLAP_VOICE_INFO_SUPPORTS_OVERLAPPING_NOTES, clap_plugin_voice_info, clap_voice_info,
};
use clap_sys::plugin::clap_plugin;

use super::ffi::ffi_bool;
use super::{PluginInstanceState, Via};

pub(super) static VOICE_INFO: clap_plugin_voice_info = clap_plugin_voice_info {
    get: Some(voice_info_get),
};

unsafe extern "C" fn voice_info_get(
    plugin: *const clap_plugin,
    info: *mut clap_voice_info,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, extension)) = (unsafe {
            PluginInstanceState::extension(plugin, "voice_info.get", Via::MainThread, |runtime| {
                runtime.voice_info.as_ref()
            })
        }) else {
            return false;
        };
        // SAFETY: the host's `clap_voice_info` to fill, writable for the call, or null.
        let Some(info) = (unsafe { info.as_mut() }) else {
            log::warn!("voice_info.get: null output pointer");
            return false;
        };
        let (count, capacity, overlapping) = extension.voice_info();
        *info = clap_voice_info {
            voice_count: count,
            voice_capacity: capacity,
            flags: if overlapping {
                CLAP_VOICE_INFO_SUPPORTS_OVERLAPPING_NOTES
            } else {
                0
            },
        };
        true
    })
}
