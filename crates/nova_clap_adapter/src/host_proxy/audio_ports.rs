use std::sync::Arc;

use clap_sys::ext::audio_ports::{CLAP_EXT_AUDIO_PORTS, clap_host_audio_ports};

use super::{ClapHostExtension, HostExtension, HostGate, HostPtr};
use crate::convert::AUDIO_PORTS_RESCAN_FLAGS;
use nova_plugin_api::{AudioPortsRescanFlags, HostAudioPorts};

// SAFETY: `clap.audio-ports` is published as a `clap_host_audio_ports`.
unsafe impl ClapHostExtension for clap_host_audio_ports {
    const IDS: &'static [&'static std::ffi::CStr] = &[CLAP_EXT_AUDIO_PORTS];
}

pub(crate) struct HostAudioPortsProxy {
    audio_ports: HostExtension<clap_host_audio_ports>,
}

impl HostAudioPortsProxy {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        Self {
            audio_ports: HostExtension::new(host, gate),
        }
    }
}

impl HostAudioPorts for HostAudioPortsProxy {
    fn is_rescan_flag_supported(&self, flag: AudioPortsRescanFlags) -> bool {
        let Some(is_rescan_flag_supported) = self
            .audio_ports
            .callback("is_rescan_flag_supported", |a| a.is_rescan_flag_supported)
        else {
            return false;
        };
        let flag = AUDIO_PORTS_RESCAN_FLAGS.to_clap(flag.bits());
        // SAFETY: `[main-thread]`, as `HostAudioPorts::is_rescan_flag_supported` requires.
        unsafe { is_rescan_flag_supported(self.audio_ports.host(), flag) }
    }

    fn rescan(&self, flags: AudioPortsRescanFlags) {
        if let Some(rescan) = self.audio_ports.callback("rescan", |a| a.rescan) {
            let flags = AUDIO_PORTS_RESCAN_FLAGS.to_clap(flags.bits());
            // SAFETY: `[main-thread]`, as `HostAudioPorts::rescan` requires.
            unsafe { rescan(self.audio_ports.host(), flags) };
        }
    }
}
