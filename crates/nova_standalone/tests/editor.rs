//! The plugin's editor in the app's window: a size the user drags the window to that the
//! editor refuses leaves the editor at its own size, and the window snaps back to it; a
//! move to a screen of another scale reaches it.

#[cfg(any(target_os = "macos", windows))]
use std::ptr::NonNull;
use std::sync::atomic::Ordering;

use nova_format_runtime::testing::{FakeEditor, FaultEntry};
use nova_plugin_api::{GuiSize, HostWindow};
use nova_standalone::app::{App, StandaloneConfig};
use nova_standalone::options::LaunchOptions;

/// A window handle for the fake editor, which never reads it.
fn parent() -> Option<HostWindow> {
    #[cfg(target_os = "macos")]
    return HostWindow::cocoa(NonNull::<u8>::dangling().as_ptr().cast());
    #[cfg(windows)]
    return HostWindow::win32(NonNull::<u8>::dangling().as_ptr().cast());
    #[cfg(not(any(target_os = "macos", windows)))]
    HostWindow::x11(1)
}

#[test]
fn a_size_the_editor_refuses_snaps_the_window_back_to_the_editors_size() {
    let settings =
        std::env::temp_dir().join(format!("nova-standalone-editor-{}", std::process::id()));
    // SAFETY: this is the only test in its binary and it has started no thread yet, so
    // nothing reads the environment while it is written.
    unsafe { std::env::set_var("NOVA_STANDALONE_SETTINGS_DIR", &settings) };

    let (entry, faults) = FaultEntry::leak();
    faults.has_editor.store(true, Ordering::Relaxed);
    faults.editor.resizable.store(true, Ordering::Relaxed);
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
    .expect("the test plugin starts");
    let parent = parent().expect("a non-null handle");
    assert_eq!(app.open_editor(parent), Some(FakeEditor::SIZE));

    let dragged = GuiSize {
        width: 800,
        height: 600,
    };
    faults.editor.fail_set_size.store(true, Ordering::Relaxed);
    assert_eq!(app.editor_resized(dragged), Some(FakeEditor::SIZE));
    faults.editor.fail_set_size.store(false, Ordering::Relaxed);
    assert_eq!(app.editor_resized(dragged), Some(dragged));

    // A move to a screen of another scale reaches the editor, except on macOS, where the
    // system scales it.
    assert_eq!(app.editor_scale_changed(1.5), !cfg!(target_os = "macos"));
    assert!(!app.editor_scale_changed(f64::NAN));

    app.close_editor();
    assert!(!app.editor_scale_changed(1.5), "no editor open");
    app.shutdown();
    let _ = std::fs::remove_dir_all(&settings);
}
