use clap_sys::ext::note_ports::{clap_note_port_info, clap_plugin_note_ports};
use clap_sys::plugin::clap_plugin;

use super::ffi::{ffi_bool, ffi_u32, fill_c_char_array};
use super::{PluginInstanceState, Via};
use crate::convert::note_dialects_to_clap;

pub(super) static NOTE_PORTS: clap_plugin_note_ports = clap_plugin_note_ports {
    count: Some(note_ports_count),
    get: Some(note_ports_get),
};

unsafe extern "C" fn note_ports_count(plugin: *const clap_plugin, is_input: bool) -> u32 {
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let note_ports = unsafe {
            PluginInstanceState::extension(plugin, "note_ports.count", Via::Realtime, |runtime| {
                runtime.note_ports.as_ref()
            })
        };
        note_ports.map_or(0, |(_, note_ports)| note_ports.note_port_count(is_input))
    })
}

unsafe extern "C" fn note_ports_get(
    plugin: *const clap_plugin,
    index: u32,
    is_input: bool,
    info: *mut clap_note_port_info,
) -> bool {
    ffi_bool(|| {
        // SAFETY: the host's `clap_note_port_info` to fill, writable for the call, or null.
        let Some(info) = (unsafe { info.as_mut() }) else {
            nova_log::rtwarn!(
                "note_ports.get: null output pointer index={index} is_input={is_input}"
            );
            return false;
        };
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((instance, note_ports)) = (unsafe {
            PluginInstanceState::extension(plugin, "note_ports.get", Via::Realtime, |runtime| {
                runtime.note_ports.as_ref()
            })
        }) else {
            return false;
        };
        let port = note_ports.note_port_info(index, is_input).or_else(|| {
            (is_input && instance.answers_missing_input_note_port_with_output)
                .then(|| note_ports.note_port_info(index, false))
                .flatten()
        });
        let Some(port) = port else {
            nova_log::rtwarn!("note_ports.get: invalid index={index} is_input={is_input}");
            return false;
        };
        info.id = port.id;
        info.supported_dialects = note_dialects_to_clap(port.supported_dialects);
        info.preferred_dialect = note_dialects_to_clap(port.preferred_dialect);
        fill_c_char_array(&mut info.name, &port.name);
        true
    })
}
