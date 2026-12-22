use std::ffi::CStr;
use std::sync::Arc;

use clap_sys::ext::posix_fd_support::{CLAP_EXT_POSIX_FD_SUPPORT, clap_host_posix_fd_support};
use clap_sys::ext::timer_support::{CLAP_EXT_TIMER_SUPPORT, clap_host_timer_support};
use clap_sys::id::CLAP_INVALID_ID;
use parking_lot::Mutex;

use super::{ClapHostExtension, HostExtension, HostGate, HostPtr};
use crate::convert::POSIX_FD_FLAGS;
use nova_plugin_api::{HostRunLoop, PosixFdFlags};

// SAFETY: `clap.timer-support` is published as a `clap_host_timer_support`.
unsafe impl ClapHostExtension for clap_host_timer_support {
    const IDS: &'static [&'static CStr] = &[CLAP_EXT_TIMER_SUPPORT];
}

// SAFETY: `clap.posix-fd-support` is published as a `clap_host_posix_fd_support`.
unsafe impl ClapHostExtension for clap_host_posix_fd_support {
    const IDS: &'static [&'static CStr] = &[CLAP_EXT_POSIX_FD_SUPPORT];
}

/// CLAP host timer-support and posix-fd-support.
///
/// Registering needs the host extensions to be live (after `plugin.init`). Unregistering
/// only needs the timer or fd to be one this proxy registered, so a product can still clean
/// up from `PluginInstance::destroy` (when lookups are already inert): the vtables used to
/// register are kept for that. [`close`](Self::close) unregisters whatever is left.
pub(crate) struct HostRunLoopProxy {
    timer_support: HostExtension<clap_host_timer_support>,
    posix_fd_support: HostExtension<clap_host_posix_fd_support>,
    registered: Mutex<Registered>,
}

#[derive(Default)]
struct Registered {
    timers: Vec<u32>,
    fds: Vec<i32>,
    timer_support: Option<clap_host_timer_support>,
    posix_fd_support: Option<clap_host_posix_fd_support>,
}

impl HostRunLoopProxy {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        Self {
            timer_support: HostExtension::new(host, gate.clone()),
            posix_fd_support: HostExtension::new(host, gate),
            registered: Mutex::new(Registered::default()),
        }
    }

    /// `[main-thread]` Unregisters every timer and fd still registered (`plugin.destroy`,
    /// after the product's own teardown): the host must not call back into a destroyed
    /// instance.
    pub(crate) fn close(&self) {
        let registered = std::mem::take(&mut *self.registered.lock());
        if let Some(unregister) = registered
            .timer_support
            .and_then(|ext| ext.unregister_timer)
        {
            for timer_id in registered.timers {
                // SAFETY: main thread, before `plugin.destroy` returns; a timer this
                // instance registered.
                unsafe { unregister(self.timer_support.host(), timer_id) };
            }
        }
        if let Some(unregister) = registered
            .posix_fd_support
            .and_then(|ext| ext.unregister_fd)
        {
            for fd in registered.fds {
                // SAFETY: as above, an fd this instance registered.
                unsafe { unregister(self.posix_fd_support.host(), fd) };
            }
        }
    }
}

impl HostRunLoop for HostRunLoopProxy {
    fn has_timer_support(&self) -> bool {
        self.timer_support
            .vtable()
            .is_some_and(|ext| ext.register_timer.is_some() && ext.unregister_timer.is_some())
    }

    fn register_timer(&self, period_ms: u32) -> Option<u32> {
        let vtable = self.timer_support.vtable()?;
        let register = vtable.register_timer?;
        vtable.unregister_timer?;
        let mut timer_id = CLAP_INVALID_ID;
        // SAFETY: main thread, between init and destroy; the host writes the id.
        let registered = unsafe { register(self.timer_support.host(), period_ms, &mut timer_id) };
        if !registered || timer_id == CLAP_INVALID_ID {
            log::warn!("host timer_support.register_timer: refused ({period_ms} ms)");
            return None;
        }
        let mut state = self.registered.lock();
        state.timer_support = Some(vtable);
        state.timers.push(timer_id);
        Some(timer_id)
    }

    fn unregister_timer(&self, timer_id: u32) -> bool {
        let unregister = {
            let mut state = self.registered.lock();
            let Some(index) = state.timers.iter().position(|id| *id == timer_id) else {
                return false;
            };
            state.timers.swap_remove(index);
            state.timer_support.and_then(|ext| ext.unregister_timer)
        };
        // SAFETY: main thread, before `plugin.destroy` returns; a timer this instance
        // registered with this vtable.
        unregister
            .is_some_and(|unregister| unsafe { unregister(self.timer_support.host(), timer_id) })
    }

    fn has_posix_fd_support(&self) -> bool {
        self.posix_fd_support.vtable().is_some_and(|ext| {
            ext.register_fd.is_some() && ext.modify_fd.is_some() && ext.unregister_fd.is_some()
        })
    }

    fn register_fd(&self, fd: i32, flags: PosixFdFlags) -> bool {
        let Some(vtable) = self.posix_fd_support.vtable() else {
            return false;
        };
        let (Some(register), Some(_)) = (vtable.register_fd, vtable.unregister_fd) else {
            return false;
        };
        // SAFETY: main thread, between init and destroy.
        if !unsafe {
            register(
                self.posix_fd_support.host(),
                fd,
                POSIX_FD_FLAGS.to_clap(flags.bits()),
            )
        } {
            log::warn!("host posix_fd_support.register_fd: refused fd {fd}");
            return false;
        }
        let mut state = self.registered.lock();
        state.posix_fd_support = Some(vtable);
        state.fds.push(fd);
        true
    }

    fn modify_fd(&self, fd: i32, flags: PosixFdFlags) -> bool {
        let modify = {
            let state = self.registered.lock();
            if !state.fds.contains(&fd) {
                return false;
            }
            state.posix_fd_support.and_then(|ext| ext.modify_fd)
        };
        let flags = POSIX_FD_FLAGS.to_clap(flags.bits());
        // SAFETY: main thread, an fd this instance registered with this vtable.
        modify.is_some_and(|modify| unsafe { modify(self.posix_fd_support.host(), fd, flags) })
    }

    fn unregister_fd(&self, fd: i32) -> bool {
        let unregister = {
            let mut state = self.registered.lock();
            let Some(index) = state.fds.iter().position(|registered| *registered == fd) else {
                return false;
            };
            state.fds.swap_remove(index);
            state.posix_fd_support.and_then(|ext| ext.unregister_fd)
        };
        // SAFETY: main thread, before `plugin.destroy` returns; an fd this instance
        // registered with this vtable.
        unregister.is_some_and(|unregister| unsafe { unregister(self.posix_fd_support.host(), fd) })
    }
}
