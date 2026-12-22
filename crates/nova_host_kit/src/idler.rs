//! [`Idler`]: a thread that keeps a hosting plugin's main thread turning.
//!
//! A plugin that hosts plugins has main-thread work no host call brings: the child's
//! timers and requests, what the audio thread handed back. CLAP's only way to get the
//! main thread is to ask for a callback, so a thread asks at a steady pace.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// A thread that calls a function over and over, each time after the wait the call before
/// it asked for, until it is [stopped](Self::stop).
#[derive(Debug)]
pub struct Idler {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Idler {
    /// Starts the thread: it waits `first`, calls `tick`, waits what `tick` returned, and
    /// so on. It ends when `tick` returns `None` (what it served is gone). `tick` usually
    /// holds a `Weak` of the plugin's shared state and asks its host for a callback.
    ///
    /// A thread that can't be started is logged, and the plugin runs without one.
    pub fn start(
        first: Duration,
        mut tick: impl FnMut() -> Option<Duration> + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::Builder::new()
            .name("nova-host-idle".into())
            .spawn(move || {
                let mut wait = first;
                loop {
                    std::thread::park_timeout(wait);
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    match tick() {
                        Some(next) => wait = next,
                        None => break,
                    }
                }
            })
            .map_err(|error| log::warn!("no idle thread: {error}"))
            .ok();
        Self { stop, thread }
    }

    /// Ends the thread and waits for it: nothing of it runs after this returns, so the
    /// library it runs in can be unloaded. Call it before the plugin is destroyed.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            if thread.join().is_err() {
                log::error!("the idle thread panicked");
            }
        }
    }
}

impl Drop for Idler {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;
    use std::time::Instant;

    use super::*;

    const STEP: Duration = Duration::from_millis(1);

    fn wait_until(what: impl Fn() -> bool) {
        let started = Instant::now();
        while !what() {
            assert!(started.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(STEP);
        }
    }

    #[test]
    fn it_ticks_until_stopped_and_not_after() {
        let ticks = Arc::new(AtomicU32::new(0));
        let counted = ticks.clone();
        let mut idler = Idler::start(STEP, move || {
            counted.fetch_add(1, Ordering::AcqRel);
            Some(STEP)
        });
        wait_until(|| ticks.load(Ordering::Acquire) >= 3);
        idler.stop();
        let after = ticks.load(Ordering::Acquire);
        std::thread::sleep(STEP * 20);
        assert_eq!(ticks.load(Ordering::Acquire), after);
        // Stopping twice, and dropping after, is nothing.
        idler.stop();
    }

    #[test]
    fn it_ends_when_the_tick_has_nothing_left_to_serve() {
        let ticks = Arc::new(AtomicU32::new(0));
        let counted = ticks.clone();
        let idler = Idler::start(STEP, move || {
            (counted.fetch_add(1, Ordering::AcqRel) < 2).then_some(STEP)
        });
        wait_until(|| ticks.load(Ordering::Acquire) == 3);
        std::thread::sleep(STEP * 20);
        assert_eq!(ticks.load(Ordering::Acquire), 3);
        drop(idler);
    }

    #[test]
    fn a_long_wait_ends_at_once_when_stopped() {
        let mut idler = Idler::start(Duration::from_secs(3600), || Some(STEP));
        let started = Instant::now();
        idler.stop();
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
