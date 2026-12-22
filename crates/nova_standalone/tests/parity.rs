//! The native app against clap-wrapper's standalone for the same plugin: the same flags
//! give the same rate and period, transport and displayed parameter values. Runs when
//! `NOVA_STANDALONE_APP` and `NOVA_STANDALONE_WRAPPER_APP` name the two builds;
//! `NOVA_STANDALONE_REPORT_PARAMS` lists parameters to compare (comma-separated). Also
//! prints how long each took to report.
//!
//! The wrapper's app keeps its settings in its own folder
//! (`~/Library/Application Support/clap-wrapper-standalone/<plugin id>` on macOS), which
//! this test doesn't redirect.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod support;

use support::{Launch, app_from_env, temporary_dir};

/// The lines both apps must print alike: everything but the block count (each counts the
/// blocks it ran by the time it reports).
fn comparable(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| {
            line.starts_with("transport:")
                || line.starts_with("parameter ")
                || line.contains("blocks processed")
        })
        .map(|line| match line.split_once(" blocks processed") {
            Some((_, rest)) => format!("blocks processed{rest}"),
            None => line.to_string(),
        })
        .collect()
}

#[test]
fn native_and_wrapper_apps_process_and_report_alike() {
    let (Some(native), Some(wrapper)) = (
        app_from_env("NOVA_STANDALONE_APP"),
        app_from_env("NOVA_STANDALONE_WRAPPER_APP"),
    ) else {
        return;
    };
    let params = std::env::var("NOVA_STANDALONE_REPORT_PARAMS").unwrap_or_default();
    let mut args = vec![
        "--no-audio",
        "--sample-rate",
        "48000",
        "--period-size",
        "256",
        "--tempo",
        "128",
        "--timesig",
        "6/8",
    ];
    for param in params.split(',').filter(|param| !param.is_empty()) {
        args.extend(["--report-param", param]);
    }
    if !args.contains(&"--report-param") {
        args.extend(["--report-param", "Nova parity probe"]);
    }
    let settings = temporary_dir("parity");
    let native_report = Launch::new(&native, &settings).args(&args).report();
    let wrapper_report = Launch::new(&wrapper, &settings).args(&args).report();
    eprintln!(
        "time to report: native {:?}, wrapper {:?}",
        native_report.time_to_report, wrapper_report.time_to_report
    );
    let native_lines = comparable(&native_report.text);
    assert!(
        !native_lines.is_empty(),
        "the native app reported nothing:\n{}",
        native_report.text
    );
    assert_eq!(native_lines, comparable(&wrapper_report.text));
    std::fs::remove_dir_all(&settings).ok();
}
