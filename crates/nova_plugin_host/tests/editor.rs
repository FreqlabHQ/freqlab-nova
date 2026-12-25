//! Editor embedding in an offscreen AppKit window.
//!
//! Nova Gain's editor goes through the CLAP gui extension: created, embedded, sized, shown
//! with its container painted in the editor's background, hidden and destroyed. It is
//! opened and closed 100 times faster than its WebView is built, then in full cycles; it
//! recovers from a killed WebContent process; six editors are open at once. Then come its
//! VST3 build's IPlugView and its AU build's Cocoa view (when `nova build` made them), and
//! a VST3 program change, which the wrapper loads on its main-thread timer.
//!
//! After that, Nova Native Gain's own AppKit editor (`[ui] option = "native"`), its C++
//! twin and Nova Egui Gain's egui editor go through CLAP, VST3 and AU. The egui editor
//! draws, and reads input, only in a window on screen, so it gets one.
//!
//! Runs without libtest's harness so it is on the main thread, as AppKit requires.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    reason = "a test program with its own `main`: a step that fails panics, and each that \
              passes prints its name; what it uses depends on the target"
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

#[cfg(target_os = "macos")]
fn main() {
    use std::ptr::NonNull;

    use nova_plugin_host::{ClapInstance, GuiApi, HostError, HostInfo};
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSBackingStoreType, NSWindow, NSWindowStyleMask};
    use objc2_foundation::{NSDate, NSPoint, NSRect, NSRunLoop, NSSize};
    use raw_window_handle::{AppKitWindowHandle, RawWindowHandle};

    let mtm = MainThreadMarker::new().expect("the test runs on the main thread");
    let _app = NSApplication::sharedApplication(mtm);
    // Far off any screen, never ordered front: nothing appears.
    let frame = NSRect::new(
        NSPoint::new(-30_000.0, -30_000.0),
        NSSize::new(900.0, 700.0),
    );
    // SAFETY: plain AppKit window creation on the main thread.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            frame,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    let view = window.contentView().expect("a content view");
    let pump = |seconds: f64| {
        let until = NSDate::dateWithTimeIntervalSinceNow(seconds);
        NSRunLoop::currentRunLoop().runUntilDate(&until);
    };

    let dir = common::scratch("editor");
    let path = common::gain(&dir);
    let mut gain =
        ClapInstance::load(&path, "com.freqlab.nova-gain", &HostInfo::default()).unwrap();
    assert!(gain.has_gui());
    assert!(
        gain.is_gui_api_supported(GuiApi::Cocoa, false),
        "embedded Cocoa"
    );
    assert!(!gain.is_gui_api_supported(GuiApi::Win32, false));
    assert_eq!(
        gain.preferred_gui_api().map(|(api, _)| api),
        Some(GuiApi::Cocoa)
    );
    assert!(gain.gui_size().is_none(), "no editor yet");
    // A parent needs an editor first.
    let handle = RawWindowHandle::AppKit(AppKitWindowHandle::new(NonNull::from(&*view).cast()));
    assert!(matches!(
        gain.set_gui_parent(handle),
        Err(HostError::InvalidArgument(_))
    ));

    gain.create_gui(GuiApi::Cocoa, false).expect("gui.create");
    assert!(gain.is_gui_created());
    let before = view.subviews().count();
    gain.set_gui_parent(handle).expect("gui.set_parent");
    pump(0.2);
    assert!(
        view.subviews().count() > before,
        "the editor's view is inside the parent"
    );
    let (width, height) = gain.gui_size().expect("gui.get_size");
    assert!(width > 0 && height > 0, "{width} x {height}");
    assert!(
        !gain.set_gui_scale(2.0),
        "Cocoa sizes are logical, so set_scale is refused on macOS"
    );
    assert_eq!(
        gain.gui_size(),
        Some((width, height)),
        "a refused scale leaves the size alone"
    );
    if gain.can_resize_gui() {
        let (w, h) = gain
            .adjust_gui_size(width + 100, height + 50)
            .unwrap_or((width + 100, height + 50));
        gain.set_gui_size(w, h).expect("gui.set_size");
        pump(0.1);
        assert_eq!(gain.gui_size(), Some((w, h)));
    }
    gain.show_gui().expect("gui.show");
    pump(0.2);
    for _ in 0..5 {
        gain.poll();
        pump(0.05);
    }
    // The container around the WKWebView is painted in plugin.toml's `background`, so the
    // area a live resize uncovers before WebKit repaints isn't the host's view (WebKit bug
    // 323132).
    let webview = web_view_in(&view).expect("the editor's WKWebView");
    // SAFETY: AppKit on the main thread.
    let container = unsafe { webview.superview() }.expect("the WKWebView's container");
    assert!(container.wantsLayer(), "the container has a layer");
    // SAFETY: AppKit on the main thread; `layer` is a CALayer, and KVC hands its
    // `backgroundColor` back as an object (nil when unset).
    let painted: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> = unsafe {
        let layer: *mut objc2::runtime::AnyObject = objc2::msg_send![&*container, layer];
        assert!(!layer.is_null(), "the container's layer");
        objc2::msg_send![layer, valueForKey: &*objc2_foundation::NSString::from_str("backgroundColor")]
    };
    assert!(
        painted.is_some(),
        "the container's layer has the editor's background colour"
    );
    // The WKWebView itself is transparent until its page paints (before that it would
    // show WebKit's default page background, white or dark grey), then opaque: at the
    // page's first contentful paint, or a second after it loaded.
    let shown = (0..80).any(|_| {
        gain.poll();
        pump(0.05);
        // SAFETY: NSView's `alphaValue` getter, on the main thread.
        let alpha: f64 = unsafe { objc2::msg_send![&*webview, alphaValue] };
        alpha == 1.0
    });
    assert!(shown, "the WKWebView is shown once its page has painted");
    gain.hide_gui().expect("gui.hide");
    gain.destroy_gui();
    pump(0.2);
    assert!(!gain.is_gui_created());
    assert_eq!(
        view.subviews().count(),
        before,
        "destroying the editor removed its view"
    );
    // A floating editor is created and destroyed too, if the plugin offers one.
    if gain.is_gui_api_supported(GuiApi::Cocoa, true) {
        gain.create_gui(GuiApi::Cocoa, true)
            .expect("floating gui.create");
        gain.destroy_gui();
    }
    println!("test a_clap_editor_embeds_in_an_offscreen_window ... ok");

    // Opening and closing faster than the WebView is created (the editor is torn down
    // before or while it's built), then full cycles that wait for it each time.
    let open = |gain: &mut ClapInstance| {
        gain.create_gui(GuiApi::Cocoa, false).expect("gui.create");
        gain.set_gui_parent(handle).expect("gui.set_parent");
        gain.show_gui().expect("gui.show");
    };
    for _ in 0..100 {
        open(&mut gain);
        pump(0.002);
        gain.hide_gui().expect("gui.hide");
        gain.destroy_gui();
    }
    for cycle in 0..3 {
        open(&mut gain);
        // Past the 500 ms quiet period nova_webview_editor keeps between a teardown and a
        // new WebView.
        pump(0.8);
        assert!(
            view.subviews().count() > before,
            "cycle {cycle}: the reopened editor is inside the parent"
        );
        gain.destroy_gui();
        pump(0.05);
    }
    pump(0.2);
    assert_eq!(
        view.subviews().count(),
        before,
        "no editor view outlived its cycle"
    );
    println!("test an_editor_survives_rapid_and_repeated_open_close ... ok");

    // A WebContent process that ends (crash, memory pressure) is replaced by a reload, so
    // the editor isn't left blank.
    open(&mut gain);
    pump(0.8);
    match web_view_in(&view) {
        Some(web_view) if responds_to(&web_view, objc2::sel!(_webProcessIdentifier)) => {
            let pid = || -> i32 { unsafe { objc2::msg_send![&*web_view, _webProcessIdentifier] } };
            let first = pid();
            assert!(first > 0, "the page has a WebContent process");
            // As a crash would (WebKit doesn't report a termination its client asked for).
            let killed = std::process::Command::new("kill")
                .args(["-KILL", &first.to_string()])
                .status()
                .expect("kill");
            assert!(killed.success(), "killed the WebContent process {first}");
            let mut replaced = 0;
            for _ in 0..60 {
                pump(0.05);
                replaced = pid();
                if replaced > 0 && replaced != first {
                    break;
                }
            }
            assert!(
                replaced > 0 && replaced != first,
                "the page reloaded in a new WebContent process ({first} -> {replaced})"
            );
            println!("test a_killed_web_content_process_reloads_the_editor ... ok");

            // Three reloads a minute, then the native notice: a page can't render without its
            // content process (macOS sandboxed hosts never start one).
            let mut current = replaced;
            for _ in 0..3 {
                let _ = std::process::Command::new("kill")
                    .args(["-KILL", &current.to_string()])
                    .status();
                for _ in 0..60 {
                    pump(0.05);
                    let next = pid();
                    if next > 0 && next != current {
                        current = next;
                        break;
                    }
                }
            }
            let mut button = None;
            for _ in 0..60 {
                pump(0.05);
                button = control_in(&view, c"NSButton");
                if button.is_some() {
                    break;
                }
            }
            let button = button.expect("the notice's Reload Editor button replaced the editor");
            assert!(
                control_in(&view, c"NSTextField").is_some(),
                "the notice explains what happened"
            );
            assert!(web_view_in(&view).is_none(), "the dead WebView is gone");
            // A click, as the button's push-on-push-off type records it.
            let _: () = unsafe { objc2::msg_send![&*button, setState: 1isize] };
            let mut rebuilt = false;
            for _ in 0..60 {
                pump(0.05);
                if web_view_in(&view).is_some() && control_in(&view, c"NSButton").is_none() {
                    rebuilt = true;
                    break;
                }
            }
            assert!(
                rebuilt,
                "Reload Editor built a new WebView in the notice's place"
            );
            println!("test a_content_process_that_keeps_dying_shows_a_native_notice ... ok");
        }
        _ => println!(
            "test a_killed_web_content_process_reloads_the_editor ... skipped (no WKWebView SPI)"
        ),
    }
    gain.destroy_gui();
    pump(0.2);

    // Several editors of one plugin open at once, each with its own WebView.
    let instances: Vec<ClapInstance> = (0..6)
        .map(|_| {
            let mut instance =
                ClapInstance::load(&path, "com.freqlab.nova-gain", &HostInfo::default()).unwrap();
            open(&mut instance);
            instance
        })
        .collect();
    pump(1.0);
    assert!(
        view.subviews().count() >= before + instances.len(),
        "every open editor is inside the parent"
    );
    for mut instance in instances {
        instance.destroy_gui();
    }
    pump(0.2);
    assert_eq!(view.subviews().count(), before, "every editor closed");
    println!("test several_editors_are_open_at_once ... ok");

    drop(gain);
    let _ = std::fs::remove_dir_all(&dir);

    // VST3: Nova Gain's VST3 build, its IPlugView attached to the same window.
    #[cfg(feature = "vst3")]
    if let Some(path) = common::wrapped_bundle("gain", "Nova Gain", "vst3") {
        use nova_plugin_host::vst3::Vst3Instance;
        let mut gain = Vst3Instance::load(&path, None).unwrap();
        assert!(gain.has_gui());
        let before = view.subviews().count();
        let (width, height) = gain.create_gui(handle).expect("IPlugView::attached");
        pump(0.2);
        assert!(width > 0 && height > 0, "{width} x {height}");
        assert!(
            view.subviews().count() > before,
            "the VST3 editor is inside the parent"
        );
        assert_eq!(gain.gui_size(), Some((width, height)));
        if gain.can_resize_gui() {
            gain.set_gui_size(width + 40, height + 20)
                .expect("IPlugView::onSize");
        }
        gain.poll();
        gain.destroy_gui();
        pump(0.2);
        assert_eq!(
            view.subviews().count(),
            before,
            "closing removed the VST3 editor"
        );
        println!("test a_vst3_editor_embeds_in_an_offscreen_window ... ok");

        // A program change loads its preset on the wrapper's main-thread timer, which
        // runs here (the main thread's run loop).
        if let Some(path) = common::wrapped_bundle("synth", "Nova Synth", "vst3") {
            let mut synth = Vst3Instance::load(&path, None).unwrap();
            let mut processor = synth.activate(48_000.0, 256).unwrap();
            synth.select_program(2).unwrap();
            let mut output = vec![vec![0.0_f32; 256]; 4];
            let events_in = nova_graph::EventBuffer::default();
            let mut events_out = nova_graph::EventBuffer::default();
            let mut state = String::new();
            for _ in 0..100 {
                events_out.clear();
                processor.process_block(256, &[], &mut output, (&events_in, &mut events_out), None);
                pump(0.02);
                synth.poll();
                state = String::from_utf8_lossy(&synth.save_state().unwrap()).into_owned();
                if state.contains("03-sub-bass") {
                    break;
                }
            }
            assert!(
                state.contains("03-sub-bass"),
                "the program change loaded Sub Bass: {state}"
            );
            drop(processor);
            println!("test a_vst3_program_change_loads_its_preset ... ok");
        }
    }

    // AU: Nova Gain's AU build, its Cocoa view from kAudioUnitProperty_CocoaUI.
    if let Some(path) = common::wrapped_bundle("gain", "Nova Gain", "component") {
        use nova_plugin_host::au::AuInstance;
        let gain = AuInstance::from_bundle(&path, None).unwrap();
        assert!(gain.has_gui());
        let before = view.subviews().count();
        let editor = gain.create_gui(handle).expect("the AU's Cocoa view");
        pump(0.2);
        let (width, height) = editor.size();
        assert!(width > 0.0 && height > 0.0, "{width} x {height}");
        assert!(
            view.subviews().count() > before,
            "the AU editor is inside the parent"
        );
        drop(editor);
        pump(0.2);
        assert_eq!(
            view.subviews().count(),
            before,
            "dropping removed the AU editor"
        );
        println!("test an_au_editor_embeds_in_an_offscreen_window ... ok");
    }

    let mut on_screen = None;
    for example in &NATIVE_EXAMPLES {
        if example.on_screen {
            let shown = on_screen.get_or_insert_with(|| on_screen_window(mtm));
            let view = shown.contentView().expect("a content view");
            let handle =
                RawWindowHandle::AppKit(AppKitWindowHandle::new(NonNull::from(&*view).cast()));
            native_editor(example, &view, handle, &pump_events);
        } else {
            native_editor(example, &view, handle, &pump);
        }
    }
    if let Some(shown) = on_screen {
        shown.close();
    }
    window.close();
}

