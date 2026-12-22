use std::ffi::{CStr, CString};
use std::sync::Arc;

use clap_sys::ext::preset_load::{CLAP_EXT_PRESET_LOAD, clap_host_preset_load};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_host_state};
use clap_sys::factory::preset_discovery::CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN;

use super::{ClapHostExtension, Holdback, HostExtension, HostGate, HostPtr};
use nova_plugin_api::HostState;

// SAFETY: `clap.state` is published as a `clap_host_state`.
unsafe impl ClapHostExtension for clap_host_state {
    const IDS: &'static [&'static CStr] = &[CLAP_EXT_STATE];
}

// SAFETY: `clap.preset-load` is published as a `clap_host_preset_load`.
unsafe impl ClapHostExtension for clap_host_preset_load {
    const IDS: &'static [&'static CStr] = &[CLAP_EXT_PRESET_LOAD];
}

pub(crate) struct HostStateProxy {
    state: HostExtension<clap_host_state>,
    preset_load: HostExtension<clap_host_preset_load>,
    /// The dirty mark, held while a preset loads.
    held_dirty: Holdback,
}

impl HostStateProxy {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        Self {
            state: HostExtension::new(host, gate.clone()),
            preset_load: HostExtension::new(host, gate),
            held_dirty: Holdback::new(),
        }
    }

    /// `[main-thread]` Holds this thread's dirty marks until
    /// [`send_held_dirty`](Self::send_held_dirty) ([`Holdback`]).
    pub(crate) fn hold_dirty(&self) {
        self.held_dirty.hold();
    }

    /// `[main-thread]` Ends the hold and marks the state dirty if it was asked to.
    pub(crate) fn send_held_dirty(&self) {
        if self.held_dirty.release() != 0 {
            self.mark_dirty();
        }
    }

    /// The host's preset-load extension, which `clap_plugin_preset_load` reports back to.
    pub(crate) fn preset_load(&self) -> &HostExtension<clap_host_preset_load> {
        &self.preset_load
    }
}

impl HostState for HostStateProxy {
    fn preset_loaded(&self, load_key: &str) {
        let Some(loaded) = self.preset_load.callback("loaded", |p| p.loaded) else {
            return;
        };
        let Ok(key) = CString::new(load_key) else {
            log::warn!("host_preset_load.loaded: load key contains a NUL byte: {load_key:?}");
            return;
        };
        // SAFETY: `loaded` is `[main-thread]`, as `HostState::preset_loaded` requires. A
        // plugin-location preset has no location string, and `key` outlives the call.
        unsafe {
            loaded(
                self.preset_load.host(),
                CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
                std::ptr::null(),
                key.as_ptr(),
            )
        };
    }

    fn mark_dirty(&self) {
        if self.held_dirty.keep(1) {
            return;
        }
        if let Some(mark_dirty) = self.state.callback("mark_dirty", |s| s.mark_dirty) {
            // SAFETY: `[main-thread]`, as `HostState::mark_dirty` requires.
            unsafe { mark_dirty(self.state.host()) };
        }
    }
}
