//! The main thread LV2 doesn't give a plugin, and the process-wide list of live instances
//! it serves.
//!
//! LV2 has no main-thread callback, no timers and no run loop. The core's `[main-thread]`
//! calls (the plugin's callback, its timers and fds, the restart emulation, creating and
//! destroying the core) run here:
//!
//! - Linux: a thread of the backend's own (`nova-lv2-main`), started with the first
//!   instance and kept for the binary's life (the library is kept loaded for it), asleep
//!   in `poll(2)` on a wake pipe and the plugins' fds. Nova's run loop lives on it. No LV2 host calls a plugin on a UI thread
//!   unless its editor is open, and the editor runs in a helper process on Linux, so
//!   nothing needs the host's own thread.
//! - macOS and Windows: the shared main-thread tick (`nova_format_runtime::MainTick`),
//!   as VST3 has it. Creating and destroying the core run on the host's instantiation
//!   thread, serialised by the core's lock as other formats' host-main calls are.
//!
//! Requests raised on the audio thread only set flags (no wake, which would be a system
//! call): the thread looks at them every [`TICK_MS`].

use std::sync::Arc;

use nova_format_runtime::InstanceRegistry;

use crate::guard;
use crate::instance::Instance;

/// How often the main thread looks at its instances' requests; plugin timers run no
/// faster.
pub(crate) const TICK_MS: u32 = 30;

static INSTANCES: InstanceRegistry<Instance> = InstanceRegistry::new();

/// Adds a new instance, starting the tick with the first.
pub(crate) fn register(instance: &Arc<Instance>) {
    INSTANCES.register(instance.token, instance, platform::start);
}

/// Removes an instance, stopping the tick with the last.
pub(crate) fn unregister(token: u64) {
    INSTANCES.unregister(token, platform::stop);
}

/// The live instance whose handle is `handle`, without reading through it: a UI's
/// `instance-access` handle is only used once this binary's own instance has it.
pub(crate) fn find(handle: *mut std::ffi::c_void) -> Option<Arc<Instance>> {
    let mut live = Vec::new();
    INSTANCES.live_into(&mut live);
    live.into_iter()
        .find(|instance| std::ptr::eq(Arc::as_ptr(instance).cast(), handle.cast_const()))
}

/// Every live instance's main-thread work. `[main-thread]`
pub(crate) fn tick() {
    INSTANCES.for_each(|instance| guard("lv2 main-thread tick", (), || instance.idle()));
}

pub(crate) use platform::{run_sync, wake};

#[cfg(not(target_os = "linux"))]
mod platform {
    use nova_format_runtime::{MainTick, Tick};

    static TICK: MainTick = MainTick::new("lv2", super::TICK_MS);

    struct Idle;

    impl Tick for Idle {
        fn tick() {
            super::tick();
        }
    }

    pub(super) fn start() {
        TICK.start::<Idle>();
    }

    pub(super) fn stop() {
        TICK.stop();
    }

    /// The tick looks at the requests on its own.
    pub(crate) fn wake() {}

    /// Runs `call` here: the host's instantiation thread stands in for the main thread,
    /// serialised with it by the core's lock, as other formats' host-main calls are.
    pub(crate) fn run_sync(call: impl FnOnce() + Send + 'static) {
        call();
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::thread::ThreadId;
    use std::time::{Duration, Instant};

    use nova_plugin_api::PosixFdFlags;

    use super::{INSTANCES, TICK_MS, tick};
    use crate::guard;
    use crate::instance::Instance;

    /// How long a call handed to the main thread is waited for before the caller goes on
    /// (the call still runs).
    const SYNC_WAIT: Duration = Duration::from_secs(10);

    type Job = Box<dyn FnOnce() + Send>;

    struct MainThread {
        id: ThreadId,
        jobs: Mutex<Vec<Job>>,
        /// The wake pipe's write end; the thread reads the other.
        write: i32,
    }

    static MAIN: OnceLock<Option<MainThread>> = OnceLock::new();

    fn main() -> Option<&'static MainThread> {
        MAIN.get_or_init(spawn).as_ref()
    }