/// A borderless window on screen, as a host's plugin window is, with the application
/// launched. A view drawn from the display's frame clock (baseview's `CADisplayLink`) gets
/// frames only there: off screen or never shown, its window stays occluded. Pump it with
/// [`pump_events`].
#[cfg(target_os = "macos")]
fn on_screen_window(mtm: objc2::MainThreadMarker) -> objc2::rc::Retained<objc2_app_kit::NSWindow> {
    use objc2_app_kit::{NSApplication, NSBackingStoreType, NSWindow, NSWindowStyleMask};
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    // Without `finishLaunching`, a window never learns it is visible.
    NSApplication::sharedApplication(mtm).finishLaunching();
    // SAFETY: plain AppKit window creation on the main thread.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            NSRect::new(NSPoint::new(80.0, 80.0), NSSize::new(480.0, 360.0)),
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.orderFrontRegardless();
    pump_events(0.3);
    window
}

/// Runs the main thread's event loop for `seconds`, dispatching AppKit events as a host's
/// event loop does (an on-screen window learns its occlusion state from them).
#[cfg(target_os = "macos")]
fn pump_events(seconds: f64) {
    use objc2_app_kit::{NSApplication, NSEventMask};
    use objc2_foundation::{NSDate, NSDefaultRunLoopMode};

    let mtm = objc2::MainThreadMarker::new().expect("the main thread");
    let app = NSApplication::sharedApplication(mtm);
    let until = NSDate::dateWithTimeIntervalSinceNow(seconds);
    // SAFETY: on the main thread, in the default run loop mode.
    while let Some(event) = unsafe {
        app.nextEventMatchingMask_untilDate_inMode_dequeue(
            NSEventMask::Any,
            Some(&until),
            NSDefaultRunLoopMode,
            true,
        )
    } {
        app.sendEvent(&event);
    }
}

