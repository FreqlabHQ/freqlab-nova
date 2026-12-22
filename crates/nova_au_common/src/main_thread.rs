//! The work a unit does on the main thread: the plugin's own timers, fired from the
//! front end's tick, and calls onto the main queue, either without waiting or waiting a
//! bounded time for the main thread to take the call up.
//!
//! No call here waits for the main thread without a bound. AU hosts call a unit from
//! whichever thread they like, and one whose main thread is waiting for the call being
//! answered (it joins the worker that closes a unit, say) would never take the work up.

use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

#[derive(Debug)]
struct Timer {
    id: u32,
    period: Duration,
    next: Instant,
}

/// The timers a plugin registered (its `HostRunLoop`), fired by the main-thread tick.
#[derive(Debug, Default)]
pub struct PluginTimers(Mutex<Vec<Timer>>);

impl PluginTimers {
    /// Registers a timer of at least `min_period_ms`; returns its ID.
    pub fn register(&self, period_ms: u32, min_period_ms: u32) -> u32 {
        let period = Duration::from_millis(u64::from(period_ms.max(min_period_ms)));
        let mut timers = self.0.lock();
        let id = nova_format_runtime::free_timer_id(timers.iter().map(|timer| timer.id));
        timers.push(Timer {
            id,
            period,
            next: Instant::now() + period,
        });
        id
    }

    /// Removes the timer `timer_id`; false when there was none.
    pub fn unregister(&self, timer_id: u32) -> bool {
        let mut timers = self.0.lock();
        let before = timers.len();
        timers.retain(|timer| timer.id != timer_id);
        before != timers.len()
    }

    /// The timers due now, rescheduled.
    pub fn due(&self) -> Vec<u32> {
        let now = Instant::now();
        self.0
            .lock()
            .iter_mut()
            .filter(|timer| timer.next <= now)
            .map(|timer| {
                timer.next = now + timer.period;
                timer.id
            })
            .collect()
    }
}

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: unsafe extern "C" fn(*mut c_void),
    );
}

/// How long a host's call waits for the main thread to take its work up
/// ([`run_on_main_within`]). Long enough for a main thread busy drawing; short enough
/// that a host whose main thread is blocked doesn't notice it.
pub const MAIN_THREAD_WAIT: Duration = Duration::from_millis(500);

/// Whether this is the process's main thread, AppKit's.
pub fn is_main_thread() -> bool {
    objc2_foundation::NSThread::isMainThread_class()
}

/// Runs `work` on the main thread later, without waiting for it.
pub fn run_on_main_async(work: impl FnOnce() + Send + 'static) {
    unsafe extern "C" fn trampoline(context: *mut c_void) {
        // SAFETY: the box `run_on_main_async` leaked, taken back once.
        let work = unsafe { Box::from_raw(context.cast::<Box<dyn FnOnce() + Send>>()) };
        crate::guard("au main-thread work", (), *work);
    }
    let work: Box<Box<dyn FnOnce() + Send>> = Box::new(Box::new(work));
    // SAFETY: the main queue; the trampoline owns the context from here.
    unsafe {
        dispatch_async_f(
            std::ptr::addr_of!(_dispatch_main_q),
            Box::into_raw(work).cast(),
            trampoline,
        )
    };
}

/// How a [`run_on_main_within`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainHop<R> {
    /// The work ran, with this answer.
    Ran(R),
    /// The main thread did not take the work up in time: it never runs, and the caller
    /// may do it another way.
    NotTakenUp,
    /// The work started on the main thread and panicked there (logged there). How far it
    /// got isn't known, so a caller doesn't run it again.
    Panicked,
}

/// Runs `work` on the main thread and waits for it, for at most `limit` to start: the
/// answer is [`MainHop::NotTakenUp`], and `work` is never run, when the main thread has
/// not taken it up by then (it is blocked, perhaps waiting for the very call this one is
/// made from, or runs no run loop). Once the main thread has started `work` the caller
/// waits for it to finish, however long. On the main thread itself `work` runs at once,
/// and a panic in it unwinds to the caller's own guard.
///
/// The caller must hold no lock `work` waits for: that wait would never end.
pub fn run_on_main_within<R: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> R + Send + 'static,
) -> MainHop<R> {
    if is_main_thread() {
        return MainHop::Ran(work());
    }
    let hop = std::sync::Arc::new(Shared {
        claim: std::sync::atomic::AtomicU8::new(Shared::<R>::WAITING),
        result: Mutex::new(None),
        done: parking_lot::Condvar::new(),
    });
    let on_main = hop.clone();
    run_on_main_async(move || {
        // Whoever moves the claim on from `WAITING` owns the work: the main thread runs
        // it, or the caller, having waited long enough, has it dropped unrun.
        if !on_main.claim(Shared::<R>::RUNNING) {
            return;
        }
        // A panic in the work still wakes the caller.
        let result = crate::guard("au main-thread work", MainHop::Panicked, || {
            MainHop::Ran(work())
        });
        *on_main.result.lock() = Some(result);
        on_main.done.notify_all();
    });
    let mut result = hop.result.lock();
    let deadline = Instant::now() + limit;
    while result.is_none() {
        if hop.done.wait_until(&mut result, deadline).timed_out() {
            break;
        }
    }
    if result.is_none() && hop.claim(Shared::<R>::ABANDONED) {
        return MainHop::NotTakenUp;
    }
    // The main thread has the work: wait it out.
    loop {
        if let Some(result) = result.take() {
            return result;
        }
        hop.done.wait(&mut result);
    }
}

/// What a caller and the main thread share for one [`run_on_main_within`].
struct Shared<R> {
    claim: std::sync::atomic::AtomicU8,
    /// How the work ended, once the main thread has run it.
    result: Mutex<Option<MainHop<R>>>,
    done: parking_lot::Condvar,
}

impl<R> Shared<R> {
    const WAITING: u8 = 0;
    const RUNNING: u8 = 1;
    const ABANDONED: u8 = 2;

    /// Moves the claim from `WAITING` to `to`; false when the other side got there first.
    fn claim(&self, to: u8) -> bool {
        self.claim
            .compare_exchange(Self::WAITING, to, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_ids_are_reused_once_free_and_periods_have_a_floor() {
        let timers = PluginTimers::default();
        let first = timers.register(1, 10);
        let second = timers.register(50, 10);
        assert_eq!((first, second), (1000, 1001));
        assert!(timers.unregister(first));
        assert!(!timers.unregister(first));
        assert_eq!(timers.register(20, 10), 1000);
        assert!(timers.due().is_empty(), "none is due before its period");
    }
}
