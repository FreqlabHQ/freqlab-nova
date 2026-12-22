//! What both backends' main-thread ticks share: the work that ends every tick, and the
//! wait before a parameter flush stands in for a render.

use std::sync::atomic::Ordering;

use super::{Announce, Engine};

/// The main-thread tick's period.
pub const TICK_MS: u32 = 10;
/// Ticks without a render before a flush stands in for one, at least.
const MIN_TICKS_BEFORE_FLUSH: u32 = 5;

impl<R> Engine<R> {
    /// The plugin's main-thread callback, when it asked for one. `[main-thread]`
    pub fn serve_callback(&self) {
        if self.requests.callback.swap(false, Ordering::AcqRel) {
            self.with_core(|core| core.on_main_thread());
        }
    }

    /// What ends every tick: the parameter flush when one is due, a warning for edits the
    /// queue dropped, and the plugin's timers. `can_render` is false while the host can't
    /// render the unit, when a flush doesn't wait for a render. `[main-thread]`
    pub fn finish_tick(&self, can_render: bool, announce: &impl Announce) {
        if self.flush_due(can_render) {
            self.flush_idle(announce);
        }
        self.report_dropped_edits();
        self.fire_timers();
    }

    /// Whether a flush stands in for a render now: the host asked for one and no render
    /// has come for a few blocks, or `can_render` is false. `[main-thread]`
    pub fn flush_due(&self, can_render: bool) -> bool {
        let waited = self
            .flush_clock
            .lock()
            .tick(self.rendered.swap(false, Ordering::AcqRel));
        (waited || !can_render) && self.requests.flush.swap(false, Ordering::AcqRel)
    }

    fn report_dropped_edits(&self) {
        let dropped = self.dropped_edits.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            log::warn!(
                "{}: {dropped} parameter edits from the plugin were dropped: the host isn't \
                 reading them fast enough",
                self.label
            );
        }
    }

    fn fire_timers(&self) {
        let Some(timers) = self.caps.timer_support.as_ref() else {
            return;
        };
        for id in self.timers.due() {
            timers.on_timer(id);
        }
    }
}

/// Counts ticks since the last render. AU hosts stop rendering for minutes on a silent
/// track, and the plugin's edits and the host's parameter values then only move through a
/// flush; it waits until no render has come for three blocks, so a host rendering large
/// blocks keeps its values' offsets.
#[derive(Default)]
pub(super) struct FlushClock {
    ticks_since_render: u32,
    /// Ticks without a render before a flush runs, from the block length at activation.
    ticks_before_flush: u32,
}

impl FlushClock {
    /// The wait for blocks of `frames` at `rate`.
    pub(super) fn set_wait(&mut self, frames: u32, rate: f64) {
        let block_ms = 1000.0 * f64::from(frames) / rate.max(1.0);
        self.ticks_before_flush = (3.0 * block_ms / f64::from(TICK_MS)).ceil() as u32;
    }

    /// One tick; `rendered` says a render ran since the last. True once the wait is over.
    pub(super) fn tick(&mut self, rendered: bool) -> bool {
        let wait = self.ticks_before_flush.max(MIN_TICKS_BEFORE_FLUSH);
        if rendered {
            self.ticks_since_render = 0;
        } else if self.ticks_since_render < wait {
            self.ticks_since_render += 1;
        }
        self.ticks_since_render >= wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flush_waits_three_blocks_without_a_render() {
        let mut clock = FlushClock::default();
        // 4800 frames at 48 kHz are 100 ms: three blocks are 30 ticks.
        clock.set_wait(4800, 48_000.0);
        for _ in 0..29 {
            assert!(!clock.tick(false));
        }
        assert!(clock.tick(false));
        assert!(!clock.tick(true), "a render starts the wait again");
    }

    #[test]
    fn short_blocks_still_wait_a_few_ticks() {
        let mut clock = FlushClock::default();
        clock.set_wait(32, 48_000.0);
        for _ in 0..MIN_TICKS_BEFORE_FLUSH - 1 {
            assert!(!clock.tick(false));
        }
        assert!(clock.tick(false));
    }
}