/// An example with a native editor: where its build is and how to recognise its view.
#[cfg(target_os = "macos")]
struct NativeExample {
    /// Builds it as a `.clap` in a folder.
    clap: fn(&std::path::Path) -> std::path::PathBuf,
    project: &'static str,
    name: &'static str,
    id: &'static str,
    /// Its view class's name, up to the binary's address.
    view_class: &'static str,
    /// A double-click glides the gain home from a thread of the editor's own.
    glides: bool,
    /// It draws from the display's frame clock, so only in a window on screen.
    on_screen: bool,
    /// A right-click on the fader asks for the host's menu from the editor's own thread
    /// (`EditorHandle::request_param_menu`).
    param_menu: bool,
    /// It draws with OpenGL, through a hardware-accelerated pixel format.
    opengl: bool,
}

/// Nova Native Gain's editor in Rust, the same editor in C++ through nova_editor.h, and
/// Nova Egui Gain's egui editor through baseview.
#[cfg(target_os = "macos")]
const NATIVE_EXAMPLES: [NativeExample; 3] = [
    NativeExample {
        clap: common::native_gain,
        project: "native-gain",
        name: "Nova Native Gain",
        id: "com.freqlab.nova-native-gain",
        view_class: "NovaNativeGainView_",
        glides: true,
        on_screen: false,
        param_menu: false,
        opengl: false,
    },
    NativeExample {
        clap: common::native_gain_cpp,
        project: "native-gain-cpp",
        name: "Nova Native Gain Cpp",
        id: "com.freqlab.nova-native-gain-cpp",
        view_class: "NovaNativeGainCppView_",
        glides: true,
        on_screen: false,
        param_menu: false,
        opengl: false,
    },
    NativeExample {
        clap: common::egui_gain,
        project: "egui-gain",
        name: "Nova Egui Gain",
        id: "com.freqlab.nova-egui-gain",
        view_class: "BaseviewNSView_",
        glides: false,
        on_screen: true,
        param_menu: true,
        opengl: true,
    },
];

