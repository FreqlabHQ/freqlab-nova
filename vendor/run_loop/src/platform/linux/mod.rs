//! [Freqlab Nova] Host-driven Linux backend.
//!
//! A plugin on Linux has no run loop of its own and must not assume one: GTK/GLib hosts
//! (Ardour, Carla) pump GLib, but Bitwig, Renoise and clap-wrapper's standalone run their own
//! loops, and initialising GTK inside a GTK2 host breaks it. So this backend uses no GLib or
//! GTK. Work is queued here and run by [`PlatformRunLoop::dispatch`] on the run loop thread:
//!
//! - a socket ([`PlatformRunLoop::wake_fd`]) becomes readable whenever work is queued (a
//!   cross-thread send, a new timer, a stop request), so a host can watch it. It is one end
//!   of a socket pair rather than an eventfd because some hosts' run loops service only
//!   socket fds (Ardour's VST3 `IRunLoop`);
//! - `dispatch` runs queued callbacks and due timers and returns the time until the next
//!   timer, so a host-driven caller knows when to come back.
//!
//! In a plugin, Nova registers the fd with CLAP `posix-fd-support` and a timer with CLAP
//! `timer-support` (nova_plugin's run loop driver); clap-wrapper maps both onto VST3's
//! `Steinberg::Linux::IRunLoop` and its standalone's epoll loop. `run`, `run_app` and
//! `block_on` drive the loop themselves with poll(2), for standalone programs and tests.
//!
//! Upstream wxp used the GLib default context and initialised GTK on "the first thread that
//! touched the library".

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) type HandleType = usize;
pub(crate) const INVALID_HANDLE: HandleType = 0;

type LocalCallback = Box<dyn FnOnce()>;
type SendCallback = Box<dyn FnOnce() + Send>;

pub(crate) struct PollSession {
    /// Polling state for `RunLoop::block_on`: for the first few milliseconds dispatch
    /// without waiting, then wait on the wake fd between dispatches.
    start: Instant,
    timed_out: bool,
}

impl PollSession {
    pub(crate) fn new() -> Self {
        Self {
            start: Instant::now(),
            timed_out: false,
        }
    }
}

/// [Freqlab Nova] The non-blocking, close-on-exec socket pair that signals queued work:
/// a byte written to one end makes the other, the wake fd, readable. A socket rather than
/// an eventfd because some hosts' run loops watch only sockets (Ardour's VST3 `IRunLoop`).
struct WakeFd {
    /// The end hosts watch.
    read: OwnedFd,
    write: OwnedFd,
}

impl WakeFd {
    fn new() -> io::Result<Self> {
        let mut pair = [0; 2];
        let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
        // SAFETY: `pair` holds the two fds socketpair writes; the result is checked.
        if unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, pair.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: two new descriptors that nothing else owns.
        let (read, write) =
            unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) };
        Ok(Self { read, write })
    }

    /// Makes the wake fd readable. Never blocks: with the socket's buffer full, it is
    /// readable already.
    fn signal(&self) {
        let one = 1_u8;
        // SAFETY: sends 1 byte from a live u8 on a socket this struct owns; MSG_NOSIGNAL:
        // never SIGPIPE, though the other end lives as long as this one.
        let _ = unsafe {
            libc::send(
                self.write.as_raw_fd(),
                (&one as *const u8).cast(),
                1,
                libc::MSG_NOSIGNAL,
            )
        };
    }

    /// Reads every pending byte so a level-triggered watcher stops reporting the fd
    /// readable.
    fn drain(&self) {
        let mut buffer = [0_u8; 64];
        loop {
            // SAFETY: reads into a live buffer of its length from a socket this struct
            // owns; a non-blocking read with nothing pending fails with EAGAIN.
            let read = unsafe {
                libc::recv(
                    self.read.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    0,
                )
            };
            if read < buffer.len() as isize {
                break;
            }
        }
    }

    /// Waits until the fd is readable or `timeout` passes (`None`: no limit).
    fn wait(&self, timeout: Option<Duration>) {
        let timeout_ms = match timeout {
            // Round up so a timer that is 0.4 ms away isn't polled for in a busy loop.
            Some(timeout) => timeout
                .as_micros()
                .div_ceil(1000)
                .min(libc::c_int::MAX as u128) as libc::c_int,
            None => -1,
        };
        let mut pollfd = libc::pollfd {
            fd: self.read.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd. EINTR and other errors just end the wait early; the
        // caller dispatches and waits again.
        unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
    }
}

