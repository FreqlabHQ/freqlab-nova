//! What the plugin asks of the standalone. Every request is recorded here and acted on by
//! the app's main-thread tick, never inside the plugin's call: the plugin may ask while the
//! app is calling into it (a resize from inside `set_size`, a callback from inside
//! `activate`), and acting at once would re-enter both.

#[cfg(target_os = "linux")]
use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use nova_plugin_api::PosixFdFlags;
use nova_plugin_api::{
    AudioPortsRescanFlags, GuiSize, HostAudioPorts, HostGui, HostLifecycle, HostNotePorts,
    HostParams, HostRunLoop, HostState, NotePortsRescanFlags, ParamClearFlags, ParamRescanFlags,
    PluginResult, TransportRequest,
};
use parking_lot::Mutex;

/// A timer the plugin registered (Linux, where the host drives the plugin's run loop).
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timer {
    period: Duration,
    due: Instant,
}

/// Why the plugin wants the audio stream reopened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Restart {
    /// To be deactivated and activated again.
    Activation,
    /// Its audio ports changed: the stream reopens for the new layout.
    Ports,
}

#[derive(Default)]
pub(crate) struct HostProxy {
    callback: AtomicBool,
    restart: AtomicBool,
    ports_changed: AtomicBool,
    dirty: AtomicBool,
    resize: Mutex<Option<GuiSize>>,
    transport: Mutex<Vec<TransportRequest>>,
    #[cfg(target_os = "linux")]
    next_timer: AtomicU32,
    #[cfg(target_os = "linux")]
    timers: Mutex<HashMap<u32, Timer>>,
    #[cfg(target_os = "linux")]
    fds: Mutex<HashMap<i32, PosixFdFlags>>,
}

impl HostProxy {
    /// The main-thread callback the plugin asked for, once.
    pub(crate) fn take_callback(&self) -> bool {
        self.callback.swap(false, Ordering::AcqRel)
    }

    /// The restart the plugin asked for, once. Both of its reasons are taken together, so
    /// a tick that finds both restarts the stream once.
    pub(crate) fn take_restart(&self) -> Option<Restart> {
        let activation = self.restart.swap(false, Ordering::AcqRel);
        let ports = self.ports_changed.swap(false, Ordering::AcqRel);
        if ports {
            Some(Restart::Ports)
        } else {
            activation.then_some(Restart::Activation)
        }
    }

    /// The plugin's state changed since the last time this was asked.
    pub(crate) fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    /// The editor size the plugin asked for last, once.
    pub(crate) fn take_resize(&self) -> Option<GuiSize> {
        self.resize.lock().take()
    }

    pub(crate) fn take_transport_requests(&self) -> Vec<TransportRequest> {
        std::mem::take(&mut *self.transport.lock())
    }

    /// Timers that are due, rescheduled for their next period.
    #[cfg(target_os = "linux")]
    pub(crate) fn due_timers(&self, now: Instant) -> Vec<u32> {
        let mut timers = self.timers.lock();
        let mut due = Vec::new();
        for (&id, timer) in timers.iter_mut() {
            if timer.due <= now {
                due.push(id);
                timer.due = now + timer.period;
            }
        }
        due
    }

    /// How long until the next timer is due.
    #[cfg(target_os = "linux")]
    pub(crate) fn next_timer_in(&self, now: Instant) -> Option<Duration> {
        self.timers
            .lock()
            .values()
            .map(|timer| timer.due.saturating_duration_since(now))
            .min()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn fds(&self) -> Vec<(i32, PosixFdFlags)> {
        self.fds
            .lock()
            .iter()
            .map(|(&fd, &flags)| (fd, flags))
            .collect()
    }

    /// Stops watching a descriptor the plugin closed without unregistering it.
    #[cfg(target_os = "linux")]
    pub(crate) fn forget_fd(&self, fd: i32) {
        self.fds.lock().remove(&fd);
    }
}

impl HostParams for HostProxy {
    // The standalone processes continuously, so a flush happens with the next block.
    fn request_flush(&self) {}

    fn rescan(&self, _flags: ParamRescanFlags) {}

    fn clear(&self, _param_id: u32, _flags: ParamClearFlags) {}
}

impl HostState for HostProxy {
    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
    }
}

impl HostAudioPorts for HostProxy {
    fn is_rescan_flag_supported(&self, _flag: AudioPortsRescanFlags) -> bool {
        true
    }

    fn rescan(&self, _flags: AudioPortsRescanFlags) {
        self.ports_changed.store(true, Ordering::Release);
    }
}

impl HostNotePorts for HostProxy {
    fn rescan(&self, _flags: NotePortsRescanFlags) {}
}