/// A native AppKit editor (`[ui] option = "native"`) through the same controller as the
/// WebView: embedded, sized within plugin.toml's limits, dragged (a gesture the host
/// hears), hidden and shown, opened and closed repeatedly; then its VST3 and AU builds'
/// views, when `nova build` made them.
#[cfg(target_os = "macos")]
fn native_editor(
    example: &NativeExample,
    view: &objc2_app_kit::NSView,
    handle: raw_window_handle::RawWindowHandle,
    pump: &dyn Fn(f64),
) {
    use nova_plugin_host::{ClapInstance, GuiApi, HostInfo};

    println!("{}:", example.name);
    let native_view_in = |view: &objc2_app_kit::NSView| native_view_in(view, example.view_class);
    let dir = common::scratch(&format!("native-editor-{}", example.project));
    let path = (example.clap)(&dir);
    let mut gain = ClapInstance::load(&path, example.id, &HostInfo::default()).unwrap();
    assert!(gain.has_gui());
    assert!(gain.is_gui_api_supported(GuiApi::Cocoa, false));
    assert!(
        !gain.is_gui_api_supported(GuiApi::Cocoa, true),
        "embedded only"
    );
    let before = view.subviews().count();
    gain.create_gui(GuiApi::Cocoa, false).expect("gui.create");
    gain.set_gui_parent(handle).expect("gui.set_parent");
    gain.show_gui().expect("gui.show");
    pump(0.05);
    if example.opengl && !accelerated_opengl() {
        // A virtual machine has no accelerated OpenGL: the editor can't open, and the host
        // hears that it is gone rather than showing an empty window.
        let requests = gain.poll();
        assert!(
            requests.contains(&nova_plugin_host::HostRequest::GuiClosed { destroyed: true }),
            "the failed editor is reported: {requests:?}"
        );
        println!("test a_native_editor_that_cannot_open_is_reported_to_the_host ... ok");
        println!(
            "SKIP: {}'s editor needs accelerated OpenGL, which this machine lacks",
            example.name
        );
        return;
    }
    let editor = native_view_in(view).expect("the native editor's view is inside the parent");
    assert!(
        web_view_in(view).is_none(),
        "no WebView: the plugin draws its own editor"
    );
    assert_eq!(gain.gui_size(), Some((320, 220)), "plugin.toml's size");
    let frame = editor.frame();
    assert_eq!((frame.size.width, frame.size.height), (320.0, 220.0));
    assert!(gain.can_resize_gui());
    assert_eq!(
        gain.adjust_gui_size(5000, 5000),
        Some((960, 660)),
        "plugin.toml's max_size"
    );
    gain.set_gui_size(400, 300).expect("gui.set_size");
    // A baseview window resizes on its next frame, which a loaded machine can delay.
    let mut frame = editor.frame();
    for _ in 0..40 {
        if (frame.size.width, frame.size.height) == (400.0, 300.0) {
            break;
        }
        pump(0.05);
        frame = editor.frame();
    }
    if (frame.size.width, frame.size.height) != (400.0, 300.0) {
        let log = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples")
            .join(example.project)
            .join(format!(".log/{} Latest.log", example.name));
        // SAFETY: reading a view's superview on the main thread.
        let parented = unsafe { editor.superview() }.is_some();
        panic!(
            "the view stayed {:?} after the host's 400x300; host size {:?}; the view is {}in \
             the parent, which holds {}; the plugin's log:\n{}",
            frame.size,
            gain.gui_size(),
            if parented { "" } else { "not " },
            view_classes(view),
            std::fs::read_to_string(&log).unwrap_or_else(|error| format!("{log:?}: {error}")),
        );
    }
    println!("test a_native_editor_embeds_and_resizes ... ok");

    drag_and_glide(example, &mut gain, &editor, pump);
    if example.param_menu {
        param_menu(&mut gain, &editor, pump);
        assert!(
            gain.thread_violations().is_empty(),
            "no host call off its thread: {:?}",
            gain.thread_violations()
        );
    }

    gain.hide_gui().expect("gui.hide");
    gain.show_gui().expect("gui.show");
    gain.destroy_gui();
    pump(0.05);
    assert_eq!(view.subviews().count(), before, "closing removed the view");
    // Native views need no quiet period between closing and reopening.
    for cycle in 0..20 {
        gain.create_gui(GuiApi::Cocoa, false).expect("gui.create");
        gain.set_gui_parent(handle).expect("gui.set_parent");
        gain.show_gui().expect("gui.show");
        pump(0.01);
        assert!(
            native_view_in(view).is_some(),
            "cycle {cycle}: the reopened editor is inside the parent"
        );
        gain.destroy_gui();
        pump(0.01);
    }
    assert_eq!(view.subviews().count(), before, "every editor closed");
    println!("test a_native_editor_reopens_without_a_pause ... ok");
    drop(gain);
    let _ = std::fs::remove_dir_all(&dir);

    #[cfg(feature = "vst3")]
    if let Some(path) = common::wrapped_bundle(example.project, example.name, "vst3") {
        use nova_plugin_host::vst3::Vst3Instance;
        let mut gain = Vst3Instance::load(&path, None).unwrap();
        assert!(gain.has_gui());
        let (width, height) = gain.create_gui(handle).expect("IPlugView::attached");
        pump(0.05);
        assert_eq!((width, height), (320, 220));
        assert!(
            native_view_in(view).is_some(),
            "the VST3 editor is inside the parent"
        );
        gain.set_gui_size(400, 300).expect("IPlugView::onSize");
        pump(0.05);
        let editor = native_view_in(view).unwrap();
        let frame = editor.frame();
        assert_eq!((frame.size.width, frame.size.height), (400.0, 300.0));
        println!("test a_native_vst3_editor_embeds ... ok");
        drag_and_glide(example, &mut gain, &editor, pump);
        if example.param_menu {
            param_menu(&mut gain, &editor, pump);
        }
        gain.destroy_gui();
        pump(0.05);
        assert_eq!(
            view.subviews().count(),
            before,
            "closing removed the VST3 editor"
        );
    }

    if let Some(path) = common::wrapped_bundle(example.project, example.name, "component") {
        use nova_plugin_host::au::AuInstance;
        let gain = AuInstance::from_bundle(&path, None).unwrap();
        assert!(gain.has_gui());
        let editor = gain.create_gui(handle).expect("the AU's Cocoa view");
        pump(0.05);
        assert_eq!(editor.size(), (320.0, 220.0));
        assert!(
            native_view_in(view).is_some(),
            "the AU editor is inside the parent"
        );
        drop(editor);
        pump(0.05);
        assert_eq!(
            view.subviews().count(),
            before,
            "dropping removed the AU editor"
        );
        println!("test a_native_au_editor_embeds ... ok");
    }
}

