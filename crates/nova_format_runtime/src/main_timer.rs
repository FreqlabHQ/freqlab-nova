//! A repeating timer on the main run loop (Apple platforms), for the formats that give a
//! plugin no main-thread callback of their own.

use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopCommonModes: *const c_void;
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFAbsoluteTimeGetCurrent() -> f64;
    fn CFRunLoopTimerCreate(
        allocator: *const c_void,
        fire_date: f64,
        interval: f64,
        flags: usize,
        order: isize,
        callout: extern "C" fn(*mut c_void, *mut c_void),
        context: *mut c_void,
    ) -> *mut c_void;
    fn CFRunLoopAddTimer(run_loop: *mut c_void, timer: *mut c_void, mode: *const c_void);
    fn CFRunLoopTimerInvalidate(timer: *mut c_void);
    fn CFRelease(object: *const c_void);
}

/// A repeating timer on the main run loop, in its common modes, so it fires during menu
/// tracking and window resizes too.
pub struct MainTimer {
    /// The backend, for the log.
    format: &'static str,
    timer: AtomicPtr<c_void>,
}

impl std::fmt::Debug for MainTimer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MainTimer")
            .field("format", &self.format)
            .field("timer", &self.timer.load(Ordering::Relaxed))
            .finish()
    }
}

impl MainTimer {
    /// A stopped timer of the backend `format` names in the log ("vst3").
    pub const fn new(format: &'static str) -> Self {
        Self {
            format,
            timer: AtomicPtr::new(std::ptr::null_mut()),
        }
    }

    /// Starts calling `fire` (with the timer and a null context) on the main thread every
    /// `period_ms`, replacing a timer already running. From any thread: a run loop takes
    /// timers from other threads. `fire` is entered from CoreFoundation, so it guards its
    /// own body ([`guard`](crate::guard())).
    pub fn start(&self, period_ms: u32, fire: extern "C" fn(*mut c_void, *mut c_void)) {
        let interval = f64::from(period_ms) / 1000.0;
        // SAFETY: CoreFoundation's timer and run loop calls are thread-safe. The callout
        // takes no context (null is allowed), and the timer created here is owned by
        // `self.timer` until `stop` or a later `start` releases it; invalidating removes
        // it from the run loop before that last reference goes.
        unsafe {
            let timer = CFRunLoopTimerCreate(
                std::ptr::null(),
                CFAbsoluteTimeGetCurrent() + interval,
                interval,
                0,
                0,
                fire,
                std::ptr::null_mut(),
            );
            if timer.is_null() {
                log::warn!(
                    "{}: no main-thread timer; requests wait for host calls",
                    self.format
                );
                return;
            }
            CFRunLoopAddTimer(CFRunLoopGetMain(), timer, kCFRunLoopCommonModes);
            let previous = self.timer.swap(timer, Ordering::AcqRel);
            if !previous.is_null() {
                CFRunLoopTimerInvalidate(previous);
                CFRelease(previous);
            }
        }
    }

    /// Stops the timer, if it runs. `fire` is not entered again once this has returned on
    /// the main thread; from another thread a call already under way finishes.
    pub fn stop(&self) {
        let timer = self.timer.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !timer.is_null() {
            // SAFETY: the timer `start` created, owned by `self.timer` until the swap
            // above; invalidating removes it from the run loop before the release.
            unsafe {
                CFRunLoopTimerInvalidate(timer);
                CFRelease(timer);
            }
        }
    }

    #[cfg(test)]
    fn is_running(&self) -> bool {
        !self.timer.load(Ordering::Acquire).is_null()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn never(_timer: *mut c_void, _context: *mut c_void) {}

    #[test]
    fn a_timer_runs_from_start_to_stop_and_restarts() {
        static TIMER: MainTimer = MainTimer::new("test");
        assert!(!TIMER.is_running());
        TIMER.start(1000, never);
        assert!(TIMER.is_running());
        // A second start replaces the first timer rather than leaking it.
        TIMER.start(1000, never);
        assert!(TIMER.is_running());
        TIMER.stop();
        assert!(!TIMER.is_running());
        TIMER.stop();
    }
}
