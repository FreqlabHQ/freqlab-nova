use std::sync::Arc;

use clap_sys::host::clap_host;

use super::{HostGate, HostPtr};
use nova_plugin_api::{CallbackGate, HostLifecycle};

type HostCallback = unsafe extern "C" fn(host: *const clap_host);

/// The `request_*` callbacks of `clap_host` itself. They are `[thread-safe]` in CLAP and
/// realtime-safe on Nova's side: [`HostLifecycle`] allows them on any thread, so unlike the
/// extension proxies this one is called from background threads and from the audio thread.
/// It never waits, allocates or logs on a request, and it makes each one through
/// [`HostGate::enter`]. The host's own side of the call is not promised real-time safe,
/// which is why [`HostLifecycle`] asks audio-thread callers to request on a change and
/// never every block.
pub(crate) struct HostLifecycleProxy {
    host: HostPtr,
    request_restart: Option<HostCallback>,
    request_process: Option<HostCallback>,
    request_callback: Option<HostCallback>,
    gate: Arc<HostGate>,
    /// A `request_callback` made during `plugin.init`, before the gate opened: passed on
    /// by [`ready`](Self::ready).
    early_callback: CallbackGate,
}

impl HostLifecycleProxy {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        // SAFETY: `HostPtr::new` guarantees null or a valid host, and the plugin is being
        // created, so the host is alive. Reading `clap_host`'s own fields needs no thread.
        let host_ref = unsafe { host.get().as_ref() };
        Self {
            host,
            request_restart: host_ref.and_then(|h| h.request_restart),
            request_process: host_ref.and_then(|h| h.request_process),
            request_callback: host_ref.and_then(|h| h.request_callback),
            gate,
            early_callback: CallbackGate::new(),
        }
    }

    /// `[main-thread]` The end of `plugin.init`, after the gate opened: a callback the
    /// core asked for during init goes to the host now.
    pub(crate) fn ready(&self) {
        if self.early_callback.open() {
            self.call(self.request_callback);
        }
    }

    /// `[thread-safe]` Calls `callback` if the gate admits it. A host without the callback,
    /// or a request outside the instance's life, is dropped silently: the path runs on the
    /// audio thread, so it can't log.
    fn call(&self, callback: Option<HostCallback>) {
        let Some(_call) = self.gate.enter() else {
            return;
        };
        if let Some(callback) = callback {
            // SAFETY: `[thread-safe]` in CLAP; `_call` keeps `plugin.destroy` (and so the
            // host's teardown) from completing during the call.
            unsafe { callback(self.host.get()) };
        }
    }
}

impl HostLifecycle for HostLifecycleProxy {
    fn request_restart(&self) {
        self.call(self.request_restart);
    }

    fn request_process(&self) {
        self.call(self.request_process);
    }

    fn request_callback(&self) {
        if self.early_callback.request() {
            self.call(self.request_callback);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    static CALLBACKS: AtomicU32 = AtomicU32::new(0);

    unsafe extern "C" fn count(_host: *const clap_host) {
        CALLBACKS.fetch_add(1, Ordering::SeqCst);
    }

    /// The three requests reach the host while the gate is open, and none does once
    /// `plugin.destroy` has closed it.
    #[test]
    fn requests_reach_the_host_only_while_the_gate_is_open() {
        let gate = HostGate::new();
        let proxy = HostLifecycleProxy {
            // SAFETY: a null host is allowed; `count` ignores its argument.
            host: unsafe { HostPtr::new(std::ptr::null()) },
            request_restart: Some(count),
            request_process: Some(count),
            request_callback: Some(count),
            gate: gate.clone(),
            early_callback: CallbackGate::new(),
        };
        gate.open();
        proxy.ready();
        let before = CALLBACKS.load(Ordering::SeqCst);
        proxy.request_restart();
        proxy.request_process();
        proxy.request_callback();
        assert_eq!(CALLBACKS.load(Ordering::SeqCst), before + 3);

        gate.close();
        proxy.request_restart();
        proxy.request_process();
        proxy.request_callback();
        assert_eq!(CALLBACKS.load(Ordering::SeqCst), before + 3);
    }

    /// `plugin.destroy` holds the gate exclusively while it waits for calls in flight: a
    /// request made then is dropped at once, never parked behind it.
    #[test]
    fn a_request_made_while_destroy_holds_the_gate_is_dropped() {
        let gate = HostGate::new();
        gate.open();
        assert!(gate.enter().is_some());
        let destroying = gate.calls.write().unwrap();
        assert!(gate.is_open());
        assert!(gate.enter().is_none());
        drop(destroying);
        assert!(gate.enter().is_some());
    }
}
