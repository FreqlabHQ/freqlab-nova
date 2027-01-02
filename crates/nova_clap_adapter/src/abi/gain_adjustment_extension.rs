//! CLAP gain-adjustment metering (draft): the plugin's gain reduction on the host's meters,
//! from its `gain-reduction` meter parameter.

use clap_sys::plugin::clap_plugin;

use super::ffi::ffi_f64;
use super::{PluginInstanceState, Via};
use crate::clap_draft::ClapPluginGainAdjustmentMetering;

pub(super) static GAIN_ADJUSTMENT_METERING: ClapPluginGainAdjustmentMetering =
    ClapPluginGainAdjustmentMetering {
        get: Some(gain_adjustment_get),
    };

/// Offered only to a plugin with a gain-reduction meter in dB.
pub(super) fn provided(runtime: &super::PluginRuntime) -> bool {
    runtime.parameters.gain_adjustment_db().is_some()
}

/// The meter's last value while the plugin processes; 0 dB, no adjustment, while it
/// doesn't, as the extension asks.
unsafe extern "C" fn gain_adjustment_get(plugin: *const clap_plugin) -> f64 {
    ffi_f64(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((instance, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "gain_adjustment_metering.get", Via::Realtime)
        }) else {
            return 0.0;
        };
        if !instance.is_processor_active() {
            return 0.0;
        }
        runtime.parameters.gain_adjustment_db().unwrap_or(0.0)
    })
}
