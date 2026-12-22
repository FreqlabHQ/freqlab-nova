//! The built app, launched as a user would: a port of clap-wrapper's `standalone_smoke.cpp`,
//! plus settings kept between launches. Runs only when
//! `NOVA_STANDALONE_APP` names an app (an `.app`, an `.exe` or a binary), as
//! `nova build --target standalone --backend standalone=native` makes it:
//!
//! ```sh
//! NOVA_STANDALONE_APP="target/nova-plugins/gain/nova/standalone/release/native/Nova Gain Standalone.app" \
//!     cargo test -p nova_standalone --test smoke -- --nocapture
//! ```
//!
//! Settings go to a temporary folder (`NOVA_STANDALONE_SETTINGS_DIR`), removed afterwards.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod support;

use std::time::Duration;

use support::{Launch, app_from_env, temporary_dir};

/// The flags `standalone_smoke.cpp` launches with.
const SMOKE_FLAGS: [&str; 16] = [
    "--no-audio",
    "--sample-rate",
    "44100",
    "--period-size",
    "128",
    "--tempo",
    "90",
    "--timesig",
    "3/4",
    "--dpi-scale",
    "1.5",
    "--midi-input",
    "Nova Test Port",
    "--report-param",
    "Host Tempo",
    "--stopped",
];

#[test]
fn no_audio_processes_at_the_launch_rate_and_period_with_the_launch_transport() {
    let Some(app) = app_from_env("NOVA_STANDALONE_APP") else {
        return;
    };
    let settings = temporary_dir("smoke");
    let report = Launch::new(&app, &settings).args(&SMOKE_FLAGS).report();
    assert!(
        report
            .text
            .contains("blocks processed at 44100 Hz, 128 frames a block"),
        "--no-audio didn't process at the launch rate and period:\n{}",
        report.text
    );
    assert!(
        report.text.contains("transport: 90 bpm 3/4 stopped"),
        "{}",
        report.text
    );
    // A plugin with a "Host Tempo" output (Nova Latency Probe) shows what it received.
    if !report.text.contains("parameter \"Host Tempo\" not found") {
        assert!(
            report.text.contains("parameter \"Host Tempo\" = 90"),
            "{}",
            report.text
        );
    }
    assert!(report.exited_cleanly, "SIGTERM didn't quit the app cleanly");
    std::fs::remove_dir_all(&settings).ok();
}

#[test]
fn the_transport_and_the_plugin_state_are_kept_between_launches() {
    let Some(app) = app_from_env("NOVA_STANDALONE_APP") else {
        return;
    };
    let settings = temporary_dir("persistence");
    let first = Launch::new(&app, &settings)
        .args(&[
            "--no-audio",
            "--tempo",
            "137",
            "--timesig",
            "7/8",
            "--report-param",
            "x",
        ])
        .report();
    assert!(
        first.text.contains("transport: 137 bpm 7/8 playing"),
        "{}",
        first.text
    );
    assert!(
        settings.join("standalone.json").exists(),
        "no settings saved"
    );
    assert!(settings.join("state.bin").exists(), "no plugin state saved");
    let second = Launch::new(&app, &settings)
        .args(&["--no-audio", "--report-param", "x"])
        .report();
    assert!(
        second.text.contains("transport: 137 bpm 7/8 playing"),
        "{}",
        second.text
    );
    std::fs::remove_dir_all(&settings).ok();
}

#[test]
fn bad_flags_warn_as_the_wrapper_did_and_the_app_still_runs() {
    let Some(app) = app_from_env("NOVA_STANDALONE_APP") else {
        return;
    };
    let settings = temporary_dir("warnings");
    let report = Launch::new(&app, &settings)
        .args(&[
            "--no-audio",
            "--tempo",
            "0",
            "--timesig",
            "5/6",
            "--report-param",
            "x",
        ])
        .report();
    assert!(
        report
            .stderr
            .contains("--tempo: '0' is not a number from 1 to 999"),
        "{}",
        report.stderr
    );
    assert!(
        report
            .stderr
            .contains("--timesig: '5/6' is not a whole number over a power of two"),
        "{}",
        report.stderr
    );
    assert!(report.text.contains("blocks processed"), "{}", report.text);
    std::fs::remove_dir_all(&settings).ok();
}

#[test]
fn list_audio_devices_prints_the_apis_and_quits() {
    let Some(app) = app_from_env("NOVA_STANDALONE_APP") else {
        return;
    };
    let settings = temporary_dir("list");
    let output = Launch::new(&app, &settings)
        .args(&["--list-audio-devices"])
        .run_to_end(Duration::from_secs(20));
    assert!(output.contains("audio api"), "{output}");
    assert!(output.contains("null (No audio device)"), "{output}");
    std::fs::remove_dir_all(&settings).ok();
}
