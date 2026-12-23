//! A lifecycle call's wait for another thread, which the log names once it is stuck.

use std::time::{Duration, Instant};

/// How long a lifecycle call waits for another thread before the log says so.
const STUCK_WAIT_WARNING: Duration = Duration::from_secs(1);

/// A lifecycle call's wait for another thread to let something go, by yielding: what it
/// waits for is also taken on the audio thread, which must never find a waiter to wake.
/// A host that never returns from that thread's call holds the wait for good, so it is
/// logged once it has outlasted [`STUCK_WAIT_WARNING`]. `[main-thread]`
pub(crate) struct YieldWait {
    what: &'static str,
    /// When the first retry was made: the clock is read only once there is a wait.
    started: Option<Instant>,
    warned: bool,
}

impl YieldWait {
    pub(crate) fn new(what: &'static str) -> Self {
        Self {
            what,
            started: None,
            warned: false,
        }
    }

    pub(crate) fn again(&mut self) {
        let started = *self.started.get_or_insert_with(Instant::now);
        if !self.warned && started.elapsed() >= STUCK_WAIT_WARNING {
            self.warned = true;
            log::warn!(
                "a lifecycle call is still waiting for {} after {:?}",
                self.what,
                STUCK_WAIT_WARNING
            );
        }
        std::thread::yield_now();
    }
}