    fn spawn() -> Option<MainThread> {
        // The thread outlives any one instance: a host unloading the library under it
        // would crash. Without the pin, the callers' threads stand in for it.
        if !nova_format_runtime::keep_library_loaded() {
            return None;
        }
        let mut fds = [0; 2];
        // SAFETY: `fds` has room for the two descriptors `pipe2` writes.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            log::error!("lv2: no wake pipe for the main thread");
            return None;
        }
        let (read, write) = (fds[0], fds[1]);
        let (sender, receiver) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("nova-lv2-main".into())
            .spawn(move || {
                let _ = sender.send(std::thread::current().id());
                run(read);
            });
        match spawned.ok().and_then(|_| receiver.recv().ok()) {
            Some(id) => Some(MainThread {
                id,
                jobs: Mutex::new(Vec::new()),
                write,
            }),
            None => {
                log::error!("lv2: the main thread didn't start");
                None
            }
        }
    }

    pub(super) fn start() {
        // Started once and kept: the run loop it owns is the process's.
        let _ = main();
    }

    /// The thread stays for the binary's life, asleep until the next instance.
    pub(super) fn stop() {}

    /// Wakes the main thread to look at its jobs and instances now. `[non-realtime]`
    pub(crate) fn wake() {
        if let Some(main) = MAIN.get().and_then(Option::as_ref) {
            let byte = 1u8;
            // SAFETY: one byte from a live local into the pipe's write end; a full pipe
            // (EAGAIN) already has a wake waiting.
            unsafe { libc::write(main.write, (&raw const byte).cast(), 1) };
        }
    }

    /// Runs `call` on the main thread and waits for it (at most [`SYNC_WAIT`]); on the
    /// main thread itself, at once.
    pub(crate) fn run_sync(call: impl FnOnce() + Send + 'static) {
        let Some(main) = main() else {
            call();
            return;
        };
        if std::thread::current().id() == main.id {
            call();
            return;
        }
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = done.clone();
        let job: Job = Box::new(move || {
            guard("lv2 main-thread call", (), call);
            let (lock, condvar) = &*signal;
            *lock.lock().unwrap_or_else(|poison| poison.into_inner()) = true;
            condvar.notify_all();
        });
        main.jobs
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(job);
        wake();
        let (lock, condvar) = &*done;
        let finished = lock.lock().unwrap_or_else(|poison| poison.into_inner());
        let (finished, _) = condvar
            .wait_timeout_while(finished, SYNC_WAIT, |finished| !*finished)
            .unwrap_or_else(|poison| poison.into_inner());
        if !*finished {
            log::warn!("lv2: the main thread didn't answer in time; going on without it");
        }
    }

    /// The thread's loop: wait for a wake, a plugin's fd or the next tick, then serve
    /// the jobs, the instances and the fds that are ready.
    fn run(read: i32) {
        let mut live: Vec<Arc<Instance>> = Vec::new();
        let mut polled: Vec<libc::pollfd> = Vec::new();
        // Each polled fd's instance, by token.
        let mut owners: Vec<(u64, i32)> = Vec::new();
        loop {
            INSTANCES.live_into(&mut live);
            polled.clear();
            owners.clear();
            polled.push(libc::pollfd {
                fd: read,
                events: libc::POLLIN,
                revents: 0,
            });
            for instance in &live {
                for (fd, flags) in instance.fds.lock().iter() {
                    let mut events = 0;
                    if flags.contains(PosixFdFlags::READ) {
                        events |= libc::POLLIN;
                    }
                    if flags.contains(PosixFdFlags::WRITE) {
                        events |= libc::POLLOUT;
                    }
                    polled.push(libc::pollfd {
                        fd: *fd,
                        events,
                        revents: 0,
                    });
                    owners.push((instance.token, *fd));
                }
            }
            // A UI's window (the plugin in another process) is served at each tick too.
            let timeout = if live.is_empty() && !crate::ui::any_container() {
                -1
            } else {
                let tick = Duration::from_millis(u64::from(TICK_MS));
                let now = Instant::now();
                let next_timer = live
                    .iter()
                    .filter_map(|instance| instance.next_timer())
                    .min()
                    .map_or(tick, |due| due.saturating_duration_since(now));
                next_timer.min(tick).as_millis() as i32
            };
            // Instances aren't held while asleep: one may go meanwhile.
            live.clear();
            // SAFETY: `polled` holds `polled.len()` initialised entries.
            unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, timeout) };
            if polled[0].revents != 0 {
                let mut drain = [0u8; 64];
                // SAFETY: reads into a live local buffer of its own length; the pipe is
                // non-blocking, so an empty one answers at once.
                while unsafe { libc::read(read, drain.as_mut_ptr().cast(), drain.len()) } > 0 {}
            }
            let jobs = match MAIN.get().and_then(Option::as_ref) {
                Some(main) => std::mem::take(
                    &mut *main
                        .jobs
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner()),
                ),
                None => Vec::new(),
            };
            for job in jobs {
                job();
            }
            tick();
            crate::ui::tick_containers();
            INSTANCES.live_into(&mut live);
            for (pollfd, (token, fd)) in polled[1..].iter().zip(&owners) {
                if pollfd.revents == 0 {
                    continue;
                }
                let mut flags = PosixFdFlags::empty();
                if pollfd.revents & libc::POLLIN != 0 {
                    flags |= PosixFdFlags::READ;
                }
                if pollfd.revents & libc::POLLOUT != 0 {
                    flags |= PosixFdFlags::WRITE;
                }
                if pollfd.revents & (libc::POLLERR | libc::POLLHUP) != 0 {
                    flags |= PosixFdFlags::ERROR;
                }
                // The instance may have gone or dropped the fd meanwhile.
                if let Some(instance) = live.iter().find(|instance| {
                    instance.token == *token
                        && instance.fds.lock().iter().any(|(known, _)| known == fd)
                }) {
                    guard("lv2 fd", (), || instance.fire_fd(*fd, flags));
                }
            }
            live.clear();
        }
    }
}
