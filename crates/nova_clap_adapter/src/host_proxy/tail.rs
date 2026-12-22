use std::sync::Arc;

use clap_sys::ext::tail::{CLAP_EXT_TAIL, clap_host_tail};
use clap_sys::host::clap_host;

use super::{ClapHostExtension, HostExtension, HostGate, HostPtr};
use nova_plugin_api::HostTail;

// SAFETY: `clap.tail` is published as a `clap_host_tail`.
unsafe impl ClapHostExtension for clap_host_tail {
    const IDS: &'static [&'static std::ffi::CStr] = &[CLAP_EXT_TAIL];
}

/// Resolves `clap_host_tail.changed` during activation and hands the active processor a
/// handle that calls it without any lookup.
pub(crate) struct HostTailFactory {
    tail: HostExtension<clap_host_tail>,
}

impl HostTailFactory {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        Self {
            tail: HostExtension::new(host, gate),
        }
    }

    /// `[main-thread]` `None` when the host has no `clap_host_tail.changed`.
    pub(crate) fn create_handle(&self) -> Option<Box<dyn HostTail>> {
        let changed = self.tail.callback("changed", |t| t.changed)?;
        Some(Box::new(HostTailProxy {
            host: self.tail.host,
            changed,
        }))
    }
}

struct HostTailProxy {
    host: HostPtr,
    changed: unsafe extern "C" fn(host: *const clap_host),
}

impl HostTail for HostTailProxy {
    fn changed(&mut self) {
        // SAFETY: `changed` is `[audio-thread]` in CLAP. The handle lives in the active
        // processor, which only runs on the audio thread, and is dropped at deactivation,
        // before the host can go away.
        unsafe { (self.changed)(self.host.get()) };
    }
}
