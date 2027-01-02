//! Scanning real and deliberately broken CLAP files, in a child process: the host survives
//! a plugin that crashes or hangs, and the plugin list blocks it.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use std::time::Duration;

use nova_plugin_host::{
    Category, CrashInfo, InProcessScanner, KnownPluginList, ScanControl, ScanError, Scanner,
    find_plugins,
};

#[test]
fn the_scanner_child_describes_a_nova_plugin_with_its_ports() {
    let dir = common::scratch("scan-gain");
    let gain = common::gain(&dir);
    let found = common::scanner().scan(&gain).expect("scan Nova Gain");
    assert_eq!(found.len(), 1);
    let plugin = &found[0];
    assert_eq!(plugin.id, "com.freqlab.nova-gain");
    assert_eq!(plugin.name, "Nova Gain");
    assert_eq!(plugin.vendor, "Freqlab");
    assert_eq!(plugin.category(), Category::Effect);
    assert_eq!(plugin.identifier(), "clap:com.freqlab.nova-gain");
    assert!(
        plugin.clap_version.starts_with("1."),
        "{}",
        plugin.clap_version
    );
    assert!(plugin.modified.is_some());
    let ports = plugin.ports.as_ref().expect("the child instantiated it");
    assert_eq!(ports.audio_inputs.first(), Some(&2));
    assert_eq!(ports.audio_outputs.first(), Some(&2));
    assert!(ports.params >= 2, "gain and bypass");
    assert!(ports.has_state);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_plugin_that_crashes_while_scanned_takes_down_only_the_child() {
    let dir = common::scratch("scan-crash");
    let crash = common::bad_plugin(&dir, "crash");
    match common::scanner().scan(&crash) {
        Err(error @ ScanError::Crashed { .. }) => {
            assert!(error.is_fatal());
            if cfg!(unix) {
                assert!(
                    matches!(
                        error,
                        ScanError::Crashed(CrashInfo {
                            signal: Some(6),
                            ..
                        })
                    ),
                    "SIGABRT: {error:?}"
                );
            }
        }
        other => panic!("expected a crash, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_plugin_that_hangs_while_scanned_is_killed_after_the_timeout() {
    let dir = common::scratch("scan-hang");
    let hang = common::bad_plugin(&dir, "hang");
    let started = std::time::Instant::now();
    let result = common::scanner()
        .with_timeout(Duration::from_millis(1500))
        .scan(&hang);
    assert_eq!(result, Err(ScanError::TimedOut { millis: 1500 }));
    assert!(started.elapsed() < Duration::from_secs(10));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn files_that_arent_usable_plugins_fail_with_a_reason() {
    let dir = common::scratch("scan-bad");
    let no_entry = common::bad_plugin(&dir, "no_entry");
    assert_eq!(common::scanner().scan(&no_entry), Err(ScanError::NoEntry));
    let old = common::bad_plugin(&dir, "bad_version");
    assert_eq!(
        common::scanner().scan(&old),
        Err(ScanError::IncompatibleVersion {
            major: 0,
            minor: 9,
            revision: 0
        })
    );
    let empty = common::bad_plugin(&dir, "good");
    assert_eq!(common::scanner().scan(&empty), Ok(Vec::new()));
    let garbage = dir.join("Garbage.clap");
    std::fs::write(&garbage, b"not a library").unwrap();
    let error = common::scanner().scan(&garbage).unwrap_err();
    assert!(
        matches!(
            error,
            ScanError::Load { .. } | ScanError::MissingBinary { .. }
        ),
        "{error:?}"
    );
    assert!(!error.is_fatal());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_folder_scan_lists_the_good_plugins_and_blocks_the_bad_ones() {
    let dir = common::scratch("scan-folder");
    let vendor = dir.join("Vendor");
    std::fs::create_dir_all(&vendor).unwrap();
    let gain = common::gain(&dir);
    let synth = common::synth(&vendor);
    let crash = common::bad_plugin(&dir, "crash");
    let no_entry = common::bad_plugin(&vendor, "no_entry");
    assert_eq!(find_plugins(std::slice::from_ref(&dir)).len(), 4);

    let mut list = KnownPluginList::new();
    let scanner = common::scanner();
    let report = list.scan(&scanner, std::slice::from_ref(&dir), |_, _, _| {});
    assert_eq!(report.scanned.len(), 4);
    let mut found = report.found;
    found.sort();
    assert_eq!(
        found,
        ["clap:com.freqlab.nova-gain", "clap:com.freqlab.nova-synth"]
    );
    assert!(list.find("com.freqlab.nova-synth").unwrap().is_instrument());
    assert_eq!(list.find("com.freqlab.nova-gain").unwrap().path, gain);
    assert_eq!(list.find("com.freqlab.nova-synth").unwrap().path, synth);
    assert!(list.is_blocked(&crash), "crashed the scanner: blocked");
    assert!(!list.is_blocked(&no_entry), "a clean failure isn't blocked");
    assert_eq!(list.failures().len(), 2);

    // Saved and reloaded, nothing needs scanning again.
    let cache = dir.join("plugins.json");
    list.save(&cache).unwrap();
    let mut list = KnownPluginList::load(&cache).unwrap();
    let report = list.scan(&scanner, std::slice::from_ref(&dir), |_, _, _| {});
    assert!(report.scanned.is_empty(), "{report:?}");
    assert_eq!(list.len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_parallel_scan_runs_several_children_and_lists_what_a_serial_one_does() {
    let dir = common::scratch("scan-parallel");
    common::gain(&dir);
    common::synth(&dir);
    common::latency_probe(&dir);
    let crash = common::bad_plugin(&dir, "crash");
    let hang = common::bad_plugin(&dir, "hang");
    common::bad_plugin(&dir, "no_entry");
    let scanner = common::scanner().with_timeout(std::time::Duration::from_secs(4));
    let mut list = KnownPluginList::new();
    let mut calls = Vec::new();
    let started = std::time::Instant::now();
    let report = list.scan_parallel(&scanner, std::slice::from_ref(&dir), 4, |_, done, total| {
        calls.push((done, total))
    });
    let elapsed = started.elapsed();
    assert_eq!(report.scanned.len(), 6);
    assert_eq!(calls.len(), 6);
    assert_eq!(calls.last(), Some(&(6, 6)));
    let mut found = report.found.clone();
    found.sort();
    assert_eq!(
        found,
        [
            "clap:com.freqlab.nova-gain",
            "clap:com.freqlab.nova-latency-probe",
            "clap:com.freqlab.nova-synth"
        ]
    );
    assert_eq!(report.failed.len(), 3);
    assert!(list.is_blocked(&crash) && list.is_blocked(&hang));
    // The others finished while the hanging child waited out its timeout.
    assert!(elapsed < std::time::Duration::from_secs(8), "{elapsed:?}");
    // Nothing left to scan the second time.
    let report = list.scan_parallel(&scanner, std::slice::from_ref(&dir), 4, |_, _, _| {});
    assert!(report.scanned.is_empty(), "{report:?}");
    assert_eq!(report.skipped.len(), 6);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Scans `dir` with `control`, calling `act` once `file` is being scanned. The scan's time
/// limit is a minute, so a scan that ends sooner was ended by `act`.
fn scan_and_act_while_scanning(
    dir: &std::path::Path,
    file: &std::path::Path,
    control: &ScanControl,
    act: impl FnOnce() + Send,
) -> (KnownPluginList, Duration) {
    let scanner = common::scanner().with_timeout(Duration::from_secs(60));
    let mut list = KnownPluginList::new();
    let started = std::time::Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let name = file.file_name();
            while !control
                .scanning()
                .iter()
                .any(|(path, _)| path.file_name() == name)
            {
                assert!(
                    started.elapsed() < Duration::from_secs(20),
                    "the file was never scanned"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            act();
        });
        list.scan_parallel_with(&scanner, &[dir.to_path_buf()], 2, control, |_, _, _| {});
    });
    (list, started.elapsed())
}

#[test]
fn a_plugin_skipped_while_it_hangs_is_killed_at_once_and_blocked() {
    let dir = common::scratch("scan-skip");
    let hang = common::bad_plugin(&dir, "hang");
    let control = ScanControl::new();
    let (list, elapsed) =
        scan_and_act_while_scanning(&dir, &hang, &control, || control.skip(&hang));
    assert!(elapsed < Duration::from_secs(20), "{elapsed:?}");
    assert!(list.is_blocked(&hang));
    assert_eq!(
        list.failures().get(&hang).map(|failure| &failure.error),
        Some(&ScanError::Skipped)
    );
    assert!(control.scanning().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_stopped_scan_gives_up_the_files_it_was_scanning_without_blocking_them() {
    let dir = common::scratch("scan-stop");
    let hang = common::bad_plugin(&dir, "hang");
    let control = ScanControl::new();
    let (list, elapsed) = scan_and_act_while_scanning(&dir, &hang, &control, || control.stop());
    assert!(elapsed < Duration::from_secs(20), "{elapsed:?}");
    assert!(!list.is_blocked(&hang));
    assert!(list.failures().get(&hang).is_none());
    assert!(list.needs_scan(&hang), "scanned again next time");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_in_process_scan_with_a_pedal_leaves_no_pedal_behind() {
    let dir = common::scratch("scan-pedal");
    let gain = common::gain(&dir);
    let pedal = dir.join("scanning.txt");
    let scanner = InProcessScanner::new()
        .instantiating()
        .with_dead_mans_pedal(pedal.clone());
    let found = scanner.scan(&gain).unwrap();
    assert_eq!(found[0].id, "com.freqlab.nova-gain");
    assert!(found[0].ports.is_some());
    assert!(!pedal.exists());
    let _ = std::fs::remove_dir_all(&dir);
}
