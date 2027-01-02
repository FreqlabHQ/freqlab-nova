use std::ffi::c_char;
use std::ptr;

use clap_sys::ext::audio_ports::{
    CLAP_AUDIO_PORT_IS_MAIN, CLAP_AUDIO_PORT_PREFERS_64BITS,
    CLAP_AUDIO_PORT_REQUIRES_COMMON_SAMPLE_SIZE, CLAP_AUDIO_PORT_SUPPORTS_64BITS, CLAP_PORT_MONO,
    CLAP_PORT_STEREO, clap_audio_port_info, clap_plugin_audio_ports,
};
use clap_sys::id::CLAP_INVALID_ID;
use clap_sys::plugin::clap_plugin;

use super::ffi::{ffi_bool, ffi_u32, fill_c_char_array};
use super::{PluginInstanceState, Via};
use crate::convert::flag_bits;
use nova_plugin_api::{AudioPortFlags, AudioPortInfo, AudioPortType};

pub(super) static AUDIO_PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports {
    count: Some(audio_ports_count),
    get: Some(audio_ports_get),
};

unsafe extern "C" fn audio_ports_count(plugin: *const clap_plugin, is_input: bool) -> u32 {
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let audio_ports = unsafe {
            PluginInstanceState::extension(plugin, "audio_ports.count", Via::Realtime, |runtime| {
                runtime.audio_ports.as_ref()
            })
        };
        audio_ports.map_or(0, |(_, audio_ports)| audio_ports.audio_port_count(is_input))
    })
}

unsafe extern "C" fn audio_ports_get(
    plugin: *const clap_plugin,
    index: u32,
    is_input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    ffi_bool(|| {
        // SAFETY: the host's `clap_audio_port_info` to fill, writable for the call, or null.
        let Some(info) = (unsafe { info.as_mut() }) else {
            nova_log::rtwarn!(
                "audio_ports.get: null output pointer index={index} is_input={is_input}"
            );
            return false;
        };
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, audio_ports)) = (unsafe {
            PluginInstanceState::extension(plugin, "audio_ports.get", Via::Realtime, |runtime| {
                runtime.audio_ports.as_ref()
            })
        }) else {
            return false;
        };
        let Some(port) = audio_ports.audio_port_info(index, is_input) else {
            nova_log::rtwarn!("audio_ports.get: invalid index={index} is_input={is_input}");
            return false;
        };
        // SAFETY: as above.
        let port_type = unsafe {
            super::surround_extension::clap_port_type(plugin, port.port_type, is_input, index)
        };
        write_audio_port_info(&port, port_type, info);
        true
    })
}

/// Fills a CLAP port description (audio-ports and audio-ports-config-info), with the port
/// type CLAP hosts are told (`surround_extension::clap_port_type`).
pub(super) fn write_audio_port_info(
    port: &AudioPortInfo,
    port_type: AudioPortType,
    info: &mut clap_audio_port_info,
) {
    info.id = port.id;
    info.flags = audio_port_flags(port.flags);
    info.channel_count = port.channel_count;
    info.port_type = audio_port_type(port_type);
    info.in_place_pair = port.in_place_pair.unwrap_or(CLAP_INVALID_ID);
    fill_c_char_array(&mut info.name, &port.name);
}

fn audio_port_flags(flags: AudioPortFlags) -> u32 {
    flag_bits(&[
        (flags.is_main, CLAP_AUDIO_PORT_IS_MAIN),
        (flags.supports_64bits, CLAP_AUDIO_PORT_SUPPORTS_64BITS),
        (flags.prefers_64bits, CLAP_AUDIO_PORT_PREFERS_64BITS),
        (
            flags.requires_common_sample_size,
            CLAP_AUDIO_PORT_REQUIRES_COMMON_SAMPLE_SIZE,
        ),
    ])
}

pub(super) fn audio_port_type(port_type: AudioPortType) -> *const c_char {
    match port_type {
        AudioPortType::Unspecified => ptr::null(),
        AudioPortType::Mono => CLAP_PORT_MONO.as_ptr(),
        AudioPortType::Stereo => CLAP_PORT_STEREO.as_ptr(),
        AudioPortType::Surround => clap_sys::ext::surround::CLAP_PORT_SURROUND.as_ptr(),
        AudioPortType::Ambisonic => clap_sys::ext::ambisonic::CLAP_PORT_AMBISONIC.as_ptr(),
    }
}