/// State shared with senders on other threads.
struct Shared {
    wake: WakeFd,
    queue: Mutex<SendQueue>,
}

struct SendQueue {
    callbacks: VecDeque<SendCallback>,
    is_shutdown: bool,
}

struct Timer {
    handle: HandleType,
    deadline: Instant,
    callback: LocalCallback,
}

pub(crate) struct PlatformRunLoop {
    shared: Arc<Shared>,
    next_handle: Cell<HandleType>,
    // Few timers are live at once (an editor's push and signal timers), so a list is enough.
    timers: RefCell<Vec<Timer>>,
    stop_requested: Cell<bool>,
    is_shutdown: Cell<bool>,
}

impl PlatformRunLoop {
    pub(crate) fn new() -> Self {
        let wake = WakeFd::new().unwrap_or_else(|error| {
            // Only fd exhaustion gets here; without a wake fd the run loop can't work.
            let message = format!("run loop: socketpair failed: {error}");
            log::error!("{message}");
            panic!("{message}");
        });
        Self {
            shared: Arc::new(Shared {
                wake,
                queue: Mutex::new(SendQueue {
                    callbacks: VecDeque::new(),
                    is_shutdown: false,
                }),
            }),
            next_handle: Cell::new(INVALID_HANDLE + 1),
            timers: RefCell::new(Vec::new()),
            stop_requested: Cell::new(false),
            is_shutdown: Cell::new(false),
        }
    }

    /// The fd that becomes readable when work is queued. It closes with the run loop (senders
    /// hold it weakly): unregister it from the host before the last `RunLoopGuard` is
    /// released.
    pub(crate) fn wake_fd(&self) -> RawFd {
        self.shared.wake.read.as_raw_fd()
    }

    /// Runs queued callbacks, then the timers that were due when it started, and returns the
    /// time until the next timer (`None`: no timers).
    ///
    /// Callbacks may re-enter (schedule, cancel, post, even `block_on`); nothing is borrowed
    /// while one runs. Work queued while dispatching signals the wake fd again, so it runs
    /// on the next dispatch rather than starving the host.
    pub(crate) fn dispatch(&self) -> Option<Duration> {
        if self.is_shutdown.get() {
            return None;
        }
        self.shared.wake.drain();

        let callbacks = std::mem::take(&mut self.shared.queue.lock().unwrap().callbacks);
        for callback in callbacks {
            callback();
        }

        let now = Instant::now();
        while let Some(callback) = self.take_due_timer(now) {
            callback();
        }

        self.next_timer_in()
    }

    fn take_due_timer(&self, now: Instant) -> Option<LocalCallback> {
        let mut timers = self.timers.borrow_mut();
        let index = timers
            .iter()
            .enumerate()
            .filter(|(_, timer)| timer.deadline <= now)
            .min_by_key(|(_, timer)| (timer.deadline, timer.handle))
            .map(|(index, _)| index)?;
        Some(timers.swap_remove(index).callback)
    }

    fn next_timer_in(&self) -> Option<Duration> {
        let now = Instant::now();
        self.timers
            .borrow()
            .iter()
            .map(|timer| timer.deadline.saturating_duration_since(now))
            .min()
    }

