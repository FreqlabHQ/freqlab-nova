//! What the plugin asks of the standalone. Every request is recorded here and acted on by
//! the app's main-thread tick, never inside the plugin's call: the plugin may ask while the
//! app is calling into it (a resize from inside `set_size`, a callback from inside
//! `activate`), and acting at once would re-enter both.

#[cfg(target_os = "linux")]
use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use nova_plugin_api::PosixFdFlags;
use nova_plugin_api::{
    AudioPortsRescanFlags, ContextMenuTarget, GuiSize, HostAudioPorts, HostGui, HostLifecycle,
    HostNotePorts, HostParams, HostRunLoop, HostState, NoteDialects, NotePortsRescanFlags,
    ParamClearFlags, ParamRescanFlags, PluginContextMenuExtension, PluginResult, TransportRequest,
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

/// A parameter's menu the editor asked for, at a point in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ParamMenuRequest {
    pub(crate) param_id: u32,
    pub(crate) x: i32,
    pub(crate) y: i32,
}

#[derive(Default)]
pub(crate) struct HostProxy {
    callback: AtomicBool,
    restart: AtomicBool,
    ports_changed: AtomicBool,
    dirty: AtomicBool,
    resize: Mutex<Option<GuiSize>>,
    transport: Mutex<Vec<TransportRequest>>,
    /// The plugin's context-menu items, where the app has a window to show them in.
    menu_items: Mutex<Option<Weak<dyn PluginContextMenuExtension>>>,
    param_menu: Mutex<Option<ParamMenuRequest>>,
    /// The factory preset the plugin said it loaded, by load key.
    preset_loaded: Mutex<Option<String>>,
    /// Whether the MIDI API sends MIDI 2.0 as it is.
    sends_midi2: AtomicBool,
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

    /// The items `popup_param_menu` shows: the plugin's, on a platform with a window.
    /// Held weakly: the plugin holds this proxy.
    pub(crate) fn set_menu_items(&self, items: Option<&Arc<dyn PluginContextMenuExtension>>) {
        *self.menu_items.lock() = items.map(Arc::downgrade);
    }

    /// The parameter menu the editor asked for last, once.
    pub(crate) fn take_param_menu(&self) -> Option<ParamMenuRequest> {
        self.param_menu.lock().take()
    }

    /// The factory preset the plugin said it loaded since this was last asked.
    #[cfg_attr(
        target_os = "linux",
        allow(dead_code, reason = "Linux runs without a window, so without menus")
    )]
    pub(crate) fn take_preset_loaded(&self) -> Option<String> {
        self.preset_loaded.lock().take()
    }

    /// Whether the MIDI API sends MIDI 2.0 as it is.
    pub(crate) fn sends_midi2(&self) -> bool {
        self.sends_midi2.load(Ordering::Acquire)
    }

    /// Whether the plugin's MIDI 2.0 goes out as MIDI 2.0, read as it activates.
    pub(crate) fn set_sends_midi2(&self, sends: bool) {
        self.sends_midi2.store(sends, Ordering::Release);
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

    fn preset_loaded(&self, load_key: &str) {
        *self.preset_loaded.lock() = Some(load_key.to_string());
    }

    // The Presets menu lists the presets each time it opens.
    fn presets_changed(&self) {}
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
    /// MIDI 1.0 (MPE included) everywhere; MIDI 2.0 where the MIDI API sends it as such,
    /// so a plugin's packets aren't brought down to MIDI 1.0 on the way.
    fn supported_dialects(&self) -> NoteDialects {
        let midi1 = NoteDialects::MIDI | NoteDialects::MIDI_MPE;
        if self.sends_midi2() {
            midi1 | NoteDialects::MIDI2
        } else {
            midi1
        }
    }

    // The app keeps no note port information to read again.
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

    /// Shown at the next tick, over the editor, with the plugin's items for the parameter
    /// (MIDI learn's among them).
    fn popup_param_menu(&self, param_id: u32, x: i32, y: i32) -> bool {
        let items = self.menu_items.lock().as_ref().and_then(Weak::upgrade);
        // Shown only with items: without, the editor shows its own.
        if items.is_none_or(|items| items.items(ContextMenuTarget::Param(param_id)).is_empty()) {
            return false;
        }
        *self.param_menu.lock() = Some(ParamMenuRequest { param_id, x, y });
        true
    }

    /// Every request: the transport plays, stops, moves, loops and records.
    fn request_transport(&self, request: TransportRequest) -> bool {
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
        assert!(host.request_transport(TransportRequest::LoopRegion(0.0, 4.0)));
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
        assert_eq!(host.take_transport_requests().len(), 2);
    }

    use nova_plugin_api::ContextMenuItem;

    /// Items for parameter 3 only.
    struct ThirdOnly;

    impl PluginContextMenuExtension for ThirdOnly {
        fn items(&self, target: ContextMenuTarget) -> Vec<ContextMenuItem> {
            if target != ContextMenuTarget::Param(3) {
                return Vec::new();
            }
            vec![ContextMenuItem::Entry {
                label: "MIDI Learn".into(),
                action_id: 1,
                enabled: true,
                checked: false,
            }]
        }

        fn perform(&self, _target: ContextMenuTarget, _action_id: u32) -> bool {
            true
        }
    }

    #[test]
    fn a_parameter_menu_is_taken_only_when_the_plugin_has_items_for_it() {
        let host = HostProxy::default();
        assert!(!host.popup_param_menu(3, 10, 20));
        assert_eq!(host.take_param_menu(), None);
        let items: Arc<dyn PluginContextMenuExtension> = Arc::new(ThirdOnly);
        host.set_menu_items(Some(&items));
        assert!(!host.popup_param_menu(4, 10, 20), "no items for it");
        assert_eq!(host.take_param_menu(), None);
        assert!(host.popup_param_menu(3, 10, 20));
        assert_eq!(
            host.take_param_menu(),
            Some(ParamMenuRequest {
                param_id: 3,
                x: 10,
                y: 20
            })
        );
        assert_eq!(host.take_param_menu(), None);
    }

    #[test]
    fn midi2_is_offered_only_where_the_midi_api_sends_it() {
        let host = HostProxy::default();
        assert!(!host.supported_dialects().contains(NoteDialects::MIDI2));
        assert!(host.supported_dialects().contains(NoteDialects::MIDI_MPE));
        host.set_sends_midi2(true);
        assert!(host.supported_dialects().contains(NoteDialects::MIDI2));
    }

    #[test]
    fn the_preset_the_plugin_loaded_is_kept_until_read() {
        let host = HostProxy::default();
        host.preset_loaded("init");
        assert_eq!(host.take_preset_loaded().as_deref(), Some("init"));
        assert_eq!(host.take_preset_loaded(), None);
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
