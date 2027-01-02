//! Linux: Nova's run loop (`novonotes_run_loop`) driven by the host's.
//!
//! A plugin on Linux has no run loop of its own, so the run loop's Linux backend queues work
//! and exposes a wake fd and the time to its next timer (`RunLoopLocal::dispatch`). Each
//! instance attaches once the backend has initialized it (`host_extensions_ready`), on the
//! host's main thread, and the host drives the loop through [`HostRunLoop`] from then on:
//!
//! - with fd and timer support (CLAP posix-fd-support and timer-support in Bitwig and
//!   REAPER; VST3's `IRunLoop`; the standalone's loop), the wake fd is registered for
//!   reading and a 10 ms timer is registered only while run-loop timers are pending, so an
//!   idle instance costs nothing;
//! - with timers only, a 10 ms timer runs while the instance lives;
//! - with neither, a worker thread watches the wake fd and asks for
//!   `on_main_thread` with `request_callback` (CLAP requires neither extension; VST3 has no
//!   `IRunLoop` without an open editor).
//!
//! Every path ends in [`RunLoopDriver::dispatch`] on the main thread. The run loop is
//! process-wide: instances share it, and each holds one `RunLoopGuard` while attached.

use std::cell::RefCell;
use std::os::fd::RawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{JoinHandle, ThreadId};
use std::time::Duration;

use nova_plugin_api::{
    HostLifecycle, HostRunLoop, PluginPosixFdSupportExtension, PluginTimerSupportExtension,
    PosixFdFlags,
};
use novonotes_run_loop::{RunLoop, RunLoopGuard};
use parking_lot::Mutex;

/// How often the host calls back while run-loop timers are pending: the run loop's timers
/// are this accurate. Nova's editor timers run at 16–33 ms.
const TIMER_PERIOD_MS: u32 = 10;

