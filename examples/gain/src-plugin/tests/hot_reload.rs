//! DSP hot reload. Its own test binary: no other Nova Gain instances in the process, and the
//! environment variable it sets reaches only this plugin.

// Hot reload is a debug-build feature.
#![cfg(debug_assertions)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use common::{gain, host, ones, settle};
use nova::plugin::testing::TestEvent;
use nova_gain::nova_generated::param;

/// DSP hot reload: a rebuilt library is loaded, and the next activation builds the DSP
/// from it with the parameter values kept.
#[test]
fn a_rebuilt_library_is_hot_reloaded_at_the_next_activation() {
    let built =
        std::path::Path::new(env!("NOVA_HOT_PROFILE_DIR")).join(if cfg!(target_os = "macos") {
            "libnova_gain.dylib"
        } else if cfg!(windows) {
            "nova_gain.dll"
        } else {
            "libnova_gain.so"
        });
    // `cargo test` builds this test binary but not the plugin's dylib, so build it when
    // it's missing or older than this test (built from older source, its fingerprint
    // wouldn't match).
    let modified = |path: &std::path::Path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
    };
    let test_built = std::env::current_exe().ok().as_deref().and_then(modified);
    if modified(&built).is_none_or(|library| test_built.is_some_and(|test| library < test)) {
        let status = std::process::Command::new(std::env::var("CARGO").unwrap_or("cargo".into()))
            .args(["build", "-p", "nova_gain", "--lib"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .expect("cargo");
        assert!(status.success(), "cargo build -p nova_gain --lib");
    }
    let dir = std::env::temp_dir().join(format!("nova-hot-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let watched = dir.join(built.file_name().unwrap());
    std::fs::copy(&built, &watched).unwrap();
    // SAFETY: set before the first instance starts the watcher.
    unsafe { std::env::set_var("NOVA_HOT_LIBRARY", &watched) };
    let mut host = host(512);
    let before = nova::plugin::testing::hot_reloads();
    // "Rebuild": a new file at the watched path.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::remove_file(&watched).unwrap();
    std::fs::write(&watched, std::fs::read(&built).unwrap()).unwrap();
    let started = std::time::Instant::now();
    while nova::plugin::testing::hot_reloads() == before
        && started.elapsed() < std::time::Duration::from_secs(10)
    {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        nova::plugin::testing::hot_reloads() > before,
        "the watcher loaded the rebuilt library"
    );
    // The host restarts the plugin; the new DSP keeps the parameter value (-60 dB).
    host.process(
        256,
        &ones(256),
        &[TestEvent::param(0, param::GAIN, gain(-60.0))],
        None,
    );
    host.deactivate();
    host.activate(48_000.0, 1, 512);
    let last = settle(&mut host, 4);
    assert!(
        last.abs() < 0.01,
        "reloaded DSP applies the kept gain: {last}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