    pub(crate) fn unschedule(&self, handle: HandleType) {
        if self.is_shutdown.get() {
            return;
        }
        // Dropped after the borrow ends: a callback's destructor may touch the run loop.
        let removed: Vec<Timer> = {
            let mut timers = self.timers.borrow_mut();
            let (removed, kept) = std::mem::take(&mut *timers)
                .into_iter()
                .partition(|timer| timer.handle == handle);
            *timers = kept;
            removed
        };
        drop(removed);
    }

    fn next_handle(&self) -> HandleType {
        let handle = self.next_handle.get();
        self.next_handle.replace(handle + 1);
        handle
    }

    #[must_use]
    pub(crate) fn schedule<F>(&self, in_time: Duration, callback: F) -> HandleType
    where
        F: FnOnce() + 'static,
    {
        if self.is_shutdown.get() {
            return INVALID_HANDLE;
        }
        let handle = self.next_handle();
        self.timers.borrow_mut().push(Timer {
            handle,
            deadline: Instant::now() + in_time,
            callback: Box::new(callback),
        });
        // A host-driven caller may have no timer armed (or one for a later deadline): wake it
        // so it dispatches and learns the new deadline.
        self.shared.wake.signal();
        handle
    }

    pub(crate) fn run(&self) {
        self.stop_requested.set(false);
        while !self.stop_requested.get() && !self.is_shutdown.get() {
            let next_timer = self.dispatch();
            if self.stop_requested.get() || self.is_shutdown.get() {
                break;
            }
            self.shared.wake.wait(next_timer);
        }
        self.stop_requested.set(false);
    }

    pub(crate) fn stop(&self) {
        self.stop_requested.set(true);
        self.shared.wake.signal();
    }

    pub(crate) fn shutdown(&self) {
        if self.is_shutdown.replace(true) {
            return;
        }
        // Drop every boxed callback now, while this library is still loaded: a host may
        // unload it right after the last guard is released.
        let timers = std::mem::take(&mut *self.timers.borrow_mut());
        drop(timers);
        let callbacks = {
            let mut queue = self.shared.queue.lock().unwrap();
            queue.is_shutdown = true;
            std::mem::take(&mut queue.callbacks)
        };
        drop(callbacks);
        self.stop_requested.set(true);
    }

    // There is no toolkit loop to run: an app is the same loop.
    pub(crate) fn run_app(&self) {
        self.run();
    }

    pub(crate) fn stop_app(&self) {
        self.stop();
    }

    pub(crate) fn poll_once(&self, poll_session: &mut PollSession) {
        let next_timer = self.dispatch();
        if !poll_session.timed_out {
            poll_session.timed_out = poll_session.start.elapsed() >= Duration::from_millis(6);
        } else {
            self.shared.wake.wait(next_timer);
        }
    }

    pub(crate) fn new_sender(&self) -> PlatformRunLoopSender {
        PlatformRunLoopSender {
            shared: Arc::downgrade(&self.shared),
        }
    }
}

impl Drop for PlatformRunLoop {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone)]
pub(crate) struct PlatformRunLoopSender {
    shared: std::sync::Weak<Shared>,
}

impl PlatformRunLoopSender {
    pub(crate) fn send<F>(&self, callback: F) -> bool
    where
        F: FnOnce() + 'static + Send,
    {
        let Some(shared) = self.shared.upgrade() else {
            return false;
        };
        {
            let mut queue = shared.queue.lock().unwrap();
            if queue.is_shutdown {
                return false;
            }
            queue.callbacks.push_back(Box::new(callback));
        }
        shared.wake.signal();
        true
    }
}

pub(crate) type PlatformThreadId = usize;

