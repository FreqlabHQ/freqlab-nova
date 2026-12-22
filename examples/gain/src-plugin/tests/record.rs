//! `nova record` against a debug build. Its own test binary: no other Nova Gain instances
//! in the process, and the environment variable it sets reaches only this plugin.

// Only debug builds answer record requests.
#![cfg(debug_assertions)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use common::{host, ones};
use nova_gain::nova_generated::PLUGIN;

const ID: &str = PLUGIN.id;

/// `nova record`: a debug build claims a request and writes a browser-mode recording
/// while the host keeps processing.
#[test]
fn a_debug_build_answers_a_record_request() {
    let dir = std::env::temp_dir().join(format!("nova-record-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: set before the plugin starts its watcher; other tests only see a different
    // empty directory.
    unsafe { std::env::set_var("NOVA_RECORD_DIR", &dir) };
    let mut host = host(512);
    let out = dir.join("recording.json");
    std::fs::write(
        dir.join(format!("{ID}.request.json")),
        format!(
            r#"{{"out": {:?}, "seconds": 0.5}}"#,
            out.display().to_string()
        ),
    )
    .unwrap();
    let started = std::time::Instant::now();
    while !out.exists() && started.elapsed() < std::time::Duration::from_secs(10) {
        host.process(256, &ones(256), &[], None);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let text = std::fs::read_to_string(&out).expect("recording written");
    let recording: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(recording["format"], "nova-recording");
    assert_eq!(recording["plugin"], ID);
    assert!(
        recording["frames"]
            .as_array()
            .is_some_and(|frames| !frames.is_empty())
    );
    assert!(
        recording["params"]
            .as_array()
            .is_some_and(|params| params.iter().any(|p| p["key"] == "gain"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}
