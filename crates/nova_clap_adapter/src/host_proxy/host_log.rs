use std::ffi::CString;
use std::sync::Arc;

use clap_sys::ext::log::{
    CLAP_EXT_LOG, CLAP_LOG_ERROR, CLAP_LOG_WARNING, clap_host_log, clap_log_severity,
};

use super::{ClapHostExtension, HostExtension, HostGate, HostPtr};

// SAFETY: `clap.log` is published as a `clap_host_log`.
unsafe impl ClapHostExtension for clap_host_log {
    const IDS: &'static [&'static std::ffi::CStr] = &[CLAP_EXT_LOG];
}

/// Adapter-internal: the host's log, for the plugin's warnings and faults. Messages go
/// to Nova's own log as well; this copy is for the host's console.
pub(crate) struct HostLogProxy {
    log: HostExtension<clap_host_log>,
}

impl HostLogProxy {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        Self {
            log: HostExtension::new(host, gate),
        }
    }

    /// `[thread-safe]` Logs `message` through the host. Allocates: not for the audio
    /// thread.
    pub(crate) fn log(&self, severity: clap_log_severity, message: &str) {
        let Some(_call) = self.log.enter() else {
            return;
        };
        let Some(log) = self.log.callback("log", |l| l.log) else {
            return;
        };
        let Ok(message) = CString::new(message.replace('\0', " ")) else {
            return;
        };
        // SAFETY: `[thread-safe]` in CLAP; `_call` keeps `plugin.destroy` (and so the
        // host's teardown) from completing during the call; `message` outlives it.
        unsafe { log(self.log.host(), severity, message.as_ptr()) };
    }

    /// The forward [`nova_log::forward_warnings`] takes, for this host's log: warnings as
    /// warnings, errors as errors.
    pub(crate) fn forward(self: &Arc<Self>) -> nova_log::Forward {
        let proxy = Arc::clone(self);
        Arc::new(move |level, message: &str| {
            let severity = match level {
                log::Level::Error => CLAP_LOG_ERROR,
                _ => CLAP_LOG_WARNING,
            };
            proxy.log(severity, message);
        })
    }
}
