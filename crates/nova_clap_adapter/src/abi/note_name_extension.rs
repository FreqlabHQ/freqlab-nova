//! CLAP note-name: the names the plugin gives keys (drum pads, articulations), with its
//! key switches named on keys it leaves unnamed. CLAP has no key-switch extension; piano
//! rolls show note names.

use clap_sys::ext::note_name::{clap_note_name, clap_plugin_note_name};
use clap_sys::plugin::clap_plugin;
use nova_plugin_api::CurrentNoteName;

use super::ffi::{ffi_bool, ffi_u32, fill_c_char_array};
use super::{PluginInstanceState, PluginRuntime, Via};

pub(super) static NOTE_NAME: clap_plugin_note_name = clap_plugin_note_name {
    count: Some(note_name_count),
    get: Some(note_name_get),
};

/// Offered to a plugin with note names or key switches.
pub(super) fn provided(runtime: &PluginRuntime) -> bool {
    runtime.note_name.is_some() || !runtime.keyswitches.is_empty()
}

/// The plugin's note names as they are now, for `callback`, then its key switches on the
/// keys none of them names; none before `plugin.init`.
///
/// # Safety
///
/// As [`PluginInstanceState::from_plugin`].
unsafe fn note_names(plugin: *const clap_plugin, callback: &str) -> Vec<CurrentNoteName> {
    // SAFETY: guaranteed by the caller.
    let Some((_, runtime)) =
        (unsafe { PluginInstanceState::initialized(plugin, callback, Via::MainThread) })
    else {
        return Vec::new();
    };
    let names = runtime
        .note_name
        .as_ref()
        .map_or_else(Vec::new, |extension| extension.current_names());
    nova_format_runtime::midnam::with_keyswitches(names, runtime.keyswitches)
}

unsafe extern "C" fn note_name_count(plugin: *const clap_plugin) -> u32 {
    // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
    ffi_u32(|| unsafe { note_names(plugin, "note_name.count") }.len() as u32)
}

unsafe extern "C" fn note_name_get(
    plugin: *const clap_plugin,
    index: u32,
    note_name: *mut clap_note_name,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let names = unsafe { note_names(plugin, "note_name.get") };
        let Some(source) = names.get(index as usize) else {
            log::warn!("note_name.get: invalid index={index}");
            return false;
        };
        // SAFETY: the host's `clap_note_name` to fill, writable for the call, or null.
        let Some(target) = (unsafe { note_name.as_mut() }) else {
            log::warn!("note_name.get: null output pointer");
            return false;
        };
        fill_c_char_array(&mut target.name, &source.name);
        target.port = source.port;
        target.key = source.key;
        target.channel = source.channel;
        true
    })
}
