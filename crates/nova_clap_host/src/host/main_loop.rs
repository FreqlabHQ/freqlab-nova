//! The host's main-thread loop: CLAP timer-support and posix-fd-support (fds on Unix), with
//! `request_callback` from [`ClapTestHost::run_main_thread`]. Nothing runs on its own: a
//! test calls [`ClapTestHost::run_main_loop_once`] where a DAW's event loop would turn.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use clap_sys::ext::timer_support::{clap_host_timer_support, clap_plugin_timer_support};
use clap_sys::id::clap_id;

use super::*;

#[derive(Default)]
pub(super) struct MainLoop {
    timers: Mutex<Vec<HostTimer>>,
    fds: Mutex<Vec<(i32, u32)>>,
    next_timer_id: AtomicU32,
}

impl MainLoop {
    /// The registered timers. A test that panics while holding the list leaves it whole, so
    /// the lock recovers from poisoning rather than failing every later call.
    fn timers(&self) -> MutexGuard<'_, Vec<HostTimer>> {
        self.timers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The registered fds, `(fd, CLAP flags)`; recovers from poisoning as
    /// [`timers`](Self::timers) does.
    fn fds(&self) -> MutexGuard<'_, Vec<(i32, u32)>> {
        self.fds.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct HostTimer {
    id: clap_id,
    period: Duration,
    next_due: Instant,
}

fn main_loop(host: *const clap_host) -> Option<&'static MainLoop> {
    host_data(host).map(|host_data| &host_data.main_loop)
}

pub(super) static HOST_TIMER_SUPPORT: clap_host_timer_support = clap_host_timer_support {
    register_timer: Some(host_register_timer),
    unregister_timer: Some(host_unregister_timer),
};

unsafe extern "C" fn host_register_timer(
    host: *const clap_host,
    period_ms: u32,
    timer_id: *mut clap_id,
) -> bool {
    let Some(main_loop) = main_loop(host) else {
        return false;
    };
    if timer_id.is_null() {
        return false;
    }
    let id = main_loop.next_timer_id.fetch_add(1, Ordering::Relaxed);
    let period = Duration::from_millis(period_ms.max(1).into());
    main_loop.timers().push(HostTimer {
        id,
        period,
        next_due: Instant::now() + period,
    });
    // SAFETY: checked non-null; the plugin passes a valid out pointer.
    unsafe { *timer_id = id };
    true
}

unsafe extern "C" fn host_unregister_timer(host: *const clap_host, timer_id: clap_id) -> bool {
    let Some(main_loop) = main_loop(host) else {
        return false;
    };
    let mut timers = main_loop.timers();
    let before = timers.len();
    timers.retain(|timer| timer.id != timer_id);
    timers.len() < before
}

#[cfg(unix)]
pub(super) mod fds {
    use clap_sys::ext::posix_fd_support::{
        CLAP_POSIX_FD_ERROR, CLAP_POSIX_FD_READ, CLAP_POSIX_FD_WRITE, clap_host_posix_fd_support,
    };

    use super::*;

    pub(in crate::host) static HOST_POSIX_FD_SUPPORT: clap_host_posix_fd_support =
        clap_host_posix_fd_support {
            register_fd: Some(host_register_fd),
            modify_fd: Some(host_modify_fd),
            unregister_fd: Some(host_unregister_fd),
        };

    unsafe extern "C" fn host_register_fd(host: *const clap_host, fd: i32, flags: u32) -> bool {
        let Some(main_loop) = main_loop(host) else {
            return false;
        };
        let mut fds = main_loop.fds();
        if fd < 0 || fds.iter().any(|(registered, _)| *registered == fd) {
            return false;
        }
        fds.push((fd, flags));
        true
    }

    unsafe extern "C" fn host_modify_fd(host: *const clap_host, fd: i32, flags: u32) -> bool {
        let Some(main_loop) = main_loop(host) else {
            return false;
        };
        let mut fds = main_loop.fds();
        let Some(entry) = fds.iter_mut().find(|(registered, _)| *registered == fd) else {
            return false;
        };
        entry.1 = flags;
        true
    }

    unsafe extern "C" fn host_unregister_fd(host: *const clap_host, fd: i32) -> bool {
        let Some(main_loop) = main_loop(host) else {
            return false;
        };
        let mut fds = main_loop.fds();
        let before = fds.len();
        fds.retain(|(registered, _)| *registered != fd);
        fds.len() < before
    }

