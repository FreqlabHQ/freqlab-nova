//! The host as the plugin core sees it: one proxy per instance implementing every `Host*`
//! trait over the controller's `IComponentHandler` (and the interfaces that extend it:
//! bus activation, `IProgress`), the host's `ITransportControl`, the view's `IPlugFrame`
//! and the main thread's idle tick.
//!
//! Calls that VST3 only allows on the UI thread (`restartComponent`, `performEdit`,
//! `resizeView`) are made at once from the UI thread and otherwise recorded for the next
//! idle tick, never from `setActive` or `process`.
//!
//! The requests the core lets a plugin raise from any thread (`request_flush`,
//! `request_restart`, `request_callback`, `progress`) only set a flag in the [`Requests`] the proxy
//! shares with its instance. They never take a reference to the instance, so a worker
//! thread can't end up holding the last one and tear the plugin down off the UI thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use nova_plugin_api::{
    AudioPortsRescanFlags, CallbackGate, GuiSize, HostAudioPorts, HostGui, HostLifecycle,
    HostNotePorts, HostParams, HostRunLoop, HostState, HostTail, NoteDialects,
    NotePortsRescanFlags, ParamClearFlags, ParamRescanFlags, PluginError, PluginResult,
    PosixFdFlags, ProgressKind, TrackInfo, TransportRequest,
};

use crate::instance::{Instance, Requests};

pub(crate) struct HostProxy {
    instance: OnceLock<Weak<Instance>>,
    requests: Arc<Requests>,
    /// The proxies stay inert until the instance's capabilities are frozen
    /// (`PluginInstance::host_extensions_ready`).
    live: AtomicBool,
    /// A main-thread callback the plugin asked for while the proxy was inert (its worker
    /// starts as the plugin is created): served once the instance stands.
    early_callback: CallbackGate,
}

impl HostProxy {
    pub(crate) fn new(requests: Arc<Requests>) -> Self {
        Self {
            instance: OnceLock::new(),
            requests,
            live: AtomicBool::new(false),
            early_callback: CallbackGate::new(),
        }
    }

    pub(crate) fn bind(&self, instance: Weak<Instance>) {
        let _ = self.instance.set(instance);
        self.live.store(true, Ordering::Release);
        if self.early_callback.open() {
            self.requests.callback.store(true, Ordering::Release);
        }
    }

    /// Runs a `[main-thread]` request against the instance, once it stands.
    fn with<R>(&self, fallback: R, call: impl FnOnce(&Instance) -> R) -> R {
        if !self.live.load(Ordering::Acquire) {
            return fallback;
        }
        match self.instance.get().and_then(Weak::upgrade) {
            Some(instance) => call(&instance),
            None => fallback,
        }
    }
}

impl HostParams for HostProxy {
    fn request_flush(&self) {
        self.requests.flush.store(true, Ordering::Release);
    }

    fn rescan(&self, flags: ParamRescanFlags) {
        self.with((), |instance| instance.rescan_params(flags));
    }

    fn clear(&self, param_id: u32, _flags: ParamClearFlags) {
        // VST3 has no way to make a host forget a parameter's automation.
        log::info!("vst3: params.clear({param_id}) has no VST3 equivalent");
    }

    fn midi_mappings_changed(&self) {
        self.requests
            .midi_mapping_changed
            .store(true, Ordering::Release);
    }
}

impl HostState for HostProxy {
    fn mark_dirty(&self) {
        self.with((), Instance::mark_dirty);
    }

    fn preset_loaded(&self, load_key: &str) {
        self.with((), |instance| instance.preset_loaded(load_key));
    }

    fn presets_changed(&self) {
        self.requests.presets_changed.store(true, Ordering::Release);
    }

    fn progress(&self, kind: ProgressKind, fraction: Option<f64>) {
        use crate::instance::progress::{encode, slot};
        self.requests.progress[slot(kind)].store(encode(fraction), Ordering::Release);
    }
}

impl HostAudioPorts for HostProxy {
    fn is_rescan_flag_supported(&self, flag: AudioPortsRescanFlags) -> bool {
        !flag.is_empty()
    }

    fn rescan(&self, flags: AudioPortsRescanFlags) {
        self.with((), |instance| instance.rescan_audio_ports(flags));
    }

    fn request_bus_active(&self, is_input: bool, index: u32, active: bool) -> bool {
        self.with(false, |instance| {
            instance.request_bus_active(is_input, index, active)
        })
    }
}

impl HostNotePorts for HostProxy {
    fn supported_dialects(&self) -> NoteDialects {
        NoteDialects::NOTE | NoteDialects::MIDI
    }

    fn rescan(&self, _flags: NotePortsRescanFlags) {
        // Event buses can only change while inactive, with the audio buses.
        log::info!("vst3: note_ports.rescan has no VST3 equivalent while the buses stand");
    }

    fn note_names_changed(&self) {
        self.with((), |instance| instance.note_names_changed());
    }
}

impl HostLifecycle for HostProxy {
    fn request_restart(&self) {
        self.requests.restart.store(true, Ordering::Release);
    }

    /// VST3 hosts call `process` for every block while the plugin is active, so there is
    /// no sleeping processor to wake.
    fn request_process(&self) {}

    fn request_callback(&self) {
        if self.early_callback.request() {
            self.requests.callback.store(true, Ordering::Release);
        }
    }
}

impl HostGui for HostProxy {
    fn request_resize(&self, size: GuiSize) -> PluginResult<()> {
        self.with(Err(PluginError::InvalidState), |instance| {
            instance.request_resize(size)
        })
    }

    fn popup_param_menu(&self, param_id: u32, x: i32, y: i32) -> bool {
        self.with(false, |instance| instance.popup_param_menu(param_id, x, y))
    }

    fn track_info(&self) -> Option<TrackInfo> {
        self.with(None, |instance| instance.ui.lock().track_info.clone())
    }

    fn request_transport(&self, request: TransportRequest) -> bool {
        self.with(false, |instance| instance.request_transport(request))
    }

    fn request_show(&self) -> bool {
        self.with(false, Instance::request_open_editor)
    }
}

impl HostRunLoop for HostProxy {
    fn has_timer_support(&self) -> bool {
        true
    }

    fn register_timer(&self, period_ms: u32) -> Option<u32> {
        self.with(None, |instance| Some(instance.register_timer(period_ms)))
    }

    fn unregister_timer(&self, timer_id: u32) -> bool {
        self.with(false, |instance| instance.unregister_timer(timer_id))
    }

    fn has_posix_fd_support(&self) -> bool {
        cfg!(target_os = "linux")
    }

    fn register_fd(&self, fd: i32, flags: PosixFdFlags) -> bool {
        self.with(false, |instance| instance.register_fd(fd, flags))
    }

    fn modify_fd(&self, fd: i32, flags: PosixFdFlags) -> bool {
        self.with(false, |instance| instance.modify_fd(fd, flags))
    }

    fn unregister_fd(&self, fd: i32) -> bool {
        self.with(false, |instance| instance.unregister_fd(fd))
    }
}

/// The active processor's tail notifications. VST3 reads the tail again at the next
/// activation, so a change needs no restart.
pub(crate) struct TailChanges;

impl HostTail for TailChanges {
    fn changed(&mut self) {}
}
