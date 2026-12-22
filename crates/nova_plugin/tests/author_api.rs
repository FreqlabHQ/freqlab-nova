//! The plugin author's debugging tools end to end: `nova_log!` and friends reach the log
//! file without allocating at the call, `nova_dbg!` passes values through,
//! `nova_debug_assert!` logs and counts instead of panicking, `permit_alloc` lifts the
//! audio-thread allocation check, and `SpscRing` carries values between threads.

use std::sync::Arc;
use std::time::{Duration, Instant};

use nova_plugin::testing::{assert_no_alloc, debug_assert_failures};
use nova_plugin::{
    SpscRing, nova_dbg, nova_debug_assert, nova_debug_assert_eq, nova_debug_assert_failure,
    nova_debug_assert_ne, nova_error, nova_log, nova_trace, nova_warn, permit_alloc,
};

#[global_allocator]
static ALLOC: nova_alloc_check::CheckingAllocator = nova_alloc_check::CheckingAllocator;

/// The log goes to a file in a fresh temporary folder, as a plugin's does while an
/// instance is alive. One test owns it: the logger is process-wide.
#[expect(
    clippy::expect_used,
    reason = "a test helper: the temporary folder is the test's precondition"
)]
fn log_to_a_file() -> (std::path::PathBuf, nova_log::StandaloneLogRuntime) {
    let dir = std::env::temp_dir().join(format!(
        "nova-author-api-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos())
    ));
    std::fs::create_dir_all(&dir).expect("a temporary folder");
    let file = dir.join("plugin.log");
    let path: &'static str = Box::leak(
        file.to_str()
            .expect("a UTF-8 temporary path")
            .to_owned()
            .into_boxed_str(),
    );
    let mut config = nova_log::LogConfig::new("author-api", None);
    config.output = nova_log::LogOutput::File(path);
    let config: &'static nova_log::LogConfig = Box::leak(Box::new(config));
    (file, nova_log::configure_standalone(config))
}

/// The log file's text once it holds `needle` (the writer drains on its own thread).
fn log_containing(file: &std::path::Path, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let _ = nova_log::flush_pending_logs_blocking();
        let text = std::fs::read_to_string(file).unwrap_or_default();
        if text.contains(needle) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "{needle:?} never reached the log:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn logs_and_debug_assertions_reach_the_log_file_without_allocating() {
    let (file, _runtime) = log_to_a_file();
    let failures = debug_assert_failures();
    let gain = 0.5_f32;

    // Everything an audio thread may call: none of it allocates.
    let (doubled, pair) = assert_no_alloc(|| {
        nova_log!("block of {} samples", 256);
        nova_warn!("gain is {gain}");
        nova_error!("lost {} events", 3);
        nova_trace!("only with RUST_LOG=trace");
        let doubled = nova_dbg!(gain * 2.0);
        let pair = nova_dbg!(1 + 1, "two");
        nova_debug_assert!(gain > 0.0);
        nova_debug_assert!(gain > 1.0);
        nova_debug_assert!(gain > 2.0, "gain was {gain}");
        nova_debug_assert_eq!(1 + 1, 2);
        nova_debug_assert_eq!(1 + 1, 3);
        nova_debug_assert_ne!(gain, 0.25);
        nova_debug_assert_ne!(gain, 0.5);
        nova_debug_assert_failure!("voice {} was never started", 7);
        (doubled, pair)
    });
    assert_eq!(doubled, 1.0);
    assert_eq!(pair, (2, "two"));

    // Debug builds count the five failures and carry on; release builds skip the checks.
    let failed = debug_assert_failures() - failures;
    assert_eq!(failed, if cfg!(debug_assertions) { 5 } else { 0 });

    nova_log!("the last line");
    let text = log_containing(&file, "the last line");
    for expected in ["block of 256 samples", "gain is 0.5", "lost 3 events"] {
        assert!(text.contains(expected), "{expected:?} is missing:\n{text}");
    }
    let line = |needle: &str| {
        text.lines()
            .find(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} is missing:\n{text}"))
    };
    assert!(
        line("gain is 0.5").contains("WARN"),
        "{}",
        line("gain is 0.5")
    );
    assert!(line("lost 3 events").contains("ERROR"));
    assert!(
        line("block of 256").contains("author_api"),
        "names its module"
    );
    // Trace is below the default level.
    assert!(!text.contains("only with RUST_LOG=trace"));
    if cfg!(debug_assertions) {
        assert!(text.contains("gain * 2.0 = 1.0"), "{text}");
        assert!(line("gain * 2.0 = 1.0").contains("author_api.rs:"));
        assert!(text.contains("debug assertion failed at"));
        assert!(text.contains("gain > 1.0"));
        assert!(text.contains("gain > 2.0: gain was 0.5"));
        assert!(text.contains("1 + 1 == 3 (left: 2, right: 3)"));
        assert!(text.contains("gain != 0.5 (both: 0.5)"));
        assert!(text.contains("voice 7 was never started"));
        assert!(!text.contains("gain > 0.0"), "a true condition is silent");
    }
}

#[test]
fn a_filtered_out_message_evaluates_nothing() {
    // Trace is off by default (and before a log is configured nothing is written at all),
    // so the argument must not run.
    let mut evaluated = false;
    nova_trace!("{}", {
        evaluated = true;
        1
    });
    assert!(!evaluated);
}

#[test]
fn permit_alloc_lifts_the_audio_thread_check() {
    let grown = assert_no_alloc(|| permit_alloc(|| vec![0.0_f32; 64]));
    assert_eq!(grown.len(), 64);
}

#[test]
fn a_ring_carries_values_between_threads_without_allocating() {
    let ring = Arc::new(SpscRing::<u32>::new(8));
    let producer = {
        let ring = Arc::clone(&ring);
        std::thread::spawn(move || {
            for value in 0..1000 {
                while !ring.push(value) {
                    std::thread::yield_now();
                }
            }
        })
    };
    let mut next = 0;
    while next < 1000 {
        match assert_no_alloc(|| ring.pop()) {
            Some(value) => {
                assert_eq!(value, next);
                next += 1;
            }
            None => std::thread::yield_now(),
        }
    }
    producer.join().expect("the producer finishes");
    assert!(ring.is_empty());
    // A full queue refuses the push instead of blocking or growing.
    assert!((0..8).all(|value| ring.push(value)));
    assert!(!ring.push(8));
}
