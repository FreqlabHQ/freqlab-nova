//! A plugin that panics while processing, through the whole app: the device keeps
//! running on silence, the processor is not called again, the plugin's fault record says
//! so, and the restart its editor asks for starts audio afresh with a new activation.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use nova_format_runtime::testing::FaultEntry;
use nova_standalone::app::{App, StandaloneConfig};
use nova_standalone::options::LaunchOptions;

/// Ticks the app, as its platform layer does, until `done` or five seconds pass.
fn tick_until(app: &mut App, done: impl Fn(&App) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        app.tick();
        if done(app) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_plugin_that_panics_in_process_is_stopped_and_audio_starts_again_afterwards() {
    let settings =
        std::env::temp_dir().join(format!("nova-standalone-fault-{}", std::process::id()));
    // SAFETY: this is the only test in its binary and it has started no thread yet, so
    // nothing reads the environment while it is written.
    unsafe { std::env::set_var("NOVA_STANDALONE_SETTINGS_DIR", &settings) };

    let (entry, faults) = FaultEntry::leak();
    let mut app = App::new(
        entry,
        StandaloneConfig {
            plugin_id: None,
            audio_input: false,
        },
        LaunchOptions {
            no_audio: true,
            ..LaunchOptions::default()
        },
    )
    .expect("the fault-test plugin starts");
    app.start();
    let blocks = |app: &App| app.shared.blocks.load(Ordering::Relaxed);
    assert!(tick_until(&mut app, |app| blocks(app) > 2), "no audio ran");

    faults.panic_in_process.store(true, Ordering::Relaxed);
    assert!(
        tick_until(&mut app, |app| app.stream_info().is_none()),
        "the stream kept running a plugin that panicked"
    );
    assert_eq!(
        app.audio_error(),
        Some("the plugin failed while processing audio")
    );
    let fault = faults.fault();
    assert!(fault.is_tripped(), "the editor hears of it");
    assert_eq!(
        fault.message().as_deref(),
        Some("fault test: process panicked on request")
    );
    // Not called again: not by the device's later blocks, and not by the app.
    let calls = faults.process_calls();
    std::thread::sleep(Duration::from_millis(50));
    app.tick();
    assert_eq!(faults.process_calls(), calls);
    assert!(app.stream_info().is_none(), "audio restarted by itself");

    // The editor's Reload: the app restarts its audio, which activates a new processor.
    faults.panic_in_process.store(false, Ordering::Relaxed);
    let before = blocks(&app);
    faults.request_restart();
    assert!(
        tick_until(&mut app, |app| blocks(app) > before + 2),
        "{:?}",
        app.audio_error()
    );
    assert_eq!(faults.activations.load(Ordering::Relaxed), 2);
    assert!(!fault.is_tripped(), "the new processor cleared it");
    assert_eq!(app.audio_error(), None);

    app.shutdown();
    let _ = std::fs::remove_dir_all(&settings);
}
