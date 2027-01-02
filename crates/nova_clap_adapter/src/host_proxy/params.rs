use std::sync::Arc;

use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_host_params};
use clap_sys::ext::remote_controls::{
    CLAP_EXT_REMOTE_CONTROLS, CLAP_EXT_REMOTE_CONTROLS_COMPAT, clap_host_remote_controls,
};

use super::{ClapHostExtension, Holdback, HostExtension, HostGate, HostPtr};
use crate::convert::{PARAM_CLEAR_FLAGS, PARAM_RESCAN_FLAGS};
use crate::nova_h::{HOST_MIDI_MAPPING, NovaHostMidiMapping};
use nova_plugin_api::{HostParams, ParamClearFlags, ParamRescanFlags};

// SAFETY: `clap.params` is published as a `clap_host_params`.
unsafe impl ClapHostExtension for clap_host_params {
    const IDS: &'static [&'static std::ffi::CStr] = &[CLAP_EXT_PARAMS];
}

// SAFETY: `clap.remote-controls/2` and its draft name are published as a
// `clap_host_remote_controls`, the same layout.
unsafe impl ClapHostExtension for clap_host_remote_controls {
    const IDS: &'static [&'static std::ffi::CStr] =
        &[CLAP_EXT_REMOTE_CONTROLS, CLAP_EXT_REMOTE_CONTROLS_COMPAT];
}

// SAFETY: clap-wrapper publishes this ID as a `nova_host_midi_mapping_t`, which the struct
// mirrors (`crate::nova_h`).
unsafe impl ClapHostExtension for NovaHostMidiMapping {
    const IDS: &'static [&'static std::ffi::CStr] = &[HOST_MIDI_MAPPING];
}

pub(crate) struct HostParamsProxy {
    params: HostExtension<clap_host_params>,
    remote_controls: HostExtension<clap_host_remote_controls>,
    /// The VST3 and AU wrappers' news of a changed MIDI mapping.
    midi_mapping: HostExtension<NovaHostMidiMapping>,
    /// Rescans held while a preset loads.
    held_rescans: Holdback,
}

impl HostParamsProxy {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        Self {
            params: HostExtension::new(host, gate.clone()),
            remote_controls: HostExtension::new(host, gate.clone()),
            midi_mapping: HostExtension::new(host, gate),
            held_rescans: Holdback::new(),
        }
    }

    /// `[main-thread]` Holds this thread's rescans until
    /// [`send_held_rescans`](Self::send_held_rescans) ([`Holdback`]).
    pub(crate) fn hold_rescans(&self) {
        self.held_rescans.hold();
    }

    /// `[main-thread]` Ends the hold and sends the rescans it kept, as one.
    pub(crate) fn send_held_rescans(&self) {
        let held = ParamRescanFlags::from_bits_truncate(self.held_rescans.release());
        if !held.is_empty() {
            self.rescan(held);
        }
    }

    /// `[main-thread]` Tells the host every parameter value may have changed (after a state
    /// load).
    pub(crate) fn rescan_values(&self) {
        self.rescan(ParamRescanFlags::VALUES);
    }
}

impl HostParams for HostParamsProxy {
    fn request_flush(&self) {
        // Product code may call this from any of its threads, so the call is one
        // `plugin.destroy` waits for.
        let Some(_call) = self.params.enter() else {
            return;
        };
        if let Some(request_flush) = self.params.callback("request_flush", |p| p.request_flush) {
            // SAFETY: `request_flush` is `[thread-safe, !audio-thread]` in CLAP, the contract
            // `HostParams::request_flush` passes on to plugin code; `_call` keeps the host
            // alive across it.
            unsafe { request_flush(self.params.host()) };
        }
    }

    fn rescan(&self, flags: ParamRescanFlags) {
        if self.held_rescans.keep(flags.bits()) {
            return;
        }
        if let Some(rescan) = self.params.callback("rescan", |p| p.rescan) {
            let flags = PARAM_RESCAN_FLAGS.to_clap(flags.bits());
            // SAFETY: `[main-thread]`, as `HostParams::rescan` and `rescan_values` require.
            unsafe { rescan(self.params.host(), flags) };
        }
    }

