//! CLAP track-info, plugin side: the host says the track the plugin sits on changed.

use clap_sys::ext::track_info::clap_plugin_track_info;
use clap_sys::plugin::clap_plugin;

use super::ffi::ffi_unit;
use super::{PluginInstanceState, Via};

pub(super) static TRACK_INFO: clap_plugin_track_info = clap_plugin_track_info {
    changed: Some(track_info_changed),
};

unsafe extern "C" fn track_info_changed(plugin: *const clap_plugin) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let extension = unsafe {
            PluginInstanceState::extension(
                plugin,
                "track_info.changed",
                Via::MainThread,
                |runtime| runtime.track_info.as_ref(),
            )
        };
        if let Some((_, extension)) = extension {
            extension.changed();
        }
    })
}
