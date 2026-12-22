use std::sync::Arc;

use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_host_latency};

use super::{ClapHostExtension, HostExtension, HostGate, HostPtr};

// SAFETY: `clap.latency` is published as a `clap_host_latency`.
unsafe impl ClapHostExtension for clap_host_latency {
    const IDS: &'static [&'static std::ffi::CStr] = &[CLAP_EXT_LATENCY];
}

/// Adapter-internal: products ask for the notification through
/// `ActivateNotifications::latency_changed`.
pub(crate) struct HostLatencyProxy {
    latency: HostExtension<clap_host_latency>,
}

impl HostLatencyProxy {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        Self {
            latency: HostExtension::new(host, gate),
        }
    }

    /// `[main-thread & being-activated]` Only called from `plugin.activate`.
    pub(crate) fn changed(&self) {
        if let Some(changed) = self.latency.callback("changed", |l| l.changed) {
            // SAFETY: CLAP allows `changed` while the plugin is being activated, which is
            // the only place this is called from.
            unsafe { changed(self.latency.host()) };
        }
    }
}