    fn remote_controls_changed(&self) {
        if let Some(changed) = self.remote_controls.callback("changed", |r| r.changed) {
            // SAFETY: `[main-thread]`, as `HostParams::remote_controls_changed` requires.
            unsafe { changed(self.remote_controls.host()) };
        }
    }

    fn midi_mappings_changed(&self) {
        if let Some(changed) = self.midi_mapping.callback("changed", |m| m.changed) {
            // SAFETY: `[main-thread]`, as `HostParams::midi_mappings_changed` requires.
            unsafe { changed(self.midi_mapping.host()) };
        }
    }

    fn clear(&self, param_id: u32, flags: ParamClearFlags) {
        if let Some(clear) = self.params.callback("clear", |p| p.clear) {
            let flags = PARAM_CLEAR_FLAGS.to_clap(flags.bits());
            // SAFETY: `[main-thread]`, as `HostParams::clear` requires.
            unsafe { clear(self.params.host(), param_id, flags) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::Duration;

    use clap_sys::host::clap_host;
    use clap_sys::version::CLAP_VERSION;

    use super::*;

    static FLUSHES: AtomicU32 = AtomicU32::new(0);
    static IN_FLUSH: AtomicBool = AtomicBool::new(false);
    static FINISH_FLUSH: AtomicBool = AtomicBool::new(false);

    /// A host whose `request_flush` stays inside the call until the test lets it go.
    unsafe extern "C" fn slow_request_flush(_host: *const clap_host) {
        IN_FLUSH.store(true, Ordering::SeqCst);
        while !FINISH_FLUSH.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        FLUSHES.fetch_add(1, Ordering::SeqCst);
    }

    static HOST_PARAMS: clap_host_params = clap_host_params {
        rescan: None,
        clear: None,
        request_flush: Some(slow_request_flush),
    };

    unsafe extern "C" fn get_extension(
        _host: *const clap_host,
        id: *const c_char,
    ) -> *const c_void {
        // SAFETY: the proxy passes a NUL-terminated extension ID.
        if unsafe { CStr::from_ptr(id) } == CLAP_EXT_PARAMS {
            (&raw const HOST_PARAMS).cast()
        } else {
            std::ptr::null()
        }
    }

    /// `request_flush` is thread-safe, so a plugin's thread can be inside the host's
    /// callback when `plugin.destroy` starts. Destroy (closing the gate) waits for that
    /// call, and a request after it never reaches the host, which may be freed by then.
    #[test]
    fn destroy_waits_for_a_flush_request_in_flight_and_refuses_later_ones() {
        let host = clap_host {
            clap_version: CLAP_VERSION,
            host_data: std::ptr::null_mut(),
            name: c"Test Host".as_ptr(),
            vendor: c"".as_ptr(),
            url: c"".as_ptr(),
            version: c"".as_ptr(),
            get_extension: Some(get_extension),
            request_restart: None,
            request_process: None,
            request_callback: None,
        };
        let gate = HostGate::new();
        // SAFETY: `host` outlives the proxy and every thread below.
        let proxy = HostParamsProxy::new(unsafe { HostPtr::new(&raw const host) }, gate.clone());

        proxy.request_flush();
        assert_eq!(
            FLUSHES.load(Ordering::SeqCst),
            0,
            "inert before plugin.init"
        );

        gate.open();
        let closed = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| proxy.request_flush());
            while !IN_FLUSH.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            scope.spawn(|| {
                gate.close();
                closed.store(true, Ordering::SeqCst);
            });
            std::thread::sleep(Duration::from_millis(50));
            assert!(
                !closed.load(Ordering::SeqCst),
                "destroy returned while the host was still being called"
            );
            FINISH_FLUSH.store(true, Ordering::SeqCst);
        });
        assert!(closed.load(Ordering::SeqCst));
        assert_eq!(FLUSHES.load(Ordering::SeqCst), 1);

        proxy.request_flush();
        assert_eq!(FLUSHES.load(Ordering::SeqCst), 1, "no call after destroy");
    }

