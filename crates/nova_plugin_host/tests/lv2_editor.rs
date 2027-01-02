//! Nova's own editors built as LV2 UIs, opened through Nova's LV2 host in a window of the
//! test's: Nova Native Gain's native editor (and, on Linux, Nova Gain's WebView in its
//! helper), in the host's process and out of it.
//!
//! - The UI hands the host its window at once, and the editor goes in it.
//! - Sizes both ways: the host's size reaches the editor, and the window the host resizes
//!   itself takes the editor along.
//! - A scale the host gives later reaches the editor (refused on macOS, where sizes are
//!   points).
//! - A drag in the editor is one gesture the host hears, its value reaches the host's port
//!   and the DSP, and a value the host sets is where the editor's next drag starts (macOS,
//!   where the test can drive the view with events).
//! - With `instance-access` withheld, the editor opens through the plugin's event ports.
//!
//! Runs without libtest's harness so it is on the main thread, as AppKit requires. On Linux
//! it needs an X server (`xvfb-run`).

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
#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "test-only FFI calls, not documented one by one"
)]

mod common;

/// What the macOS and Linux runs share (the editors aren't tested elsewhere).
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod shared {
    pub(crate) use std::path::PathBuf;
    pub(crate) use std::time::{Duration, Instant};

    pub(crate) use nova_graph::{EventBuffer, Node, ProcessContext};
    pub(crate) use nova_plugin_host::{
        FormatInstance, InProcessPlugin, PluginDescription, scan_file,
    };

    use super::common;

    pub(crate) const RATE: f64 = 48_000.0;
    pub(crate) const BLOCK: usize = 256;

    /// Nova Native Gain built as LV2, scanned.
    pub(crate) fn native_gain(dir: &std::path::Path) -> (PathBuf, PluginDescription) {
        let bundle =
            common::lv2_example(dir, "native-gain", "nova_native_gain", "nova-native-gain");
        let description = scan_file(&bundle, false).unwrap().remove(0);
        assert!(
            description.ports.as_ref().unwrap().has_gui,
            "the Turtle lists the UI"
        );
        (bundle, description)
    }

    /// Nova Gain built as LV2: each of its layout variants, as the host scans it, offers the
    /// one UI the bundle describes.
    pub(crate) fn every_variant_has_the_ui(dir: &std::path::Path) {
        let bundle = common::lv2_example(dir, "gain", "nova_gain", "nova-gain");
        let found = scan_file(&bundle, false).unwrap();
        assert!(found.len() > 1, "the layout variants: {found:?}");
        for description in &found {
            assert!(
                description.ports.as_ref().unwrap().has_gui,
                "{} has the UI",
                description.id
            );
        }
        println!("test every_lv2_layout_variant_offers_the_editor ... ok");
    }

    /// Withholds `instance-access` from the UIs the plugin opens from now on.
    pub(crate) fn withhold_instance(plugin: &mut InProcessPlugin) {
        let FormatInstance::Lv2(lv2) = plugin.instance_mut() else {
            panic!("an LV2 plugin")
        };
        lv2.set_editor_instance_access(false);
    }

    /// One block of ones through `node`; its first output channel's last sample.
    pub(crate) fn block(node: &mut dyn Node) -> f32 {
        let inputs = vec![vec![1.0f32; BLOCK]; 2];
        let mut outputs = vec![vec![0.0f32; BLOCK]; 2];
        let events = EventBuffer::default();
        let mut events_out = EventBuffer::default();
        let mut context =
            ProcessContext::new(BLOCK, &inputs, &mut outputs, &events, &mut events_out, None);
        node.process(&mut context);
        outputs[0][BLOCK - 1]
    }

    /// Pumps until `done`, failing after ten seconds.
    pub(crate) fn wait_for(what: &str, pump: &mut dyn FnMut(), done: &mut dyn FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            pump();
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
use shared::*;

#[cfg(target_os = "macos")]
fn main() {
    macos::main();
}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() {
    println!("LV2 editors are tested on macOS and Linux");
}

#[cfg(target_os = "macos")]
mod macos {
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::NSView;

    use nova_plugin_host::HostRequest;

    use super::*;

    /// The gain parameter's ID.
    fn gain_id(plugin: &InProcessPlugin) -> u32 {
        plugin
            .hosted()
            .params()
            .into_iter()
            .find(|param| param.name == "Gain")
            .expect("the gain parameter")
            .id
    }

    pub(super) fn main() {
        let mtm = MainThreadMarker::new().expect("the test runs on the main thread");
        let window = common::offscreen_window(mtm);
        let view = window.contentView().expect("a content view");
        let handle = common::appkit_parent(&view);
        let dir = common::scratch("lv2-editor");
        let (_, description) = native_gain(&dir);
        every_variant_has_the_ui(&dir);

        // In process, given the instance.
        let mut plugin = InProcessPlugin::load(&description, &Default::default()).unwrap();
        assert!(plugin.has_editor());
        let before = view.subviews().count();
        let size = plugin.open_editor(handle).expect("the LV2 UI");
        assert_eq!(size, (320, 220), "plugin.toml's size");
        pump(0.1);
        assert_eq!(
            view.subviews().count(),
            before + 1,
            "the UI's window is in the parent"
        );
        let container = view.subviews().lastObject().unwrap();
        let editor = native_view(&container).expect("the editor is in the UI's window");
        plugin.set_editor_size(400, 300).unwrap();
        settle(&mut plugin, &editor, (400.0, 300.0));
        println!("test an_lv2_editor_opens_in_its_window_and_takes_the_hosts_size ... ok");

        // The host resizes the window itself: the editor follows.
        container.setFrameSize(objc2_foundation::NSSize::new(360.0, 260.0));
        settle(&mut plugin, &editor, (360.0, 260.0));
        plugin.set_editor_size(400, 300).unwrap();
        settle(&mut plugin, &editor, (400.0, 300.0));
        println!("test an_lv2_editor_follows_its_window ... ok");

        assert!(!plugin.set_editor_scale(2.0), "a scale is refused on macOS");
        println!("test an_lv2_editor_refuses_a_scale_on_macos ... ok");

        // A drag: one gesture, its values written back to the host's port.
        let gain = gain_id(&plugin);
        let start = plugin.hosted().param_value(gain).unwrap();
        let (gestures, values) = drag(&mut plugin, &editor, gain);
        assert_eq!(gestures, [true, false], "one gesture, begun and ended");
        assert!(values > 0, "the host heard the values");
        let dragged = plugin.hosted().param_value(gain).unwrap();
        assert!(
            dragged > start,
            "dragging up raised the gain: {start} -> {dragged}"
        );
        println!("test an_lv2_editor_drag_is_a_host_gesture_and_port_write ... ok");

        // The DSP has it: the host's port and the plugin agree.
        let mut node = plugin.hosted_mut().activate(RATE, BLOCK as u32).unwrap();
        let mut level = 0.0;
        for _ in 0..40 {
            level = block(node.as_mut());
        }
        let expected = 10f32.powf(dragged as f32 / 20.0);
        assert!((level - expected).abs() < 1e-3, "{level} != {expected}");
        println!("test an_lv2_editor_edit_reaches_the_dsp ... ok");

        // A host change reaches the editor: its next drag starts from there.
        pump(0.2);
        let container = view.subviews().lastObject().unwrap();
        let editor = native_view(&container).expect("the editor, reopened on the instance");
        plugin.hosted_mut().set_param(gain, -40.0).unwrap();
        for _ in 0..8 {
            block(node.as_mut());
            pump(0.03);
            plugin.hosted_mut().poll();
        }
        drag(&mut plugin, &editor, gain);
        let from_host = plugin.hosted().param_value(gain).unwrap();
        assert!(
            from_host < dragged,
            "the drag started at the host's -40 dB, not at {dragged}: {from_host}"
        );
        println!("test an_lv2_editor_follows_the_hosts_values ... ok");
        plugin.close_editor();
        pump(0.1);
        assert_eq!(
            view.subviews().count(),
            before,
            "closing took the window away"
        );

        // Without the instance: through the plugin's event ports.
        withhold_instance(&mut plugin);
        let size = plugin
            .open_editor(handle)
            .expect("the LV2 UI, given no instance");
        assert!(size.0 > 0 && size.1 > 0);
        let container = view.subviews().lastObject().unwrap();
        let mut run = || {
            block(node.as_mut());
            pump(0.02);
            plugin.hosted_mut().poll();
        };
        wait_for("the bridged editor", &mut run, &mut || {
            native_view(&container).is_some()
        });
        // Its size (the one it last had) comes back for the window and the host.
        let editor = native_view(&container).unwrap();
        wait_for("the bridged editor's size", &mut run, &mut || {
            container.frame().size == editor.frame().size
        });
        drop(run);
        plugin.set_editor_size(360, 260).unwrap();
        let mut run = || {
            block(node.as_mut());
            pump(0.02);
            plugin.hosted_mut().poll();
        };
        wait_for("the bridged editor sized", &mut run, &mut || {
            editor.frame().size.width == 360.0
        });
        drop(run);
        println!("test an_lv2_editor_opens_through_the_ports_without_the_instance ... ok");
        plugin.close_editor();
        for _ in 0..10 {
            block(node.as_mut());
            pump(0.02);
            plugin.hosted_mut().poll();
        }
        assert!(
            native_view(&container).is_none(),
            "the bridged editor closed"
        );
        drop(node);
        drop(plugin);

        // Out of process: in the helper's own window.
        let mut remote = nova_plugin_host::RemotePlugin::load(
            &description,
            &Default::default(),
            nova_plugin_host::RemoteOptions::new(env!("CARGO_BIN_EXE_nova-plugin-scanner")),
        )
        .unwrap();
        assert!(remote.has_gui());
        let size = remote.open_editor("Nova Native Gain").unwrap();
        assert!(
            remote.editor_has_own_window() || size == (320, 220),
            "{size:?}"
        );
        remote.close_editor().unwrap();
        println!("test an_lv2_editor_opens_out_of_process ... ok");
        drop(remote);
        window.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn pump(seconds: f64) {
        common::run_main_loop(seconds);
    }

    /// Pumps until the editor's view is `size`.
    fn settle(plugin: &mut InProcessPlugin, editor: &NSView, size: (f64, f64)) {
        wait_for(
            &format!("the editor at {size:?}"),
            &mut || {
                pump(0.02);
                plugin.hosted_mut().poll();
            },
            &mut || {
                let frame = editor.frame().size;
                (frame.width, frame.height) == size
            },
        );
    }

    /// Nova Native Gain's view under `view`, depth first.
    fn native_view(view: &NSView) -> Option<Retained<NSView>> {
        let children = view.subviews();
        (0..children.count()).find_map(|index| {
            let child = children.objectAtIndex(index);
            let name = objc2::runtime::AnyObject::class(&child)
                .name()
                .to_string_lossy()
                .into_owned();
            if name.starts_with("NovaNativeGainView_") {
                Some(child)
            } else {
                native_view(&child)
            }
        })
    }

    /// Drags the fader up; the gestures the host heard and how many values.
    fn drag(plugin: &mut InProcessPlugin, editor: &NSView, gain: u32) -> (Vec<bool>, usize) {
        // Window coordinates (bottom left): moved, down, dragged twice, up.
        for (kind, y) in [
            (5usize, 150.0),
            (1, 150.0),
            (6, 200.0),
            (6, 250.0),
            (2, 250.0),
        ] {
            send_mouse(editor, kind, 150.0, y);
            pump(0.03);
        }
        let (mut gestures, mut values) = (Vec::new(), 0);
        for _ in 0..100 {
            pump(0.02);
            for request in plugin.hosted_mut().poll() {
                match request {
                    HostRequest::ParamGesture { id, begin } if id == gain => gestures.push(begin),
                    HostRequest::ParamChanged { id, .. } if id == gain => values += 1,
                    _ => {}
                }
            }
            if gestures.len() >= 2 {
                break;
            }
        }
        (gestures, values)
    }

    /// Sends `view` a mouse event (`kind`: 5 moved, 1 left down, 6 left dragged, 2 left up)
    /// at `(x, y)` in its window's coordinates.
    fn send_mouse(view: &NSView, kind: usize, x: f64, y: f64) {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};

        let window_number: isize = view.window().map_or(0, |window| window.windowNumber());
        let class = AnyClass::get(c"NSEvent").expect("NSEvent");
        let event: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                class,
                mouseEventWithType: kind,
                location: objc2_foundation::NSPoint::new(x, y),
                modifierFlags: 0usize,
                timestamp: 0.0f64,
                windowNumber: window_number,
                context: std::ptr::null_mut::<AnyObject>(),
                eventNumber: 0isize,
                clickCount: 1isize,
                pressure: 1.0f32
            ]
        };
        let event = event.expect("a mouse event");
        unsafe {
            let _: () = match kind {
                5 => msg_send![view, mouseMoved: &*event],
                1 => msg_send![view, mouseDown: &*event],
                6 => msg_send![view, mouseDragged: &*event],
                _ => msg_send![view, mouseUp: &*event],
            };
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use raw_window_handle::{RawWindowHandle, XlibWindowHandle};
    use x11::xlib;

    use super::*;

    /// The test's display connection and window.
    struct Screen {
        display: *mut xlib::Display,
        window: xlib::Window,
    }

    impl Screen {
        fn open() -> Self {
            unsafe {
                let display = xlib::XOpenDisplay(std::ptr::null());
                assert!(!display.is_null(), "an X display");
                let root = xlib::XDefaultRootWindow(display);
                let window = xlib::XCreateSimpleWindow(display, root, 0, 0, 900, 700, 0, 0, 0);
                xlib::XMapWindow(display, window);
                xlib::XSync(display, 0);
                Self { display, window }
            }
        }

        fn handle(&self) -> RawWindowHandle {
            RawWindowHandle::Xlib(XlibWindowHandle::new(self.window))
        }

        fn children(&self, window: xlib::Window) -> Vec<xlib::Window> {
            let (mut root, mut parent) = (0, 0);
            let mut children: *mut xlib::Window = std::ptr::null_mut();
            let mut count = 0;
            unsafe {
                xlib::XSync(self.display, 0);
                xlib::XQueryTree(
                    self.display,
                    window,
                    &mut root,
                    &mut parent,
                    &mut children,
                    &mut count,
                );
                if children.is_null() {
                    return Vec::new();
                }
                let list = std::slice::from_raw_parts(children, count as usize).to_vec();
                xlib::XFree(children.cast());
                list
            }
        }

        /// The UI's window: the test window's one child.
        fn container(&self) -> Option<xlib::Window> {
            self.children(self.window).last().copied()
        }

        /// What is inside the UI's window.
        fn inside(&self) -> usize {
            self.container()
                .map_or(0, |container| self.children(container).len())
        }

        fn size(&self, window: xlib::Window) -> (u32, u32) {
            unsafe {
                let mut attributes: xlib::XWindowAttributes = std::mem::zeroed();
                xlib::XSync(self.display, 0);
                xlib::XGetWindowAttributes(self.display, window, &mut attributes);
                (attributes.width as u32, attributes.height as u32)
            }
        }
    }

    impl Drop for Screen {
        fn drop(&mut self) {
            unsafe {
                xlib::XDestroyWindow(self.display, self.window);
                xlib::XCloseDisplay(self.display);
            }
        }
    }

    fn pause() {
        std::thread::sleep(Duration::from_millis(20));
    }

    pub(super) fn main() {
        if std::env::var_os("DISPLAY").is_none() {
            println!("LV2 editors need an X server: run under xvfb-run");
            return;
        }
        let screen = Screen::open();
        let dir = common::scratch("lv2-editor-linux");
        let (_, description) = native_gain(&dir);
        every_variant_has_the_ui(&dir);

        // In process, given the instance.
        let mut plugin = InProcessPlugin::load(&description, &Default::default()).unwrap();
        let size = plugin.open_editor(screen.handle()).expect("the LV2 UI");
        assert_eq!(size, (320, 220), "plugin.toml's size");
        let container = screen
            .container()
            .expect("the UI's window is in the parent");
        let mut poll = || {
            plugin.hosted_mut().poll();
            pause();
        };
        wait_for("the editor in the UI's window", &mut poll, &mut || {
            screen.inside() > 0
        });
        drop(poll);
        plugin.set_editor_size(400, 300).unwrap();
        assert_eq!(screen.size(container), (400, 300));
        let editor = screen.children(container)[0];
        let mut poll = || {
            plugin.hosted_mut().poll();
            pause();
        };
        wait_for("the editor at 400 x 300", &mut poll, &mut || {
            screen.size(editor) == (400, 300)
        });
        drop(poll);
        println!("test an_lv2_editor_opens_in_its_window_and_takes_the_hosts_size ... ok");
        // The host resizes the window itself: the editor follows.
        unsafe {
            xlib::XResizeWindow(screen.display, container, 360, 260);
            xlib::XSync(screen.display, 0);
        }
        let mut poll = || {
            plugin.hosted_mut().poll();
            pause();
        };
        wait_for("the editor at 360 x 260", &mut poll, &mut || {
            screen.size(editor) == (360, 260)
        });
        drop(poll);
        println!("test an_lv2_editor_follows_its_window ... ok");
        assert!(
            plugin.set_editor_scale(2.0),
            "the editor takes a scale on X11"
        );
        println!("test an_lv2_editor_takes_a_scale ... ok");
        plugin.close_editor();
        assert!(screen.container().is_none(), "closing took the window away");

        // Without the instance: through the plugin's event ports.
        let mut node = plugin.hosted_mut().activate(RATE, BLOCK as u32).unwrap();
        withhold_instance(&mut plugin);
        plugin
            .open_editor(screen.handle())
            .expect("the LV2 UI, given no instance");
        let mut run = || {
            block(node.as_mut());
            plugin.hosted_mut().poll();
            pause();
        };
        wait_for("the bridged editor", &mut run, &mut || screen.inside() > 0);
        // Its size (the one it last had) comes back for the window and the host.
        let container = screen.container().unwrap();
        let editor = screen.children(container)[0];
        wait_for("the bridged editor's size", &mut run, &mut || {
            screen.size(container) == screen.size(editor)
        });
        drop(run);
        println!("test an_lv2_editor_opens_through_the_ports_without_the_instance ... ok");
        plugin.close_editor();
        drop(node);
        drop(plugin);

        // Out of process: embedded in the test's window.
        let mut remote = nova_plugin_host::RemotePlugin::load(
            &description,
            &Default::default(),
            nova_plugin_host::RemoteOptions::new(env!("CARGO_BIN_EXE_nova-plugin-scanner")),
        )
        .unwrap();
        let size = remote.embed_editor(screen.window).unwrap();
        assert_eq!(size, (320, 220));
        let mut idle = || pause();
        wait_for(
            "the remote editor in the UI's window",
            &mut idle,
            &mut || screen.inside() > 0,
        );
        assert_eq!(
            remote.set_embedded_editor_size(400, 300).unwrap(),
            (400, 300)
        );
        remote.close_editor().unwrap();
        println!("test an_lv2_editor_opens_out_of_process ... ok");
        drop(remote);

        // Nova Gain's WebView, in its helper, inside the UI's window.
        let helper = common::built_binary("nova_webview_helper", "nova-webview-helper");
        // SAFETY: set before the plugin that reads it is loaded.
        unsafe { std::env::set_var("NOVA_WEBVIEW_HELPER", &helper) };
        let bundle = common::lv2_example(&dir, "gain", "nova_gain", "nova-gain");
        let description = scan_file(&bundle, false).unwrap().remove(0);
        let mut gain = InProcessPlugin::load(&description, &Default::default()).unwrap();
        gain.open_editor(screen.handle())
            .expect("Nova Gain's LV2 UI");
        let mut poll = || {
            gain.hosted_mut().poll();
            pause();
        };
        wait_for("the helper's window in the UI's", &mut poll, &mut || {
            screen.inside() > 0
        });
        drop(poll);
        gain.close_editor();
        println!("test an_lv2_webview_editor_embeds_its_helper ... ok");
        drop(gain);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