/// The native editor's view (its class's name starts with `class`) under `view`, depth
/// first.
#[cfg(target_os = "macos")]
fn native_view_in(
    view: &objc2_app_kit::NSView,
    class: &str,
) -> Option<objc2::rc::Retained<objc2_app_kit::NSView>> {
    let children = view.subviews();
    (0..children.count()).find_map(|index| {
        let child = children.objectAtIndex(index);
        let name = objc2::runtime::AnyObject::class(&child)
            .name()
            .to_string_lossy();
        if name.starts_with(class) {
            Some(child)
        } else {
            native_view_in(&child, class)
        }
    })
}

/// Whether this machine can make the hardware-accelerated OpenGL pixel format the OpenGL
/// examples' windows ask for (3.2 core, 24-bit colour, alpha, depth and stencil, double
/// buffered). Virtual machines can't.
#[cfg(target_os = "macos")]
#[allow(
    deprecated,
    reason = "AppKit's OpenGL is deprecated; the examples still use it"
)]
fn accelerated_opengl() -> bool {
    use objc2::AllocAnyThread;
    use objc2_app_kit::{
        NSOpenGLPFAAccelerated, NSOpenGLPFAAlphaSize, NSOpenGLPFAColorSize, NSOpenGLPFADepthSize,
        NSOpenGLPFADoubleBuffer, NSOpenGLPFAOpenGLProfile, NSOpenGLPFAStencilSize,
        NSOpenGLPixelFormat, NSOpenGLProfileVersion3_2Core,
    };

    let mut attributes = [
        NSOpenGLPFAOpenGLProfile,
        NSOpenGLProfileVersion3_2Core,
        NSOpenGLPFAColorSize,
        24,
        NSOpenGLPFAAlphaSize,
        8,
        NSOpenGLPFADepthSize,
        24,
        NSOpenGLPFAStencilSize,
        8,
        NSOpenGLPFAAccelerated,
        NSOpenGLPFADoubleBuffer,
        0,
    ];
    let attributes = std::ptr::NonNull::new(attributes.as_mut_ptr()).expect("an array");
    // SAFETY: a zero-terminated attribute list that outlives the call.
    unsafe { NSOpenGLPixelFormat::initWithAttributes(NSOpenGLPixelFormat::alloc(), attributes) }
        .is_some()
}

