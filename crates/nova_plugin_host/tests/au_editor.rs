//! An Audio Unit's editor sizes, with Apple's own units (they ship with macOS): how the
//! view resizes, the size the host may give it, and a size the view takes by itself
//! reported as a resize request. And a unit saying its state changed (`ClassInfo`).
//!
//! Runs without libtest's harness so it is on the main thread, as AppKit requires.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    reason = "a test program with its own `main`: a step that fails panics, and each that \
              passes prints its name"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

#[cfg(target_os = "macos")]
fn main() {
    use nova_plugin_host::au::{AuDescription, AuInstance};
    use nova_plugin_host::{FormatInstance, HostRequest, InProcessPlugin};
    use objc2::MainThreadMarker;
    use objc2_foundation::NSSize;

    let mtm = MainThreadMarker::new().expect("the test runs on the main thread");
    let window = common::offscreen_window(mtm);
    let view = window.contentView().expect("a content view");
    let handle = common::appkit_parent(&view);

    let delay = AuDescription::new("aufx", "dely", "appl").unwrap();
    let mut plugin = InProcessPlugin::from(FormatInstance::Au(AuInstance::new(delay).unwrap()));
    assert!(plugin.has_editor(), "AUDelay has a Cocoa view");
    let (width, height) = plugin.open_editor(handle).expect("the AU's Cocoa view");
    assert!(width > 0 && height > 0);
    let editor = view.subviews().lastObject().expect("the editor's view");
    // Along a way it doesn't resize, it keeps its size; along one it does, it takes the
    // size asked for.
    let hints = plugin.editor_resize_hints();
    let (asked_width, asked_height) = (width + 100, height + 50);
    let adjusted = plugin.adjust_editor_size(asked_width, asked_height);
    let horizontal = hints.is_some_and(|hints| hints.horizontal);
    let vertical = hints.is_some_and(|hints| hints.vertical);
    assert_eq!(
        adjusted,
        (
            if horizontal { asked_width } else { width },
            if vertical { asked_height } else { height }
        ),
        "{hints:?}"
    );
    println!("test an_au_views_resize_hints_follow_how_it_resizes ... ok");

    // The host's own size isn't reported back to it; one the view takes by itself is.
    plugin.set_editor_size(width + 10, height + 10).unwrap();
    assert!(
        !plugin
            .hosted_mut()
            .poll()
            .iter()
            .any(|request| matches!(request, HostRequest::GuiResize { .. }))
    );
    editor.setFrameSize(NSSize::new(
        f64::from(width) + 30.0,
        f64::from(height) + 20.0,
    ));
    let requests = plugin.hosted_mut().poll();
    assert!(
        requests.contains(&HostRequest::GuiResize {
            width: width + 30,
            height: height + 20
        }),
        "{requests:?}"
    );
    assert!(
        !plugin
            .hosted_mut()
            .poll()
            .iter()
            .any(|request| matches!(request, HostRequest::GuiResize { .. })),
        "once"
    );
    plugin.close_editor();
    assert!(
        plugin.hosted_mut().poll().is_empty(),
        "nothing is watched once it closed"
    );
    println!("test a_size_an_au_view_takes_by_itself_is_a_resize_request ... ok");

    // A floating editor window can hide while the host is in the background.
    let floating = nova_plugin_host::editor_window::EditorWindow::new("Floating").unwrap();
    assert!(!floating.hides_on_deactivate());
    floating.set_hides_on_deactivate(true);
    assert!(floating.hides_on_deactivate());
    floating.close();
    println!("test a_floating_window_hides_while_the_host_is_in_the_background ... ok");
}

#[cfg(not(target_os = "macos"))]
fn main() {}
