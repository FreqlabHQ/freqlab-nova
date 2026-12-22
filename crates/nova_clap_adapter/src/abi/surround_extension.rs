//! CLAP surround and ambisonic, both answered by the plugin's surround extension: the
//! speaker masks and ambisonic configurations it takes, and each port's own.

use clap_sys::ext::ambisonic::{clap_ambisonic_config, clap_plugin_ambisonic};
use clap_sys::ext::surround::clap_plugin_surround;
use clap_sys::plugin::clap_plugin;
use nova_plugin_api::layout::SpeakerMask;

use super::ffi::{ffi_bool, ffi_u32};
use super::{PluginInstanceState, Via};
use crate::convert::{ambisonic_from_clap, ambisonic_to_clap};

/// The plugin's surround capability (which also answers ambisonic), for `callback`.
///
/// # Safety
///
/// As [`PluginInstanceState::from_plugin`].
pub(super) unsafe fn surround<'a>(
    plugin: *const clap_plugin,
    callback: &str,
) -> Option<&'a dyn nova_plugin_api::PluginSurroundExtension> {
    // SAFETY: guaranteed by the caller.
    unsafe {
        PluginInstanceState::extension(plugin, callback, Via::MainThread, |runtime| {
            runtime.surround.as_ref()
        })
    }
    .map(|(_, extension)| extension)
}

pub(super) static SURROUND: clap_plugin_surround = clap_plugin_surround {
    is_channel_mask_supported: Some(surround_is_channel_mask_supported),
    get_channel_map: Some(surround_get_channel_map),
};

unsafe extern "C" fn surround_is_channel_mask_supported(
    plugin: *const clap_plugin,
    channel_mask: u64,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        unsafe { surround(plugin, "surround.is_channel_mask_supported") }
            .is_some_and(|ext| ext.supports_speakers(SpeakerMask::from_bits(channel_mask)))
    })
}

unsafe extern "C" fn surround_get_channel_map(
    plugin: *const clap_plugin,
    is_input: bool,
    port_index: u32,
    channel_map: *mut u8,
    channel_map_capacity: u32,
) -> u32 {
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(map) = unsafe { surround(plugin, "surround.get_channel_map") }
            .and_then(|ext| ext.channel_map(is_input, port_index))
        else {
            return 0;
        };
        if channel_map.is_null() {
            log::warn!("surround.get_channel_map: null output pointer");
            return 0;
        }
        let count = map.len().min(channel_map_capacity as usize);
        // SAFETY: CLAP gives `channel_map` room for `channel_map_capacity` bytes, `count`
        // is no more than that, and the plugin's map is a separate allocation.
        unsafe { std::ptr::copy_nonoverlapping(map.as_ptr(), channel_map, count) };
        count as u32
    })
}

pub(super) static AMBISONIC: clap_plugin_ambisonic = clap_plugin_ambisonic {
    is_config_supported: Some(ambisonic_is_config_supported),
    get_config: Some(ambisonic_get_config),
};

unsafe extern "C" fn ambisonic_is_config_supported(
    plugin: *const clap_plugin,
    config: *const clap_ambisonic_config,
) -> bool {
    ffi_bool(|| {
        // SAFETY: the host's config for the call, or null.
        let Some(config) = (unsafe { config.as_ref() }) else {
            log::warn!("ambisonic.is_config_supported: null config");
            return false;
        };
        ambisonic_from_clap(config).is_some_and(|config| {
            // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
            unsafe { surround(plugin, "ambisonic.is_config_supported") }
                .is_some_and(|ext| ext.supports_ambisonic(config))
        })
    })
}

unsafe extern "C" fn ambisonic_get_config(
    plugin: *const clap_plugin,
    is_input: bool,
    port_index: u32,
    info: *mut clap_ambisonic_config,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(config) = unsafe { surround(plugin, "ambisonic.get_config") }
            .and_then(|ext| ext.ambisonic_config(is_input, port_index))
        else {
            return false;
        };
        // SAFETY: the host's `clap_ambisonic_config` to fill, writable for the call, or null.
        let Some(info) = (unsafe { info.as_mut() }) else {
            log::warn!("ambisonic.get_config: null output pointer");
            return false;
        };
        *info = ambisonic_to_clap(config);
        true
    })
}
