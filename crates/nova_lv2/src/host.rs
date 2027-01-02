//! The host as the plugin core sees it: one proxy per instance implementing every `Host*`
//! trait over what LV2 offers and what the backend's main thread emulates.
//!
//! Requests a plugin may raise from any thread (`request_restart`, `request_callback`,
//! `mark_dirty`) only set a flag in the [`Requests`] the proxy shares with its instance
//! and wake the main thread; they never take a reference to the instance, so a worker
//! thread can't end up holding the last one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use nova_plugin_api::{
    CallbackGate, GuiSize, HostAudioPorts, HostGui, HostLifecycle, HostNotePorts, HostParams,
    HostRunLoop, HostState, NoteDialects, ParamClearFlags, ParamRescanFlags, PluginError,
    PluginResult, PosixFdFlags,
};

use crate::instance::{Instance, Requests};

pub(crate) struct HostProxy {
    instance: OnceLock<Weak<Instance>>,
    requests: Arc<Requests>,
    /// The proxies stay inert until the instance's capabilities are frozen.
    live: AtomicBool,
    /// A main-thread callback the plugin asked for while the proxy was inert.
    early_callback: CallbackGate,
    /// The parameter list or names changed, which LV2 can't tell a host: said once.
    rescan_logged: AtomicBool,
}

impl HostProxy {
    pub(crate) fn new(requests: Arc<Requests>) -> Self {
        Self {
            instance: OnceLock::new(),
            requests,
            live: AtomicBool::new(false),
            early_callback: CallbackGate::new(),
            rescan_logged: AtomicBool::new(false),
        }
    }

    pub(crate) fn bind(&self, instance: Weak<Instance>) {
        let _ = self.instance.set(instance);
        self.live.store(true, Ordering::Release);
        if self.early_callback.open() {
            self.callback();
        }
    }

    fn callback(&self) {
        self.requests.callback.store(true, Ordering::Release);
        crate::main_thread::wake();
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
    /// `run` is called for every block while the plugin is active and carries the
    /// plugin's own events; while inactive, the main thread flushes, so an editor's edits
    /// reach the host's ports then too.
    fn request_flush(&self) {
        self.with((), |instance| instance.editor.want_flush());
        crate::main_thread::wake();
    }

    fn rescan(&self, flags: ParamRescanFlags) {
        // Values reach the host's ports only through the editor (which writes them); the
        // list, names and ranges are the Turtle's, fixed at build time.
        if flags.intersects(ParamRescanFlags::LIST | ParamRescanFlags::INFO)
            && !self.rescan_logged.swap(true, Ordering::AcqRel)
        {
            log::info!("lv2: the host keeps the parameter list and names it was built with");
        }
    }

    fn clear(&self, param_id: u32, _flags: ParamClearFlags) {
        log::info!("lv2: params.clear({param_id}) has no LV2 equivalent");
    }
}

impl HostState for HostProxy {
    /// Sent as `state:StateChanged` on the notify port by the next `run`.
    fn mark_dirty(&self) {
        self.requests.state_changed.store(true, Ordering::Release);
    }

    /// The main thread mirrors the user's presets as an LV2 preset bundle.
    fn presets_changed(&self) {
        self.requests.user_presets.store(true, Ordering::Release);
        crate::main_thread::wake();
    }
}

impl HostAudioPorts for HostProxy {}

impl HostNotePorts for HostProxy {
    fn supported_dialects(&self) -> NoteDialects {
        NoteDialects::MIDI
    }

    /// The next `run` tells a host that reads key names (`midnam#update`).
    fn note_names_changed(&self) {
        self.requests.note_names.store(true, Ordering::Release);
    }
}

impl HostLifecycle for HostProxy {
    fn request_restart(&self) {
        self.requests.restart.store(true, Ordering::Release);
        crate::main_thread::wake();
    }

    /// LV2 hosts call `run` for every block while the plugin is active, so there is no
    /// sleeping processor to wake.
    fn request_process(&self) {}

    fn request_callback(&self) {
        if self.early_callback.request() {
            self.callback();
        }
    }
}

impl HostGui for HostProxy {
    /// Passed to the host by the UI, which then gives the editor the size.
    fn request_resize(&self, size: GuiSize) -> PluginResult<()> {
        self.with(Err(PluginError::InvalidState), |instance| {
            instance.editor.request_resize(size)
        })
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
        if !cfg!(target_os = "linux") {
            return false;
        }
        self.with(false, |instance| {
            let mut fds = instance.fds.lock();
            if fds.iter().any(|(known, _)| *known == fd) {
                return false;
            }
            fds.push((fd, flags));
            drop(fds);
            crate::main_thread::wake();
            true
        })
    }

    fn modify_fd(&self, fd: i32, flags: PosixFdFlags) -> bool {
        self.with(false, |instance| {
            let mut fds = instance.fds.lock();
            let Some(entry) = fds.iter_mut().find(|(known, _)| *known == fd) else {
                return false;
            };
            entry.1 = flags;
            drop(fds);
            crate::main_thread::wake();
            true
        })
    }

    fn unregister_fd(&self, fd: i32) -> bool {
        self.with(false, |instance| {
            let mut fds = instance.fds.lock();
            let before = fds.len();
            fds.retain(|(known, _)| *known != fd);
            fds.len() != before
        })
    }
}
