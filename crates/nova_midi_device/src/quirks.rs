//! Platform behaviours the MIDI backends work around, one named entry each.
//!
//! Each entry gives the API, the behaviour, the workaround, where the behaviour is
//! documented or was seen, when the entry can go, and the test that pins it. Code that
//! works around a platform goes through an entry here.

use std::time::{Duration, Instant};

/// **WinMM's port list lags a device arriving or leaving** (Windows, WinMM on every
/// version). WinMM has no hot-plug notification, so the watch listens for MIDI device
/// interfaces (`CM_Register_Notification`); the interface is announced before
/// `midiInGetNumDevs` and `midiOutGetNumDevs` count the device, and nothing says when they
/// do. After each announcement the watch therefore lists the ports again at these delays
/// and reports a change only when the list differs; an announcement that arrives
/// meanwhile starts the schedule over.
///
/// Source: Microsoft documents neither the order nor a delay; the schedule is a guess
/// that has not been measured on a Windows machine. Remove with WinMM itself: a Windows
/// MIDI Services backend has notifications of its own. Test:
/// `quirks::tests::winmm_ports_are_listed_again_after_an_announcement_and_a_new_one_starts_over`.
const WINMM_RELIST_AFTER: [Duration; 4] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// When the WinMM watch lists the ports again ([`WINMM_RELIST_AFTER`]).
#[derive(Debug, Default)]
pub(crate) struct WinMmRelisting {
    due: Vec<Instant>,
}

impl WinMmRelisting {
    /// A MIDI device interface arrived or left at `now`.
    pub(crate) fn announced(&mut self, now: Instant) {
        self.due = WINMM_RELIST_AFTER
            .iter()
            .map(|delay| now + *delay)
            .collect();
    }

    /// How long from `now` until the ports are to be listed again; `None` when nothing
    /// was announced since the last listing of a schedule.
    pub(crate) fn next_in(&self, now: Instant) -> Option<Duration> {
        self.due.first().map(|at| at.saturating_duration_since(now))
    }

    /// The listings due by `now` are being made.
    pub(crate) fn listed(&mut self, now: Instant) {
        self.due.retain(|at| *at > now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winmm_ports_are_listed_again_after_an_announcement_and_a_new_one_starts_over() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let mut relisting = WinMmRelisting::default();
        assert_eq!(relisting.next_in(start), None);

        relisting.announced(start);
        let mut now = start;
        let mut listed_at = Vec::new();
        while let Some(wait) = relisting.next_in(now) {
            now += wait;
            relisting.listed(now);
            listed_at.push(now - start);
        }
        assert_eq!(listed_at, [ms(500), ms(1000), ms(2000), ms(4000)]);

        // A second device announced 700 ms after the first: its list may lag as long.
        relisting.announced(start);
        relisting.listed(start + ms(500));
        relisting.announced(start + ms(700));
        assert_eq!(relisting.next_in(start + ms(700)), Some(ms(500)));
    }
}
