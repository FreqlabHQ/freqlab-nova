//! CLAP audio-ports-config and audio-ports-config-info, plus Nova's per-port default-active
//! extension for wrappers.

use clap_sys::ext::audio_ports::clap_audio_port_info;
use clap_sys::ext::audio_ports_config::{
    clap_audio_ports_config, clap_plugin_audio_ports_config, clap_plugin_audio_ports_config_info,
};
use clap_sys::id::{CLAP_INVALID_ID, clap_id};
use clap_sys::plugin::clap_plugin;

use super::audio_ports::{audio_port_type, write_audio_port_info};
use super::ffi::{ffi_bool, ffi_bool_or, ffi_u32, ffi_u32_or, fill_c_char_array};
use super::surround_extension::clap_port_type;
use super::{PluginInstanceState, Via};
use crate::nova_h::NovaPluginAudioPortsDefaultActive;
use nova_plugin_api::PluginAudioPortsConfigExtension;

pub(super) static AUDIO_PORTS_CONFIG: clap_plugin_audio_ports_config =
    clap_plugin_audio_ports_config {
        count: Some(count),
        get: Some(get),
        select: Some(select),
    };

pub(super) static AUDIO_PORTS_CONFIG_INFO: clap_plugin_audio_ports_config_info =
    clap_plugin_audio_ports_config_info {
        current_config: Some(current_config),
        get: Some(config_info_get),
    };

/// The instance and its audio-ports-config capability, for `callback`.
///
/// # Safety
///
/// As [`PluginInstanceState::from_plugin`].
unsafe fn extension<'a>(
    plugin: *const clap_plugin,
    callback: &str,
) -> Option<(
    &'a PluginInstanceState,
    &'a dyn PluginAudioPortsConfigExtension,
)> {
    // SAFETY: guaranteed by the caller.
    unsafe {
        PluginInstanceState::extension(plugin, callback, Via::MainThread, |runtime| {
            runtime.audio_ports_config.as_ref()
        })
    }
}

unsafe extern "C" fn count(plugin: *const clap_plugin) -> u32 {
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        unsafe { extension(plugin, "audio_ports_config.count") }
            .map_or(0, |(_, extension)| extension.config_count())
    })
}

unsafe extern "C" fn get(
    plugin: *const clap_plugin,
    index: u32,
    config: *mut clap_audio_ports_config,
) -> bool {
    ffi_bool(|| {
        // SAFETY: the host's `clap_audio_ports_config` to fill, writable for the call, or
        // null.
        let Some(config) = (unsafe { config.as_mut() }) else {
            log::warn!("audio_ports_config.get: null output pointer index={index}");
            return false;
        };
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(info) = unsafe { extension(plugin, "audio_ports_config.get") }
            .and_then(|(_, extension)| extension.config(index))
        else {
            return false;
        };
        config.id = info.id;
        fill_c_char_array(&mut config.name, &info.name);
        config.input_port_count = info.input_port_count;
        config.output_port_count = info.output_port_count;
        // Every configuration has the current main layouts, the main port first.
        let main_port_type = |port_type, is_input| {
            // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
            audio_port_type(unsafe { clap_port_type(plugin, port_type, is_input, 0) })
        };
        config.has_main_input = info.main_input.is_some();
        config.main_input_channel_count = info.main_input.map_or(0, |(channels, _)| channels);
        config.main_input_port_type = info.main_input.map_or(std::ptr::null(), |(_, port_type)| {
            main_port_type(port_type, true)
        });
        config.has_main_output = info.main_output.is_some();
        config.main_output_channel_count = info.main_output.map_or(0, |(channels, _)| channels);
        config.main_output_port_type =
            info.main_output.map_or(std::ptr::null(), |(_, port_type)| {
                main_port_type(port_type, false)
            });
        true
    })
}

unsafe extern "C" fn select(plugin: *const clap_plugin, config_id: clap_id) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((instance, extension)) =
            (unsafe { extension(plugin, "audio_ports_config.select") })
        else {
            return false;
        };
        // The port list may only change while inactive: the same guard as
        // configurable-audio-ports, so activate() can't snapshot a half-changed list.
        let Some(_guard) = instance.try_enter_lifecycle() else {
            log::warn!("audio_ports_config.select: rejected while lifecycle is busy");
            return false;
        };
        if instance.is_processor_active() {
            log::warn!("audio_ports_config.select: rejected while active");
            return false;
        }
        extension.select(config_id)
    })
}

unsafe extern "C" fn current_config(plugin: *const clap_plugin) -> clap_id {
    ffi_u32_or(CLAP_INVALID_ID, || {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        unsafe { extension(plugin, "audio_ports_config_info.current_config") }
            .and_then(|(_, extension)| extension.current_config())
            .unwrap_or(CLAP_INVALID_ID)
    })
}

unsafe extern "C" fn config_info_get(
    plugin: *const clap_plugin,
    config_id: clap_id,
    port_index: u32,
    is_input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    ffi_bool(|| {
        // SAFETY: the host's `clap_audio_port_info` to fill, writable for the call, or null.
        let Some(info) = (unsafe { info.as_mut() }) else {
            log::warn!("audio_ports_config_info.get: null output pointer");
            return false;
        };
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((port, is_current)) = unsafe { extension(plugin, "audio_ports_config_info.get") }
            .and_then(|(_, extension)| {
                let port = extension.config_port_info(config_id, port_index, is_input)?;
                Some((port, extension.current_config() == Some(config_id)))
            })
        else {
            return false;
        };
        // The current ports' speakers, which a main port has in every configuration.
        let port_type = if is_current || port.flags.is_main {
            // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
            unsafe { clap_port_type(plugin, port.port_type, is_input, port_index) }
        } else {
            port.port_type
        };
        write_audio_port_info(&port, port_type, info);
        true
    })
}

pub(super) static AUDIO_PORTS_DEFAULT_ACTIVE: NovaPluginAudioPortsDefaultActive =
    NovaPluginAudioPortsDefaultActive {
        is_default_active: Some(is_default_active),
    };

unsafe extern "C" fn is_default_active(
    plugin: *const clap_plugin,
    is_input: bool,
    index: u32,
) -> bool {
    // A port the plugin doesn't describe (or a panic) reads as active, CLAP's default.
    ffi_bool_or(true, || {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let ports = unsafe {
            PluginInstanceState::extension(
                plugin,
                "audio_ports_default_active.is_default_active",
                Via::MainThread,
                |runtime| runtime.audio_ports.as_ref(),
            )
        };
        ports
            .and_then(|(_, ports)| ports.audio_port_info(index, is_input))
            .is_none_or(|port| port.default_active)
    })
}