pub(crate) fn get_system_thread_id() -> PlatformThreadId {
    // SAFETY: pthread_self has no preconditions.
    unsafe { libc::pthread_self() as usize }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn is_readable(fd: RawFd) -> bool {
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, zero timeout.
        unsafe { libc::poll(&mut pollfd, 1, 0) == 1 }
    }

    #[test]
    fn a_send_from_another_thread_makes_the_wake_fd_readable_until_dispatched() {
        let run_loop = PlatformRunLoop::new();
        let sender = run_loop.new_sender();
        let ran = Arc::new(AtomicUsize::new(0));
        let ran_in_callback = ran.clone();
        std::thread::spawn(move || {
            assert!(sender.send(move || {
                ran_in_callback.fetch_add(1, Ordering::SeqCst);
            }));
        })
        .join()
        .unwrap();

        assert!(is_readable(run_loop.wake_fd()));
        assert_eq!(run_loop.dispatch(), None);
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        assert!(!is_readable(run_loop.wake_fd()));
    }

    #[test]
    fn the_wake_fd_is_a_socket_and_stays_readable_however_often_it_is_signalled() {
        let run_loop = PlatformRunLoop::new();
        let fd = run_loop.wake_fd();
        // SAFETY: `fstat` writes only into `stat`.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: as above, for a live fd.
        assert_eq!(unsafe { libc::fstat(fd, &mut stat) }, 0);
        assert_eq!(stat.st_mode & libc::S_IFMT, libc::S_IFSOCK);
        // More signals than the socket's buffer holds: none blocks, and one dispatch
        // empties it.
        let sender = run_loop.new_sender();
        for _ in 0..100_000 {
            run_loop.shared.wake.signal();
        }
        assert!(sender.send(|| {}));
        assert!(is_readable(fd));
        run_loop.dispatch();
        assert!(!is_readable(fd));
    }

    #[test]
    fn timers_run_in_deadline_order_once_due_and_report_the_next_deadline() {
        let run_loop = PlatformRunLoop::new();
        let order = Rc::new(RefCell::new(Vec::new()));
        for (name, delay) in [("late", 30), ("early", 0), ("later", 10_000)] {
            let order = order.clone();
            let _ = run_loop.schedule(Duration::from_millis(delay), move || {
                order.borrow_mut().push(name)
            });
        }
        // Scheduling wakes a host-driven caller.
        assert!(is_readable(run_loop.wake_fd()));

        let next = run_loop.dispatch().expect("two timers left");
        assert_eq!(*order.borrow(), ["early"]);
        assert!(next <= Duration::from_millis(30));

        std::thread::sleep(Duration::from_millis(35));
        let next = run_loop.dispatch().expect("one timer left");
        assert_eq!(*order.borrow(), ["early", "late"]);
        assert!(next > Duration::from_secs(9));
    }

    #[test]
    fn an_unscheduled_timer_never_runs() {
        let run_loop = PlatformRunLoop::new();
        let ran = Rc::new(Cell::new(false));
        let ran_in_timer = ran.clone();
        let handle = run_loop.schedule(Duration::ZERO, move || ran_in_timer.set(true));
        run_loop.unschedule(handle);
        assert_eq!(run_loop.dispatch(), None);
        assert!(!ran.get());
    }

    #[test]
    fn a_timer_scheduled_from_a_timer_waits_for_the_next_dispatch() {
        let run_loop = Rc::new(PlatformRunLoop::new());
        let count = Rc::new(Cell::new(0));
        let inner_loop = run_loop.clone();
        let inner_count = count.clone();
        let _ = run_loop.schedule(Duration::ZERO, move || {
            inner_count.set(inner_count.get() + 1);
            let again = inner_count.clone();
            let _ = inner_loop.schedule(Duration::ZERO, move || again.set(again.get() + 1));
        });
        run_loop.dispatch();
        assert_eq!(count.get(), 1);
        run_loop.dispatch();
        assert_eq!(count.get(), 2);
    }

    #[test]
    fn run_returns_after_stop_and_sends_fail_after_shutdown() {
        let run_loop = Rc::new(PlatformRunLoop::new());
        let stopper = run_loop.clone();
        let _ = run_loop.schedule(Duration::from_millis(5), move || stopper.stop());
        run_loop.run();

        let sender = run_loop.new_sender();
        run_loop.shutdown();
        assert!(!sender.send(|| {}));
        assert_eq!(run_loop.dispatch(), None);
    }
}
