//! Changes the host can't see, told to it at most a few times a second.
//!
//! Hosts answer `mark_dirty` by saving the plugin's state, and some add an undo point each
//! time (REAPER; Bitwig saves too). An editor drag that edits plugin data marks the state
//! changed on every move: reported one by one, that is dozens of saves a second. The first
//! change goes to the host at once; those that follow within [`MIN_INTERVAL`] are held and
//! told as one, at the next main-thread callback or editor tick after it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

/// The least time between two marks the host hears of.
pub(crate) const MIN_INTERVAL: Duration = Duration::from_millis(250);

/// Whether a mark is waiting, and when the host last heard of one.
#[derive(Default)]
pub(crate) struct DirtyMarks {
    held: AtomicBool,
    last_told: Mutex<Option<Instant>>,
}

impl DirtyMarks {
    /// The state changed at `now`: whether to tell the host now. Otherwise the mark is
    /// held for [`flush`](Self::flush).
    pub(crate) fn mark(&self, now: Instant) -> bool {
        self.held.store(true, Ordering::Release);
        self.flush(now)
    }

    /// Whether a held mark goes to the host now: one is held and the last went at least
    /// [`MIN_INTERVAL`] ago. The mark is no longer held once it goes.
    pub(crate) fn flush(&self, now: Instant) -> bool {
        if !self.held.load(Ordering::Acquire) {
            return false;
        }
        let mut last_told = self.last_told.lock();
        if last_told.is_some_and(|told| now.saturating_duration_since(told) < MIN_INTERVAL) {
            return false;
        }
        *last_told = Some(now);
        self.held.store(false, Ordering::Release);
        true
    }

    /// Whether a mark waits for a later [`flush`](Self::flush).
    pub(crate) fn is_held(&self) -> bool {
        self.held.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_change_is_told_at_once() {
        let marks = DirtyMarks::default();
        assert!(marks.mark(Instant::now()));
        assert!(!marks.is_held());
    }

    #[test]
    fn a_run_of_changes_is_told_once_per_interval() {
        let marks = DirtyMarks::default();
        let start = Instant::now();
        assert!(marks.mark(start));
        // A drag: a change every 10 ms for a second.
        let told = (1..100)
            .filter(|step| marks.mark(start + Duration::from_millis(step * 10)))
            .count();
        assert_eq!(told, 3, "at 250, 500 and 750 ms");
        assert!(marks.is_held(), "the last moves wait");
        assert!(!marks.flush(start + Duration::from_millis(999)));
        assert!(marks.flush(start + Duration::from_millis(1000)));
        assert!(!marks.is_held());
        assert!(
            !marks.flush(start + Duration::from_secs(5)),
            "nothing held, nothing told"
        );
    }

    #[test]
    fn a_change_after_a_quiet_spell_is_told_at_once() {
        let marks = DirtyMarks::default();
        let start = Instant::now();
        assert!(marks.mark(start));
        assert!(marks.mark(start + MIN_INTERVAL));
    }
}