thread_local! {
    /// The guards attached instances hold, by driver address. `RunLoopGuard` is `!Send`: it
    /// lives on the main thread that attached, never in the (`Send`) instance.
    static GUARDS: RefCell<Vec<(usize, RunLoopGuard)>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct RunLoopDriver {
    host_run_loop: Arc<dyn HostRunLoop>,
    host_lifecycle: Arc<dyn HostLifecycle>,
    attachment: Mutex<Option<Attachment>>,
}

struct Attachment {
    thread: ThreadId,
    wake_fd: RawFd,
    drive: Drive,
}

enum Drive {
    /// The wake fd is registered; `timer` while run-loop timers are pending.
    FdAndTimer { timer: Option<u32> },
    /// A timer for as long as the instance is attached.
    Timer { timer: u32 },
    /// A worker thread asks for `on_main_thread`.
    Worker(Worker),
}

impl RunLoopDriver {
    pub(crate) fn new(
        host_run_loop: Arc<dyn HostRunLoop>,
        host_lifecycle: Arc<dyn HostLifecycle>,
    ) -> Self {
        Self {
            host_run_loop,
            host_lifecycle,
            attachment: Mutex::new(None),
        }
    }

    fn key(&self) -> usize {
        self as *const Self as usize
    }

    /// `[main-thread]` Joins the run loop and asks the host to drive it. Once the host's
    /// extensions are live (`host_extensions_ready`).
    pub(crate) fn attach(&self) {
        let mut attachment = self.attachment.lock();
        if attachment.is_some() {
            return;
        }
        // Fails when another thread owns the run loop: a host that initializes instances
        // on different threads. This instance then runs without one, as on macOS and
        // Windows before an editor opens.
        let guard = match RunLoop::init() {
            Ok(guard) => guard,
            Err(error) => {
                log::warn!("run loop: not attached on this thread ({error})");
                return;
            }
        };
        let wake_fd = guard.local().wake_fd();
        GUARDS.with(|guards| guards.borrow_mut().push((self.key(), guard)));

        let host = &self.host_run_loop;
        // Read only: VST3's `IRunLoop` has no event flags, so clap-wrapper and the native
        // backend hand back the registered flags each time the fd fires, and an ERROR
        // asked for here would come back with every wake. The wake socket's other end lives
        // as long as it does, so it has no errors to report anyway.
        let drive = if host.has_posix_fd_support()
            && host.has_timer_support()
            && host.register_fd(wake_fd, PosixFdFlags::READ)
        {
            Drive::FdAndTimer { timer: None }
        } else if let Some(timer) = host
            .has_timer_support()
            .then(|| host.register_timer(TIMER_PERIOD_MS))
            .flatten()
        {
            Drive::Timer { timer }
        } else {
            Drive::Worker(Worker::start(wake_fd, self.host_lifecycle.clone()))
        };
        log::debug!(
            "run loop: attached ({})",
            match drive {
                Drive::FdAndTimer { .. } => "host fd and timer",
                Drive::Timer { .. } => "host timer",
                Drive::Worker(_) => "request_callback",
            }
        );
        *attachment = Some(Attachment {
            thread: std::thread::current().id(),
            wake_fd,
            drive,
        });
        drop(attachment);
        // Work queued before the fd was registered would wait for the next post otherwise.
        self.dispatch();
    }

    /// `[main-thread]` Runs the run loop's due work, and keeps the host timer registered
    /// only while run-loop timers are pending.
    pub(crate) fn dispatch(&self) {
        {
            let attachment = self.attachment.lock();
            let Some(attachment) = attachment.as_ref() else {
                return;
            };
            if attachment.thread != std::thread::current().id() {
                log::debug!("run loop: host callback on another thread; ignored");
                return;
            }
            if let Drive::Worker(worker) = &attachment.drive {
                worker.callback_requested.store(false, Ordering::Release);
            }
        }
        // Not under the lock: callbacks may open or close editors, which reach this driver.
        let next_timer = match RunLoop::call(|local| local.dispatch()) {
            Ok(next_timer) => next_timer,
            Err(error) => {
                log::debug!("run loop: dispatch failed ({error})");
                return;
            }
        };

        let mut attachment = self.attachment.lock();
        let Some(attachment) = attachment.as_mut() else {
            return;
        };
        match &mut attachment.drive {
            Drive::FdAndTimer { timer } => match (next_timer, *timer) {
                (Some(_), None) => *timer = self.host_run_loop.register_timer(TIMER_PERIOD_MS),
                (None, Some(id)) => {
                    self.host_run_loop.unregister_timer(id);
                    *timer = None;
                }
                _ => {}
            },
            Drive::Timer { .. } => {}
            Drive::Worker(worker) => worker
                .timers_pending
                .store(next_timer.is_some(), Ordering::Release),
        }
    }

    /// `[main-thread]` Stops driving the run loop and releases this instance's hold on it
    /// (`PluginInstance::destroy`, or drop).
    pub(crate) fn detach(&self) {
        let Some(attachment) = self.attachment.lock().take() else {
            return;
        };
        match attachment.drive {
            Drive::FdAndTimer { timer } => {
                self.host_run_loop.unregister_fd(attachment.wake_fd);
                if let Some(timer) = timer {
                    self.host_run_loop.unregister_timer(timer);
                }
            }
            Drive::Timer { timer } => {
                self.host_run_loop.unregister_timer(timer);
            }
            // Joined before the guard goes: the worker polls the wake fd.
            Drive::Worker(worker) => worker.stop(),
        }
        let key = self.key();
        if attachment.thread == std::thread::current().id() {
            let guard = GUARDS.with(|guards| {
                let mut guards = guards.borrow_mut();
                let index = guards.iter().position(|(owner, _)| *owner == key)?;
                Some(guards.swap_remove(index).1)
            });
            drop(guard);
        } else if RunLoop::post(move |_| {
            GUARDS.with(|guards| guards.borrow_mut().retain(|(owner, _)| *owner != key));
        })
        .is_err()
        {
            log::warn!("run loop: detached on another thread; its guard was not released");
        }
    }

    #[cfg(test)]
    fn drive_name(&self) -> Option<&'static str> {
        self.attachment
            .lock()
            .as_ref()
            .map(|attachment| match &attachment.drive {
                Drive::FdAndTimer { timer: None } => "fd",
                Drive::FdAndTimer { timer: Some(_) } => "fd and timer",
                Drive::Timer { .. } => "timer",
                Drive::Worker(_) => "worker",
            })
    }
}

impl Drop for RunLoopDriver {
    fn drop(&mut self) {
        // Normally detached by `PluginInstance::destroy`; this covers a failed `plugin.init`.
        self.detach();
    }
}

impl PluginTimerSupportExtension for RunLoopDriver {
    fn on_timer(&self, _timer_id: u32) {
        self.dispatch();
    }
}

impl PluginPosixFdSupportExtension for RunLoopDriver {
    fn on_fd(&self, fd: i32, flags: PosixFdFlags) {
        if flags.contains(PosixFdFlags::ERROR) {
            log::warn!("run loop: the host reports an error on wake fd {fd}");
        }
        self.dispatch();
    }
}