    /// The CLAP flags `fd` is ready for now, of those it is watched for (errors always).
    pub(in crate::host) fn ready(fd: i32, flags: u32) -> u32 {
        let mut events = 0;
        if flags & CLAP_POSIX_FD_READ != 0 {
            events |= libc::POLLIN;
        }
        if flags & CLAP_POSIX_FD_WRITE != 0 {
            events |= libc::POLLOUT;
        }
        let mut pollfd = libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        // SAFETY: one valid pollfd, no waiting.
        if unsafe { libc::poll(&mut pollfd, 1, 0) } <= 0 {
            return 0;
        }
        let mut ready = 0;
        if pollfd.revents & libc::POLLIN != 0 {
            ready |= CLAP_POSIX_FD_READ;
        }
        if pollfd.revents & libc::POLLOUT != 0 {
            ready |= CLAP_POSIX_FD_WRITE;
        }
        if pollfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            ready |= CLAP_POSIX_FD_ERROR;
        }
        ready
    }
}

/// What one [`ClapTestHost::run_main_loop_once`] called on the plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MainLoopCalls {
    /// `(fd, CLAP flags)` of each `posix_fd_support.on_fd`.
    pub fds: Vec<(i32, u32)>,
    /// The id of each `timer_support.on_timer`.
    pub timers: Vec<u32>,
    /// Whether `plugin.on_main_thread` ran (after a `request_callback`).
    pub main_thread: bool,
}

impl ClapTestHost {
    /// One turn of the host's main-thread loop: calls `on_fd` for each registered fd that is
    /// ready, `on_timer` for each timer whose period has passed, and `on_main_thread` if the
    /// plugin asked for it. Never waits.
    ///
    /// # Panics
    ///
    /// As [`run_main_thread`](Self::run_main_thread) does.
    pub fn run_main_loop_once(&mut self) -> MainLoopCalls {
        let main_loop = &self.host_data.main_loop;
        let mut calls = MainLoopCalls::default();

        #[cfg(unix)]
        {
            use clap_sys::ext::posix_fd_support::{
                CLAP_EXT_POSIX_FD_SUPPORT, clap_plugin_posix_fd_support,
            };
            // A copy: the plugin may register, modify or unregister from on_fd.
            let registered: Vec<i32> = main_loop.fds().iter().map(|(fd, _)| *fd).collect();
            let on_fd = self
                .extension::<clap_plugin_posix_fd_support>(CLAP_EXT_POSIX_FD_SUPPORT)
                .and_then(|ext| ext.on_fd);
            for fd in registered {
                // An fd an earlier callback unregistered isn't polled; one it modified is
                // polled for its flags now.
                let flags = main_loop
                    .fds()
                    .iter()
                    .find(|(registered, _)| *registered == fd)
                    .map(|(_, flags)| *flags);
                let Some(flags) = flags else {
                    continue;
                };
                let ready = fds::ready(fd, flags);
                if ready != 0
                    && let Some(on_fd) = on_fd
                {
                    // SAFETY: main thread, a live plugin and an fd it registered.
                    unsafe { on_fd(self.plugin, fd, ready) };
                    calls.fds.push((fd, ready));
                }
            }
        }

        let now = Instant::now();
        let due: Vec<clap_id> = main_loop
            .timers()
            .iter_mut()
            .filter(|timer| timer.next_due <= now)
            .map(|timer| {
                timer.next_due = now + timer.period;
                timer.id
            })
            .collect();
        if let Some(on_timer) = self
            .extension::<clap_plugin_timer_support>(
                clap_sys::ext::timer_support::CLAP_EXT_TIMER_SUPPORT,
            )
            .and_then(|ext| ext.on_timer)
        {
            for id in due {
                // A timer an earlier callback unregistered doesn't fire.
                let live = main_loop.timers().iter().any(|timer| timer.id == id);
                if live {
                    // SAFETY: main thread, a live plugin and a timer it registered.
                    unsafe { on_timer(self.plugin, id) };
                    calls.timers.push(id);
                }
            }
        }

        calls.main_thread = self.run_main_thread();
        calls
    }

    /// The periods of the timers the plugin has registered (CLAP timer-support).
    pub fn registered_timers(&self) -> Vec<Duration> {
        let timers = self.host_data.main_loop.timers();
        timers.iter().map(|timer| timer.period).collect()
    }

    /// `(fd, CLAP flags)` of the fds the plugin has registered (CLAP posix-fd-support).
    pub fn registered_fds(&self) -> Vec<(i32, u32)> {
        self.host_data.main_loop.fds().clone()
    }
}
