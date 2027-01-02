//! What the plugin asks of the host window and run loop: resizes, the host's context menu,
//! bus activation, timers and file descriptors.

use std::sync::atomic::Ordering;
use std::time::Instant;

use nova_plugin_api::{ContextMenuTarget, GuiSize, PluginError, PluginResult, PosixFdFlags};
use vst3::ComPtr;
use vst3::Steinberg::Vst::BusDirections_::{kInput, kOutput};
use vst3::Steinberg::Vst::MediaTypes_::kAudio;
use vst3::Steinberg::Vst::{
    BusDirection, IComponentHandler3, IComponentHandler3Trait, IComponentHandlerBusActivation,
    IComponentHandlerBusActivationTrait, IContextMenuTrait, MediaType,
};
use vst3::Steinberg::kResultOk;

use super::{Fd, Instance, Timer};

impl Instance {
    pub(crate) fn request_resize(&self, size: GuiSize) -> PluginResult<()> {
        if i32::try_from(size.width).is_err() || i32::try_from(size.height).is_err() {
            // A `ViewRect` holds signed 32-bit edges.
            return Err(PluginError::InvalidParameter);
        }
        if !self.is_main_thread() {
            // VST3 allows `resizeView` on the UI thread only, and an editor may ask from
            // another one: the idle tick makes the call.
            self.requests.resize.store(
                (u64::from(size.width) << 32) | u64::from(size.height),
                Ordering::Release,
            );
            return Ok(());
        }
        match self.view() {
            Some(view) if view.request_resize(size.width, size.height) => Ok(()),
            _ => Err(PluginError::Message("the host refused the resize".into())),
        }
    }

    pub(crate) fn popup_param_menu(&self, param_id: u32, x: i32, y: i32) -> bool {
        let Some(view) = self.view() else {
            return false;
        };
        let Some(handler3) = self
            .handler()
            .and_then(|handler| handler.cast::<IComponentHandler3>())
        else {
            return false;
        };
        let id = param_id & nova_plugin_api::PARAM_ID_MASK;
        // SAFETY: the host's live handler and this instance's live view, on the UI thread
        // (the core's contract for `HostGui::popup_param_menu`); the menu comes back with
        // a reference `from_raw` takes over.
        let Some(menu) =
            (unsafe { ComPtr::from_raw(handler3.createContextMenu(view.plug_view(), &id)) })
        else {
            return false;
        };
        if let Some(extension) = &self.caps.context_menu {
            crate::menu::add_plugin_items(&menu, extension, ContextMenuTarget::Param(param_id));
        }
        // SAFETY: the host's menu, alive while `menu` holds its reference; same thread.
        unsafe { menu.popup(x, y) == kResultOk }
    }

    /// Asks the host to switch audio bus `index` on or off
    /// (`IComponentHandlerBusActivation`, SDK 3.6.8): true when it took the request. The
    /// switch arrives as the host's `activateBus`. `[main-thread]`
    pub(crate) fn request_bus_active(&self, is_input: bool, index: u32, active: bool) -> bool {
        let Ok(index) = i32::try_from(index) else {
            return false;
        };
        let Some(host) = self
            .handler()
            .and_then(|handler| handler.cast::<IComponentHandlerBusActivation>())
        else {
            return false;
        };
        let direction = if is_input { kInput } else { kOutput };
        // SAFETY: the host's live handler, on the UI thread (the core's contract for
        // `HostAudioPorts::request_bus_active`).
        unsafe {
            host.requestBusActivation(
                kAudio as MediaType,
                direction as BusDirection,
                index,
                u8::from(active),
            ) == kResultOk
        }
    }

    pub(crate) fn register_timer(&self, period_ms: u32) -> u32 {
        let period_ms = period_ms.max(crate::idle::TICK_MS);
        let id = {
            let mut ui = self.ui.lock();
            let id = nova_format_runtime::free_timer_id(ui.timers.iter().map(|timer| timer.id));
            ui.timers.push(Timer {
                id,
                period_ms,
                next: Instant::now() + std::time::Duration::from_millis(u64::from(period_ms)),
                #[cfg(target_os = "linux")]
                handler: None,
            });
            id
        };
        #[cfg(target_os = "linux")]
        crate::idle::attach_run_loop_items(self);
        id
    }

    pub(crate) fn unregister_timer(&self, timer_id: u32) -> bool {
        let removed = {
            let mut ui = self.ui.lock();
            let at = ui.timers.iter().position(|timer| timer.id == timer_id);
            at.map(|at| ui.timers.remove(at))
        };
        #[cfg(target_os = "linux")]
        if let Some(handler) = removed.as_ref().and_then(|timer| timer.handler.clone()) {
            crate::idle::unregister_timer_handler(self, handler);
        }
        removed.is_some()
    }

    pub(crate) fn fire_timers(&self) {
        let Some(timers) = self.caps.timer_support.as_ref() else {
            return;
        };
        let now = Instant::now();
        let due: Vec<u32> = {
            let mut ui = self.ui.lock();
            ui.timers
                .iter_mut()
                .filter(|timer| timer.next <= now)
                .map(|timer| {
                    timer.next = now + std::time::Duration::from_millis(u64::from(timer.period_ms));
                    timer.id
                })
                .collect()
        };
        for id in due {
            timers.on_timer(id);
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn fire_timer(&self, id: u32) {
        if let Some(timers) = self.caps.timer_support.as_ref() {
            timers.on_timer(id);
        }
    }

    /// Fires the fds the host's run loop doesn't watch that are ready
    /// (`quirks::host_watches_fd`). `[main-thread]`
    #[cfg(target_os = "linux")]
    pub(crate) fn poll_unwatched_fds(&self) {
        let unwatched: Vec<(i32, PosixFdFlags)> = self
            .ui
            .lock()
            .fds
            .iter()
            .filter(|entry| !crate::quirks::host_watches_fd(entry.handler.is_some(), entry.fd))
            .map(|entry| (entry.fd, entry.flags))
            .collect();
        if unwatched.is_empty() {
            return;
        }
        for (fd, ready) in crate::quirks::ready_fds(&unwatched) {
            self.fire_fd(fd, ready);
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn fire_fd(&self, fd: i32, flags: PosixFdFlags) {
        if let Some(fds) = self.caps.posix_fd_support.as_ref() {
            fds.on_fd(fd, flags);
        }
    }

    pub(crate) fn register_fd(&self, fd: i32, flags: PosixFdFlags) -> bool {
        if !cfg!(target_os = "linux") {
            return false;
        }
        self.ui.lock().fds.push(Fd {
            fd,
            flags,
            #[cfg(target_os = "linux")]
            handler: None,
        });
        #[cfg(target_os = "linux")]
        crate::idle::attach_run_loop_items(self);
        true
    }

    pub(crate) fn modify_fd(&self, fd: i32, flags: PosixFdFlags) -> bool {
        let mut ui = self.ui.lock();
        let mut found = false;
        for entry in ui.fds.iter_mut().filter(|entry| entry.fd == fd) {
            entry.flags = flags;
            found = true;
        }
        found
    }

    pub(crate) fn unregister_fd(&self, fd: i32) -> bool {
        let removed: Vec<Fd> = {
            let mut ui = self.ui.lock();
            let (removed, kept) = std::mem::take(&mut ui.fds)
                .into_iter()
                .partition(|entry| entry.fd == fd);
            ui.fds = kept;
            removed
        };
        #[cfg(target_os = "linux")]
        for entry in &removed {
            if let Some(handler) = &entry.handler {
                crate::idle::unregister_event_handler(self, handler.clone());
            }
        }
        !removed.is_empty()
    }
}