/// The fallback for hosts without timer-support: waits on the wake fd (or for pending
/// run-loop timers) and asks the host for `on_main_thread`, at most once until it comes.
struct Worker {
    stop: Arc<AtomicBool>,
    stop_fd: Option<Arc<StopFd>>,
    callback_requested: Arc<AtomicBool>,
    timers_pending: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(wake_fd: RawFd, host_lifecycle: Arc<dyn HostLifecycle>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_fd = StopFd::new().map(Arc::new);
        let callback_requested = Arc::new(AtomicBool::new(false));
        let timers_pending = Arc::new(AtomicBool::new(false));
        let thread = stop_fd.clone().and_then(|stop_fd| {
            let stop = stop.clone();
            let callback_requested = callback_requested.clone();
            let timers_pending = timers_pending.clone();
            std::thread::Builder::new()
                .name("nova-run-loop".into())
                .spawn(move || {
                    let tick = Duration::from_millis(TIMER_PERIOD_MS.into());
                    while !stop.load(Ordering::Acquire) {
                        let woken = if callback_requested.load(Ordering::Acquire) {
                            // Waiting for the host: the wake fd stays readable until then.
                            stop_fd.wait(None, Some(tick));
                            false
                        } else {
                            let pending = timers_pending.load(Ordering::Acquire);
                            stop_fd.wait(Some(wake_fd), pending.then_some(tick))
                        };
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let due = woken || timers_pending.load(Ordering::Acquire);
                        if due && !callback_requested.swap(true, Ordering::AcqRel) {
                            host_lifecycle.request_callback();
                        }
                    }
                })
                .ok()
        });
        if thread.is_none() {
            log::warn!("run loop: no worker thread; the run loop is not driven");
        }
        Self {
            stop,
            stop_fd,
            callback_requested,
            timers_pending,
            thread,
        }
    }

    fn stop(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(stop_fd) = &self.stop_fd {
            stop_fd.signal();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// An eventfd that ends a worker's wait.
struct StopFd(std::os::fd::OwnedFd);

impl StopFd {
    /// `None` when the process is out of fds (logged).
    fn new() -> Option<Self> {
        use std::os::fd::FromRawFd;
        // SAFETY: no memory preconditions; the result is checked.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            log::warn!("run loop: eventfd: {}", std::io::Error::last_os_error());
            return None;
        }
        // SAFETY: a new descriptor nothing else owns.
        Some(Self(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) }))
    }

    fn signal(&self) {
        use std::os::fd::AsRawFd;
        let one: u64 = 1;
        // SAFETY: writes 8 bytes from a live u64 to an owned eventfd.
        let _ = unsafe { libc::write(self.0.as_raw_fd(), (&one as *const u64).cast(), 8) };
    }