/// The classes and frames of the views under `view`, for a failure message.
#[cfg(target_os = "macos")]
fn view_classes(view: &objc2_app_kit::NSView) -> String {
    let children = view.subviews();
    let names: Vec<String> = (0..children.count())
        .map(|index| {
            let child = children.objectAtIndex(index);
            let class = objc2::runtime::AnyObject::class(&child)
                .name()
                .to_string_lossy();
            format!(
                "{class} {:?} [{}]",
                child.frame().size,
                view_classes(&child)
            )
        })
        .collect();
    names.join(", ")
}

/// A drag upwards on the native editor's fader: a gesture around the new gain, which the
/// host hears. Then, for an example that glides, a double-click: the gain glides home from
/// the editor's own thread, as one gesture of several values the host hears.
#[cfg(target_os = "macos")]
fn drag_and_glide(
    example: &NativeExample,
    plugin: &mut dyn nova_plugin_host::HostedPlugin,
    editor: &objc2_app_kit::NSView,
    pump: &dyn Fn(f64),
) {
    use nova_plugin_host::HostRequest;

    let format = format!("{:?}", plugin.format());
    let gain = plugin
        .params()
        .into_iter()
        .find(|param| param.name == "Gain")
        .expect("the gain parameter");
    // The gestures the host heard, and how many values, until one gesture began and ended.
    let heard = |plugin: &mut dyn nova_plugin_host::HostedPlugin| {
        let (mut gestures, mut values) = (Vec::new(), 0);
        for _ in 0..100 {
            pump(0.02);
            for request in plugin.poll() {
                match request {
                    HostRequest::ParamGesture { id, begin } if id == gain.id => {
                        gestures.push(begin);
                    }
                    HostRequest::ParamChanged { id, .. } if id == gain.id => values += 1,
                    _ => {}
                }
            }
            if gestures.len() >= 2 {
                break;
            }
        }
        (gestures, values)
    };

    let before = plugin.param_value(gain.id).unwrap();
    // Window coordinates (bottom left); the view sits at the parent's origin.
    // A frame apart, as a hand moves: a toolkit that reads input once a frame (egui) takes
    // a press and a release in one frame for a click.
    // The pointer arrives first, as a hand's does: a toolkit that takes the position from
    // moves (baseview) places the press there.
    for (event, y) in [
        (5usize, 150.0),
        (1, 150.0),
        (6, 200.0),
        (6, 250.0),
        (2, 250.0),
    ] {
        send_mouse(editor, event, 1, 150.0, y);
        pump(0.03);
    }
    let (gestures, values) = heard(plugin);
    assert_eq!(
        gestures,
        [true, false],
        "{format}: one gesture, begun and ended"
    );
    assert!(values > 0, "{format}: the host heard the new value");
    let dragged = plugin.param_value(gain.id).unwrap();
    assert!(
        dragged > before,
        "{format}: dragging up raised the gain: {before} -> {dragged}"
    );
    println!("test a_native_editor_drag_is_a_host_gesture ({format}) ... ok");

    if !example.glides {
        return;
    }
    send_mouse(editor, 1, 2, 150.0, 250.0);
    send_mouse(editor, 2, 2, 150.0, 250.0);
    let (gestures, values) = heard(plugin);
    assert_eq!(
        gestures,
        [true, false],
        "{format}: the glide is one gesture, from the editor's thread"
    );
    // Values waiting for the host coalesce: VST3 hears them once per idle tick.
    assert!(values > 0, "{format}: the host heard the glide");
    let home = plugin.param_value(gain.id).unwrap();
    assert!(
        (home - gain.default).abs() < 1e-6,
        "{format}: the gain glided home: {home}, default {}",
        gain.default
    );
    println!("test a_native_editor_thread_edit_is_a_host_gesture ({format}) ... ok");
}

