use std::sync::Arc;

use clap_sys::ext::note_ports::{CLAP_EXT_NOTE_PORTS, clap_host_note_ports};

use super::{ClapHostExtension, HostExtension, HostGate, HostPtr};
use crate::convert::{NOTE_PORTS_RESCAN_FLAGS, note_dialects_from_clap};
use nova_plugin_api::{HostNotePorts, NoteDialects, NotePortsRescanFlags};

// SAFETY: `clap.note-ports` is published as a `clap_host_note_ports`.
unsafe impl ClapHostExtension for clap_host_note_ports {
    const IDS: &'static [&'static std::ffi::CStr] = &[CLAP_EXT_NOTE_PORTS];
}

pub(crate) struct HostNotePortsProxy {
    note_ports: HostExtension<clap_host_note_ports>,
}

impl HostNotePortsProxy {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        Self {
            note_ports: HostExtension::new(host, gate),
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
}
