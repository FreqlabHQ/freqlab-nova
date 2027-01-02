//! A repeating tick on the host's main (UI) thread, for formats that give a plugin no
//! main-thread callback of their own (VST3, LV2).
//!
//! - macOS: a [`MainTimer`](crate::MainTimer) on the main run loop.
//! - Windows: a thread timer on the message loop of the thread that starts it, which the
//!   formats' rules make the host's UI thread (every host runs a message loop there).
//! - Elsewhere there is no such thread to borrow: a backend drives its instances itself
//!   (the host's run loop, or a thread of its own), and starting the tick does nothing.
//!
//! A backend keeps one in a static, starts it with its first instance and stops it with
//! its last (through [`InstanceRegistry`](crate::InstanceRegistry), whose lock orders a
//! start before a stop).

/// What a [`MainTick`] calls on each tick, on the main thread. A type per backend, so the
/// tick's entry point from the system is a function of its own with nothing to look up.
pub trait Tick: 'static {
    /// One tick. Entered from the system's timer, so it guards its own body
    /// ([`guard`](crate::guard())).
    fn tick();
}

/// A repeating main-thread tick; see the module.
#[derive(Debug)]
pub struct MainTick {
    /// How often it fires.
    period_ms: u32,
    #[cfg(target_vendor = "apple")]
    timer: crate::MainTimer,
    #[cfg(windows)]
    timer: std::sync::atomic::AtomicUsize,
    #[cfg(windows)]
    format: &'static str,
}

impl MainTick {
    /// A stopped tick of the backend `format` names in the log ("vst3"), every `period_ms`.
    pub const fn new(format: &'static str, period_ms: u32) -> Self {
        #[cfg(not(any(target_vendor = "apple", windows)))]
        let _ = format;
        Self {
            period_ms,
            #[cfg(target_vendor = "apple")]
            timer: crate::MainTimer::new(format),
            #[cfg(windows)]
            timer: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(windows)]
            format,
        }
    }

    /// The period it was made with.
    pub fn period_ms(&self) -> u32 {
        self.period_ms
    }

    /// Starts calling `T::tick` on the main thread, replacing a tick already running.
    pub fn start<T: Tick>(&self) {
        #[cfg(target_vendor = "apple")]
        {
            extern "C" fn fire<T: Tick>(
                _timer: *mut std::ffi::c_void,
                _context: *mut std::ffi::c_void,
            ) {
                T::tick();
            }
            self.timer.start(self.period_ms, fire::<T>);
        }
        #[cfg(windows)]
        {
            use std::sync::atomic::Ordering;

            use windows_sys::Win32::Foundation::HWND;
            use windows_sys::Win32::UI::WindowsAndMessaging::SetTimer;

            unsafe extern "system" fn fire<T: Tick>(_: HWND, _: u32, _: usize, _: u32) {
                T::tick();
            }
            self.stop();
            // SAFETY: a thread timer (no window) on the calling thread; `fire` is a plain
            // function that lives as long as the module.
            let id = unsafe { SetTimer(std::ptr::null_mut(), 0, self.period_ms, Some(fire::<T>)) };
            if id == 0 {
                log::warn!(
                    "{}: no main-thread timer; requests wait for host calls",
                    self.format
                );
            }
            self.timer.store(id, Ordering::Release);
        }
    }

    /// Stops the tick, if it runs.
    pub fn stop(&self) {
        #[cfg(target_vendor = "apple")]
        self.timer.stop();
        #[cfg(windows)]
        {
            use std::sync::atomic::Ordering;

            use windows_sys::Win32::UI::WindowsAndMessaging::KillTimer;

            let id = self.timer.swap(0, Ordering::AcqRel);
            if id != 0 {
                // SAFETY: the ID `start` got; a timer set on another thread is left to that
                // thread's exit, which `KillTimer` reports by failing.
                unsafe { KillTimer(std::ptr::null_mut(), id) };
            }
        }
    }

    /// Whether this platform has a main-thread tick at all.
    pub const fn is_available() -> bool {
        cfg!(any(target_vendor = "apple", windows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Never;

    impl Tick for Never {
        fn tick() {}
    }

    #[test]
    fn a_tick_starts_restarts_and_stops() {
        static TICK: MainTick = MainTick::new("test", 1000);
        TICK.start::<Never>();
        TICK.start::<Never>();
        TICK.stop();
        TICK.stop();
        assert_eq!(TICK.period_ms(), 1000);
    }
}
