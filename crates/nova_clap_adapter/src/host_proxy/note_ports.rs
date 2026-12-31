use std::sync::Arc;

use clap_sys::ext::note_name::{CLAP_EXT_NOTE_NAME, clap_host_note_name};
use clap_sys::ext::note_ports::{CLAP_EXT_NOTE_PORTS, clap_host_note_ports};

use super::{ClapHostExtension, HostExtension, HostGate, HostPtr};
use crate::convert::{NOTE_PORTS_RESCAN_FLAGS, note_dialects_from_clap};
use nova_plugin_api::{HostNotePorts, NoteDialects, NotePortsRescanFlags};

// SAFETY: `clap.note-ports` is published as a `clap_host_note_ports`.
unsafe impl ClapHostExtension for clap_host_note_ports {
    const IDS: &'static [&'static std::ffi::CStr] = &[CLAP_EXT_NOTE_PORTS];
}

// SAFETY: `clap.note-name` is published as a `clap_host_note_name`.
unsafe impl ClapHostExtension for clap_host_note_name {
    const IDS: &'static [&'static std::ffi::CStr] = &[CLAP_EXT_NOTE_NAME];
}

pub(crate) struct HostNotePortsProxy {
    note_ports: HostExtension<clap_host_note_ports>,
    note_name: HostExtension<clap_host_note_name>,
}

impl HostNotePortsProxy {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        Self {
            note_ports: HostExtension::new(host, gate.clone()),
            note_name: HostExtension::new(host, gate),
        }
    }
}

impl HostNotePorts for HostNotePortsProxy {
    fn supported_dialects(&self) -> NoteDialects {
        let Some(supported_dialects) = self
            .note_ports
            .callback("supported_dialects", |n| n.supported_dialects)
        else {
            return NoteDialects::default();
        };
        // SAFETY: `[main-thread]`, as `HostNotePorts::supported_dialects` requires.
        note_dialects_from_clap(unsafe { supported_dialects(self.note_ports.host()) })
    }

    fn rescan(&self, flags: NotePortsRescanFlags) {
        if let Some(rescan) = self.note_ports.callback("rescan", |n| n.rescan) {
            let flags = NOTE_PORTS_RESCAN_FLAGS.to_clap(flags.bits());
            // SAFETY: `[main-thread]`, as `HostNotePorts::rescan` requires.
            unsafe { rescan(self.note_ports.host(), flags) };
        }
    }

    fn note_names_changed(&self) {
        if let Some(changed) = self.note_name.callback("changed", |n| n.changed) {
            // SAFETY: `[main-thread]`, as `HostNotePorts::note_names_changed` requires.
            unsafe { changed(self.note_name.host()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::atomic::{AtomicU32, Ordering};

    use clap_sys::host::clap_host;
    use clap_sys::version::CLAP_VERSION;

    use super::*;

    static NAMES_CHANGED: AtomicU32 = AtomicU32::new(0);

    unsafe extern "C" fn names_changed(_host: *const clap_host) {
        NAMES_CHANGED.fetch_add(1, Ordering::SeqCst);
    }

    static HOST_NOTE_NAME: clap_host_note_name = clap_host_note_name {
        changed: Some(names_changed),
    };

    unsafe extern "C" fn get_extension(
        _host: *const clap_host,
        id: *const c_char,
    ) -> *const c_void {
        // SAFETY: the proxy passes a NUL-terminated extension ID.
        if unsafe { CStr::from_ptr(id) } == CLAP_EXT_NOTE_NAME {
            (&raw const HOST_NOTE_NAME).cast()
        } else {
            std::ptr::null()
        }
    }

    #[test]
    fn changed_note_names_reach_the_host_once_the_plugin_is_initialised() {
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
        // SAFETY: `host` outlives the proxy.
        let proxy = HostNotePortsProxy::new(unsafe { HostPtr::new(&raw const host) }, gate.clone());
        proxy.note_names_changed();
        assert_eq!(
            NAMES_CHANGED.load(Ordering::SeqCst),
            0,
            "inert before plugin.init"
        );
        gate.open();
        proxy.note_names_changed();
        assert_eq!(NAMES_CHANGED.load(Ordering::SeqCst), 1);
    }
}