impl HostLifecycle for HostProxy {
    fn request_restart(&self) {
        self.restart.store(true, Ordering::Release);
    }

    fn request_process(&self) {}

    fn request_callback(&self) {
        self.callback.store(true, Ordering::Release);
    }
}

impl HostGui for HostProxy {
    fn request_resize(&self, size: GuiSize) -> PluginResult<()> {
        *self.resize.lock() = Some(size);
        Ok(())
    }

    /// Play, stop and pause; the transport has no loop, record or seek.
    fn request_transport(&self, request: TransportRequest) -> bool {
        let supported = matches!(
            request,
            TransportRequest::Start
                | TransportRequest::Stop
                | TransportRequest::Continue
                | TransportRequest::Pause
                | TransportRequest::TogglePlay
        );
        if !supported {
            return false;
        }
        self.transport.lock().push(request);
        true
    }
}

/// Linux only: elsewhere the plugin's run loop runs on the platform's own.
#[cfg(not(target_os = "linux"))]
impl HostRunLoop for HostProxy {}

#[cfg(target_os = "linux")]
impl HostRunLoop for HostProxy {
    fn has_timer_support(&self) -> bool {
        true
    }

    fn register_timer(&self, period_ms: u32) -> Option<u32> {
        let id = self.next_timer.fetch_add(1, Ordering::Relaxed);
        let period = Duration::from_millis(u64::from(period_ms.max(1)));
        self.timers.lock().insert(
            id,
            Timer {
                period,
                due: Instant::now() + period,
            },
        );
        Some(id)
    }

    fn unregister_timer(&self, timer_id: u32) -> bool {
        self.timers.lock().remove(&timer_id).is_some()
    }

    fn has_posix_fd_support(&self) -> bool {
        true
    }

    fn register_fd(&self, fd: i32, flags: PosixFdFlags) -> bool {
        self.fds.lock().insert(fd, flags).is_none()
    }

    fn modify_fd(&self, fd: i32, flags: PosixFdFlags) -> bool {
        match self.fds.lock().get_mut(&fd) {
            Some(registered) => {
                *registered = flags;
                true
            }
            None => false,
        }
    }

    fn unregister_fd(&self, fd: i32) -> bool {
        self.fds.lock().remove(&fd).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_kept_until_the_tick_takes_them_once() {
        let host = HostProxy::default();
        host.request_callback();
        host.request_restart();
        host.mark_dirty();
        host.request_resize(GuiSize {
            width: 300,
            height: 200,
        })
        .unwrap();
        assert!(host.request_transport(TransportRequest::TogglePlay));
        assert!(!host.request_transport(TransportRequest::LoopRegion(0.0, 4.0)));
        assert!(host.take_callback() && !host.take_callback());
        assert_eq!(host.take_restart(), Some(Restart::Activation));
        assert_eq!(host.take_restart(), None);
        assert!(host.take_dirty() && !host.take_dirty());
        assert_eq!(
            host.take_resize(),
            Some(GuiSize {
                width: 300,
                height: 200
            })
        );
        assert_eq!(host.take_resize(), None);
        assert_eq!(host.take_transport_requests().len(), 1);
    }

    #[test]
    fn a_restart_and_a_ports_change_in_one_tick_are_one_restart() {
        let host = HostProxy::default();
        host.request_restart();
        HostAudioPorts::rescan(&host, AudioPortsRescanFlags::empty());
        assert_eq!(host.take_restart(), Some(Restart::Ports));
        assert_eq!(host.take_restart(), None);

        HostAudioPorts::rescan(&host, AudioPortsRescanFlags::empty());
        assert_eq!(host.take_restart(), Some(Restart::Ports));
        assert_eq!(host.take_restart(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_forgotten_descriptor_is_no_longer_polled() {
        let host = HostProxy::default();
        assert!(host.register_fd(7, PosixFdFlags::READ));
        assert!(host.register_fd(9, PosixFdFlags::WRITE));
        host.forget_fd(7);
        assert_eq!(host.fds(), vec![(9, PosixFdFlags::WRITE)]);
        // The plugin unregistering it afterwards finds it gone.
        assert!(!host.unregister_fd(7));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn timers_come_due_and_reschedule() {
        let host = HostProxy::default();
        let id = host.register_timer(10).unwrap();
        let now = Instant::now();
        assert!(host.due_timers(now).is_empty());
        assert_eq!(host.due_timers(now + Duration::from_millis(11)), vec![id]);
        assert!(host.due_timers(now + Duration::from_millis(12)).is_empty());
        assert!(host.unregister_timer(id));
    }
}