/// A right-click on the fader of a 400 by 300 editor: the host is asked for its menu for
/// the gain, at the click in the editor's logical pixels from its top left.
#[cfg(target_os = "macos")]
fn param_menu(
    plugin: &mut dyn nova_plugin_host::HostedPlugin,
    editor: &objc2_app_kit::NSView,
    pump: &dyn Fn(f64),
) {
    use nova_plugin_host::{ContextMenuTarget, HostRequest};

    let format = format!("{:?}", plugin.format());
    let gain = plugin
        .params()
        .into_iter()
        .find(|param| param.name == "Gain")
        .expect("the gain parameter");
    // Window coordinates (bottom left), a frame apart.
    for kind in [5, 3, 4] {
        send_mouse(editor, kind, 1, 150.0, 250.0);
        pump(0.03);
    }
    let mut menus = Vec::new();
    for _ in 0..50 {
        pump(0.02);
        menus.extend(
            plugin
                .poll()
                .into_iter()
                .filter_map(|request| match request {
                    HostRequest::ContextMenu { target, x, y, .. } => Some((target, x, y)),
                    _ => None,
                }),
        );
        if !menus.is_empty() {
            break;
        }
    }
    assert_eq!(
        menus,
        [(ContextMenuTarget::Param(gain.id), 150, 50)],
        "{format}: one menu for the gain, where the click was"
    );
    println!("test a_native_editor_thread_asks_for_the_param_menu ({format}) ... ok");
}

