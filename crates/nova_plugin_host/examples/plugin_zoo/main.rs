//! Checks third-party plugins against Nova's host: every CLAP, VST3 and AU bundle under the
//! given folders is scanned out of process, then each plugin is loaded, its parameters
//! listed, activated, run on an audio thread with noise and notes (output checked finite),
//! its state saved, changed and restored while it runs, its editor opened offscreen and
//! closed, deactivated and dropped. Each plugin runs in a child process (this program with
//! `--check-one`), so a crash or hang is recorded against its step and the run goes on.
//!
//! ```text
//! cargo build -p nova_plugin_host --features vst3 --example plugin_zoo --bin nova-plugin-scanner
//! target/debug/examples/plugin_zoo --scanner target/debug/nova-plugin-scanner \
//!     --out report-dir [--timeout 240] folder...
//! ```
//!
//! Writes `results.json` and `results.md` to the report folder. `tools/plugin-zoo` fetches
//! the plugins and runs this.

#![expect(
    clippy::print_stderr,
    reason = "a command-line example: progress, usage and failures go to the terminal"
)]

#[cfg(target_os = "macos")]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = if args.first().map(String::as_str) == Some("--check-one") {
        child::check_one(&args[1..])
    } else {
        parent::run(&args)
    };
    std::process::exit(code);
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("the plugin zoo opens editors with AppKit, so it runs on macOS only");
}

#[cfg(target_os = "macos")]
mod child;
#[cfg(target_os = "macos")]
mod parent;

#[cfg(target_os = "macos")]
mod shared {

    /// The steps after the scan, in the order a plugin goes through them.
    pub(crate) const STEPS: [&str; 10] = [
        "load",
        "params",
        "activate",
        "process",
        "state",
        "preset",
        "editor",
        "deactivate",
        "drop",
        "exit",
    ];
    pub(crate) const SAMPLE_RATE: f64 = 48_000.0;
    pub(crate) const BLOCK: usize = 512;
    pub(crate) const PROCESS_SECONDS: f64 = 3.0;
}