    static PAGES_CHANGED: AtomicU32 = AtomicU32::new(0);

    unsafe extern "C" fn pages_changed(_host: *const clap_host) {
        PAGES_CHANGED.fetch_add(1, Ordering::SeqCst);
    }

    static HOST_REMOTE_CONTROLS: clap_host_remote_controls = clap_host_remote_controls {
        changed: Some(pages_changed),
        suggest_page: None,
    };

    /// A host that knows remote controls only by the draft's ID.
    unsafe extern "C" fn get_draft_remote_controls(
        _host: *const clap_host,
        id: *const c_char,
    ) -> *const c_void {
        // SAFETY: the proxy passes a NUL-terminated extension ID.
        if unsafe { CStr::from_ptr(id) } == CLAP_EXT_REMOTE_CONTROLS_COMPAT {
            (&raw const HOST_REMOTE_CONTROLS).cast()
        } else {
            std::ptr::null()
        }
    }

    #[test]
    fn changed_pages_reach_a_host_that_knows_remote_controls_by_the_drafts_id() {
        let host = clap_host {
            clap_version: CLAP_VERSION,
            host_data: std::ptr::null_mut(),
            name: c"Test Host".as_ptr(),
            vendor: c"".as_ptr(),
            url: c"".as_ptr(),
            version: c"".as_ptr(),
            get_extension: Some(get_draft_remote_controls),
            request_restart: None,
            request_process: None,
            request_callback: None,
        };
        let gate = HostGate::new();
        // SAFETY: `host` outlives the proxy.
        let proxy = HostParamsProxy::new(unsafe { HostPtr::new(&raw const host) }, gate.clone());
        gate.open();
        proxy.remote_controls_changed();
        assert_eq!(PAGES_CHANGED.load(Ordering::SeqCst), 1);
    }

    static MAPPINGS_CHANGED: AtomicU32 = AtomicU32::new(0);

    unsafe extern "C" fn mappings_changed(_host: *const clap_host) {
        MAPPINGS_CHANGED.fetch_add(1, Ordering::SeqCst);
    }

    static HOST_MIDI_MAPPING_EXT: NovaHostMidiMapping = NovaHostMidiMapping {
        changed: Some(mappings_changed),
    };

    unsafe extern "C" fn get_midi_mapping(
        _host: *const clap_host,
        id: *const c_char,
    ) -> *const c_void {
        // SAFETY: the proxy passes a NUL-terminated extension ID.
        if unsafe { CStr::from_ptr(id) } == HOST_MIDI_MAPPING {
            (&raw const HOST_MIDI_MAPPING_EXT).cast()
        } else {
            std::ptr::null()
        }
    }

    #[test]
    fn a_changed_midi_mapping_reaches_a_wrapper_that_offers_the_notice() {
        let host = clap_host {
            clap_version: CLAP_VERSION,
            host_data: std::ptr::null_mut(),
            name: c"Test Host".as_ptr(),
            vendor: c"".as_ptr(),
            url: c"".as_ptr(),
            version: c"".as_ptr(),
            get_extension: Some(get_midi_mapping),
            request_restart: None,
            request_process: None,
            request_callback: None,
        };
        let gate = HostGate::new();
        // SAFETY: `host` outlives the proxy.
        let proxy = HostParamsProxy::new(unsafe { HostPtr::new(&raw const host) }, gate.clone());
        proxy.midi_mappings_changed();
        assert_eq!(
            MAPPINGS_CHANGED.load(Ordering::SeqCst),
            0,
            "inert before plugin.init"
        );
        gate.open();
        proxy.midi_mappings_changed();
        assert_eq!(MAPPINGS_CHANGED.load(Ordering::SeqCst), 1);
    }
}
