//! Nova's automation-state extension: the host's automation mode for the plugin's track.
//! The ABI is `crate::nova_h`.

use clap_sys::plugin::clap_plugin;

use super::ffi::ffi_unit;
use super::{PluginInstanceState, Via};
use crate::nova_h::{AUTOMATION_READ, AUTOMATION_WRITE, NovaPluginAutomationState};

pub(super) static AUTOMATION_STATE: NovaPluginAutomationState = NovaPluginAutomationState {
    set: Some(automation_state_set),
};

unsafe extern "C" fn automation_state_set(plugin: *const clap_plugin, state: u32) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let extension = unsafe {
            PluginInstanceState::extension(
                plugin,
                "automation_state.set",
                Via::MainThread,
                |runtime| runtime.automation_state.as_ref(),
            )
        };
        if let Some((_, extension)) = extension {
            // Bits this version doesn't know are ignored.
            extension.set_automation_state(nova_plugin_api::HostAutomationState {
                read: state & AUTOMATION_READ != 0,
                write: state & AUTOMATION_WRITE != 0,
            });
        }
    })
}
