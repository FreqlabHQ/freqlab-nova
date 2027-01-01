//! Keeps attached floating editors over their racks as the racks' windows move: a timer on
//! the main run loop at about the display's rate, running while one is open
//! ([`EditorWindow::Attached`](crate::EditorWindow)).
//!
//! The host's main-thread callbacks come at its own pace, and not during a window drag in
//! every host. The timer fires in the run loop's common modes, so a drag is followed as it
//! happens, and a move reaches the helper only when the rack's editor area has moved.

use std::ffi::c_void;
use std::sync::{Mutex, Weak};

use nova_format_runtime::MainTimer;

use super::shared::Shared;
use crate::lock::lock;

/// About one display frame.
const PERIOD_MS: u32 = 16;

static TIMER: MainTimer = MainTimer::new("rack");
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
        TIMER.start(PERIOD_MS, fire);
    }
}

/// Stops following `rack`'s, stopping the timer with the last.
pub(crate) fn stop(rack: &Weak<Shared>) {
    let mut racks = lock(&RACKS);
    racks.retain(|each| !each.ptr_eq(rack) && each.strong_count() > 0);
    if racks.is_empty() {
        TIMER.stop();
    }
}

extern "C" fn fire(_timer: *mut c_void, _context: *mut c_void) {
    nova_format_runtime::guard("rack editor follow", (), || {
        // Outside the lock: a rack dropped here stops following through `stop`.
        let racks: Vec<_> = lock(&RACKS).iter().filter_map(Weak::upgrade).collect();
        for rack in racks {
            // A rack busy on its main side (inside a host call) is moved at the next tick.
            rack.with_main(|main, _| main.follow_floating_editor());
        }
    });
}
