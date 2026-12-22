use clap_sys::ext::tail::clap_plugin_tail;
use clap_sys::plugin::clap_plugin;

use super::ffi::ffi_u32;
use super::{PluginInstanceState, Via};

pub(super) static TAIL: clap_plugin_tail = clap_plugin_tail {
    get: Some(tail_get),
};

unsafe extern "C" fn tail_get(plugin: *const clap_plugin) -> u32 {
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let tail = unsafe {
            PluginInstanceState::extension(plugin, "tail.get", Via::Realtime, |runtime| {
                runtime.tail.as_ref()
            })
        };
        tail.map_or(0, |(_, tail)| tail.tail_frames())
    })
}
