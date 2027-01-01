//! Keeps attached floating editors over their racks as the racks' windows move: a timer on
//! the main thread at about the display's rate, running while one is open
//! ([`EditorWindow::Attached`](crate::EditorWindow)).
//!
//! The host's main-thread callbacks come at its own pace, and not during a window drag in
//! every host. The timer fires during one too (in the run loop's common modes on macOS;
//! in the system's move loop, which dispatches thread timers, on Windows), so a drag is
//! followed as it happens, and a move reaches the helper only when the rack's editor area
//! has moved.

use std::sync::{Mutex, Weak};

use super::shared::Shared;
use crate::lock::lock;

/// About one display frame.
const PERIOD_MS: u32 = 16;

/// The racks with an attached floating editor open and shown.
static RACKS: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

/// Follows `rack`'s floating editor, starting the timer with the first.
pub(crate) fn start(rack: &Weak<Shared>) {
    let mut racks = lock(&RACKS);
    racks.retain(|each| each.strong_count() > 0);
    if racks.iter().any(|each| each.ptr_eq(rack)) {
        return;
    }
    racks.push(rack.clone());
    if racks.len() == 1 {
        timer::start();
    }
}

/// Stops following `rack`'s, stopping the timer with the last.
pub(crate) fn stop(rack: &Weak<Shared>) {
    let mut racks = lock(&RACKS);
    racks.retain(|each| !each.ptr_eq(rack) && each.strong_count() > 0);
    if racks.is_empty() {
        timer::stop();
    }
}

fn tick() {
    nova_format_runtime::guard("rack editor follow", (), || {
        // Outside the lock: a rack dropped here stops following through `stop`.
        let racks: Vec<_> = lock(&RACKS).iter().filter_map(Weak::upgrade).collect();
        for rack in racks {
            // A rack busy on its main side (inside a host call) is moved at the next tick.
            rack.with_main(|main, _| main.follow_floating_editor());
        }
    });
}

#[cfg(target_os = "macos")]
mod timer {
    use std::ffi::c_void;

    use nova_format_runtime::MainTimer;

    static TIMER: MainTimer = MainTimer::new("rack");

    pub(super) fn start() {
        TIMER.start(super::PERIOD_MS, fire);
    }

    pub(super) fn stop() {
        TIMER.stop();
    }

    extern "C" fn fire(_timer: *mut c_void, _context: *mut c_void) {
        super::tick();
    }
}

/// A thread timer: the main thread's message loop (which every host runs) fires it.
#[cfg(windows)]
mod timer {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

    static TIMER: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn start() {
        // SAFETY: a thread timer (no window) on the calling thread, the main thread;
        // `fire` is a plain function that lives as long as the module.
        let id = unsafe { SetTimer(std::ptr::null_mut(), 0, super::PERIOD_MS, Some(fire)) };
        if id == 0 {
            log::debug!("rack: no timer to keep the floating editor over the rack");
        }
        TIMER.store(id, Ordering::Release);
    }

    pub(super) fn stop() {
        let id = TIMER.swap(0, Ordering::AcqRel);
        if id != 0 {
            // SAFETY: the ID `start` got, on the same (main) thread.
            unsafe { KillTimer(std::ptr::null_mut(), id) };
        }
    }

    unsafe extern "system" fn fire(_window: HWND, _message: u32, _id: usize, _time: u32) {
        super::tick();
    }
}