    /// Waits for `fd` to be readable, a stop signal, or `timeout`; true when `fd` is readable.
    fn wait(&self, fd: Option<RawFd>, timeout: Option<Duration>) -> bool {
        use std::os::fd::AsRawFd;
        let mut fds = [
            libc::pollfd {
                fd: self.0.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                // poll ignores negative fds.
                fd: fd.unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let timeout = timeout.map_or(-1, |timeout| timeout.as_millis() as libc::c_int);
        // SAFETY: two valid pollfds.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        ready > 0 && fds[1].revents & libc::POLLIN != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicU32;

    /// A host with optional timer and fd support that records registrations.
    #[derive(Default)]
    struct FakeHost {
        timers: bool,
        fds: bool,
        registered_timers: Mutex<HashMap<u32, u32>>,
        registered_fds: Mutex<Vec<RawFd>>,
        next_timer: AtomicU32,
        callbacks_requested: AtomicU32,
    }

    impl HostRunLoop for FakeHost {
        fn has_timer_support(&self) -> bool {
            self.timers
        }
        fn register_timer(&self, period_ms: u32) -> Option<u32> {
            let id = self.next_timer.fetch_add(1, Ordering::SeqCst) + 1;
            self.timers
                .then(|| self.registered_timers.lock().insert(id, period_ms))
                .map(|_| id)
        }
        fn unregister_timer(&self, timer_id: u32) -> bool {
            self.registered_timers.lock().remove(&timer_id).is_some()
        }
        fn has_posix_fd_support(&self) -> bool {
            self.fds
        }
        fn register_fd(&self, fd: i32, _flags: PosixFdFlags) -> bool {
            self.fds && {
                self.registered_fds.lock().push(fd);
                true
            }
        }
        fn unregister_fd(&self, fd: i32) -> bool {
            let mut fds = self.registered_fds.lock();
            let before = fds.len();
            fds.retain(|registered| *registered != fd);
            fds.len() < before
        }
    }

    impl HostLifecycle for FakeHost {
        fn request_restart(&self) {}
        fn request_process(&self) {}
        fn request_callback(&self) {
            self.callbacks_requested.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn driver(host: &Arc<FakeHost>) -> RunLoopDriver {
        RunLoopDriver::new(host.clone(), host.clone())
    }

    fn is_readable(fd: RawFd) -> bool {
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        unsafe { libc::poll(&mut pollfd, 1, 0) == 1 }
    }

    // The run loop is process-wide: these tests share it and run one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn with_fd_and_timer_support_the_timer_is_registered_only_while_timers_are_pending() {
        let _serial = SERIAL.lock();
        let host = Arc::new(FakeHost {
            timers: true,
            fds: true,
            ..FakeHost::default()
        });
        let driver = driver(&host);
        driver.attach();
        assert_eq!(driver.drive_name(), Some("fd"));
        let wake_fd = host.registered_fds.lock()[0];
        assert!(host.registered_timers.lock().is_empty());

        // A post from another thread makes the registered fd readable; on_fd runs it.
        let ran = Arc::new(AtomicBool::new(false));
        let ran_in_post = ran.clone();
        std::thread::spawn(move || {
            RunLoop::post(move |_| ran_in_post.store(true, Ordering::SeqCst)).unwrap()
        })
        .join()
        .unwrap();
        assert!(is_readable(wake_fd));
        driver.on_fd(wake_fd, PosixFdFlags::READ);
        assert!(ran.load(Ordering::SeqCst));
        assert!(!is_readable(wake_fd));

        // A run-loop timer: the host timer comes while it is pending and goes after.
        let fired = Arc::new(AtomicBool::new(false));
        let fired_in_timer = fired.clone();
        RunLoop::call(move |local| {
            local
                .schedule(Duration::from_millis(20), move |_| {
                    fired_in_timer.store(true, Ordering::SeqCst)
                })
                .detach()
        })
        .unwrap();
        driver.on_fd(wake_fd, PosixFdFlags::READ);
        let timer = *host
            .registered_timers
            .lock()
            .keys()
            .next()
            .expect("a timer");
        assert_eq!(host.registered_timers.lock()[&timer], TIMER_PERIOD_MS);
        std::thread::sleep(Duration::from_millis(30));
        driver.on_timer(timer);
        assert!(fired.load(Ordering::SeqCst));
        assert!(host.registered_timers.lock().is_empty());

        driver.detach();
        assert!(host.registered_fds.lock().is_empty());
        assert!(!RunLoop::is_initialized());
    }

    #[test]
    fn with_timer_support_only_a_timer_runs_while_attached() {
        let _serial = SERIAL.lock();
        let host = Arc::new(FakeHost {
            timers: true,
            ..FakeHost::default()
        });
        let driver = driver(&host);
        driver.attach();
        assert_eq!(driver.drive_name(), Some("timer"));
        let timer = *host
            .registered_timers
            .lock()
            .keys()
            .next()
            .expect("a timer");

        let ran = Arc::new(AtomicBool::new(false));
        let ran_in_post = ran.clone();
        RunLoop::post(move |_| ran_in_post.store(true, Ordering::SeqCst)).unwrap();
        driver.on_timer(timer);
        assert!(ran.load(Ordering::SeqCst));
        assert_eq!(host.registered_timers.lock().len(), 1);

        driver.detach();
        assert!(host.registered_timers.lock().is_empty());
    }

    #[test]
    fn without_host_support_a_worker_requests_main_thread_callbacks() {
        let _serial = SERIAL.lock();
        let host = Arc::new(FakeHost::default());
        let driver = driver(&host);
        driver.attach();
        assert_eq!(driver.drive_name(), Some("worker"));

        let ran = Arc::new(AtomicBool::new(false));
        let ran_in_post = ran.clone();
        std::thread::spawn(move || {
            RunLoop::post(move |_| ran_in_post.store(true, Ordering::SeqCst)).unwrap()
        })
        .join()
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while host.callbacks_requested.load(Ordering::SeqCst) == 0 {
            assert!(std::time::Instant::now() < deadline, "no request_callback");
            std::thread::sleep(Duration::from_millis(1));
        }
        // The host's on_main_thread.
        driver.dispatch();
        assert!(ran.load(Ordering::SeqCst));

        driver.detach();
        assert!(!RunLoop::is_initialized());
    }

    #[test]
    fn instances_share_the_run_loop_and_the_last_detach_releases_it() {
        let _serial = SERIAL.lock();
        let host = Arc::new(FakeHost {
            timers: true,
            fds: true,
            ..FakeHost::default()
        });
        let first = driver(&host);
        let second = driver(&host);
        first.attach();
        second.attach();
        assert_eq!(host.registered_fds.lock().len(), 2);

        first.detach();
        assert!(RunLoop::is_initialized());
        second.detach();
        assert!(!RunLoop::is_initialized());
        assert!(host.registered_fds.lock().is_empty());
    }
}
