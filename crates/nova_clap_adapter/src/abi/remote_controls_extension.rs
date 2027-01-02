//! CLAP remote-controls: the plugin's pages of parameters for hardware controllers.

use clap_sys::ext::remote_controls::{clap_plugin_remote_controls, clap_remote_controls_page};
use clap_sys::plugin::clap_plugin;

use super::ffi::{ffi_bool, ffi_u32, fill_c_char_array};
use super::{PluginInstanceState, Via};

pub(super) static REMOTE_CONTROLS: clap_plugin_remote_controls = clap_plugin_remote_controls {
    count: Some(remote_controls_count),
    get: Some(remote_controls_get),
};

/// The plugin's remote-control pages as they are now, for `callback`; none before
/// `plugin.init`.
///
/// # Safety
///
/// As [`PluginInstanceState::from_plugin`].
unsafe fn pages(
    plugin: *const clap_plugin,
    callback: &str,
) -> Vec<nova_plugin_api::CurrentRemoteControlsPage> {
    // SAFETY: guaranteed by the caller.
    unsafe {
        PluginInstanceState::extension(plugin, callback, Via::MainThread, |runtime| {
            runtime.remote_controls.as_ref()
        })
    }
    .map_or_else(Vec::new, |(_, extension)| extension.current_pages())
}

unsafe extern "C" fn remote_controls_count(plugin: *const clap_plugin) -> u32 {
    // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
    ffi_u32(|| unsafe { pages(plugin, "remote_controls.count") }.len() as u32)
}

unsafe extern "C" fn remote_controls_get(
    plugin: *const clap_plugin,
    page_index: u32,
    page: *mut clap_remote_controls_page,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let pages = unsafe { pages(plugin, "remote_controls.get") };
        let Some(source) = pages.get(page_index as usize) else {
            log::warn!("remote_controls.get: invalid page_index={page_index}");
            return false;
        };
        // SAFETY: the host's `clap_remote_controls_page` to fill, writable for the call, or
        // null.
        let Some(page) = (unsafe { page.as_mut() }) else {
            log::warn!("remote_controls.get: null output pointer");
            return false;
        };
        fill_c_char_array(&mut page.section_name, &source.section);
        fill_c_char_array(&mut page.page_name, &source.name);
        page.page_id = source.id;
        page.param_ids = source.params;
        page.is_for_preset = false;
        true
    })
}