/// Sends `view` a mouse event (`kind`: 5 moved, 1 left down, 6 left dragged, 2 left up, 3
/// right down, 4 right up; `clicks` 2 for a double-click) at `(x, y)` in its window's
/// coordinates.
#[cfg(target_os = "macos")]
fn send_mouse(view: &objc2_app_kit::NSView, kind: usize, clicks: isize, x: f64, y: f64) {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};

    let window_number: isize = view.window().map_or(0, |window| window.windowNumber());
    let class = AnyClass::get(c"NSEvent").expect("NSEvent");
    // SAFETY: NSEvent's documented factory, with nil for the unused context.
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
            clickCount: clicks,
            pressure: 1.0f32
        ]
    };
    let event = event.expect("a mouse event");
    // SAFETY: NSResponder's event methods, on the main thread, with an event.
    unsafe {
        let _: () = match kind {
            5 => msg_send![view, mouseMoved: &*event],
            1 => msg_send![view, mouseDown: &*event],
            6 => msg_send![view, mouseDragged: &*event],
            3 => msg_send![view, rightMouseDown: &*event],
            4 => msg_send![view, rightMouseUp: &*event],
            _ => msg_send![view, mouseUp: &*event],
        };
    }
}

/// The first view of class `class` (or a subclass) directly under `view`.
#[cfg(target_os = "macos")]
fn control_in(
    view: &objc2_app_kit::NSView,
    class: &std::ffi::CStr,
) -> Option<objc2::rc::Retained<objc2_app_kit::NSView>> {
    let class = objc2::runtime::AnyClass::get(class)?;
    let children = view.subviews();
    (0..children.count())
        .map(|index| children.objectAtIndex(index))
        .find(|child| objc2_foundation::NSObjectProtocol::isKindOfClass(&**child, class))
}

/// The first WKWebView under `view`, depth first.
#[cfg(target_os = "macos")]
fn web_view_in(view: &objc2_app_kit::NSView) -> Option<objc2::rc::Retained<objc2_app_kit::NSView>> {
    let class = objc2::runtime::AnyClass::get(c"WKWebView")?;
    let children = view.subviews();
    (0..children.count()).find_map(|index| {
        let child = children.objectAtIndex(index);
        if objc2_foundation::NSObjectProtocol::isKindOfClass(&*child, class) {
            Some(child)
        } else {
            web_view_in(&child)
        }
    })
}

/// Whether `object` answers `selector` (WebKit's testing SPI isn't in every macOS).
#[cfg(target_os = "macos")]
fn responds_to(object: &objc2_app_kit::NSView, selector: objc2::runtime::Sel) -> bool {
    unsafe { objc2::msg_send![object, respondsToSelector: selector] }
}

#[cfg(target_os = "linux")]
#[path = "editor/linux.rs"]
mod linux;

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() {
    println!("editor embedding is tested on macOS and Linux");
}
