use std::sync::atomic::Ordering;

use clap_sys::ext::latency::clap_plugin_latency;
use clap_sys::plugin::clap_plugin;

use super::ffi::ffi_u32;
use super::{PluginInstanceState, Via};

pub(super) static LATENCY: clap_plugin_latency = clap_plugin_latency {
    get: Some(latency_get),
};

unsafe extern "C" fn latency_get(plugin: *const clap_plugin) -> u32 {
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((instance, runtime)) =
            (unsafe { PluginInstanceState::initialized(plugin, "latency.get", Via::MainThread) })
        else {
            return 0;
        };
        let Some(latency) = runtime.latency.as_ref() else {
            // Offered without the plugin's extension (`quirks`: the AAX wrapper calls it
            // unchecked). Wrappers and hosts poll this, so the missing extension, already
            // reported at `plugin.init`, is warned about once.
            if !instance
                .missing_latency_warned
                .swap(true, Ordering::Relaxed)
            {
                log::warn!("latency.get: plugin has no latency support; returning zero latency");
            }
            return 0;
        };
        latency.latency_frames()
    })
}
