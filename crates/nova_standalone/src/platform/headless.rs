//! No window: the plugin runs with its audio and MIDI until SIGINT or SIGTERM (Ctrl+C), its
//! settings from the command line and the saved file. Linux, where Nova's editors don't
//! run in the plugin's process.
//!
//! On Linux the host drives the plugin's run loop: the timers and file descriptors the
//! plugin registers are served here between ticks.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use crate::app::App;

/// How often [`App::tick`] runs.
const TICK: Duration = Duration::from_millis(10);

pub(crate) fn run(mut app: App) -> ExitCode {
    super::install_quit_signals();
    app.start();
    let mut next_tick = Instant::now();
    while !super::quit_requested() {
        let now = Instant::now();
        if now >= next_tick {
            app.tick();
            next_tick = now + TICK;
        }
        let wait = app.plugin_run_loop(next_tick.saturating_duration_since(Instant::now()));
        if !wait {
            std::thread::sleep(next_tick.saturating_duration_since(Instant::now()));
        }
    }
    app.shutdown();
    ExitCode::SUCCESS
}
