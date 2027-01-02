//! The rack's editor in a host's window: the window follows the hosted editor in process
//! (and out of process on Linux, where the editor embeds), on every platform with a
//! window system.

use super::*;

pub(crate) fn the_window_follows_the_hosted_editor(plugins: &Plugins) {
    use nova_plugin_host::GuiApi;

    approve(
        plugins,
        &[&plugins.sized],
        &[
            "clap:com.freqlab.test.fixed-editor",
            "clap:com.freqlab.test.resizing-editor",
        ],
    );
    // The fixtures as "installed" plugins.
    let mut list = KnownPluginList::load(&plugins.data.join("plugins.json")).unwrap();
    list.add(describe(&plugins.sized, "com.freqlab.test.fixed-editor"));
    list.add(describe(&plugins.sized, "com.freqlab.test.resizing-editor"));
    list.save(&plugins.data.join("plugins.json")).unwrap();

    let Some((parent, _host)) = host_window::open() else {
        println!("SKIP: the rack's window (no window system to open a host window in)");
        return;
    };

    let fixed = identity(&plugins.sized, "com.freqlab.test.fixed-editor");
    let resizing = identity(&plugins.sized, "com.freqlab.test.resizing-editor");
    let mut rack = rack(plugins, FX);
    rack.load_state(&snapshot(fixed, Isolation::InProcess, Vec::new()))
        .unwrap();
    rack.create_gui(GuiApi::native(), false).unwrap();
    rack.set_gui_parent(parent).unwrap();
    let _ = rack.show_gui();
    let wanted = |requests: &[HostRequest]| {
        requests.iter().rev().find_map(|r| match r {
            HostRequest::GuiResize { width, height } => Some((*width, *height)),
            _ => None,
        })
    };
    let mut last = None;
    poll_until(&mut rack, "the fixed editor's size", |_, requests| {
        last = wanted(requests).or(last);
        last == Some((420, 336))
    });
    assert_eq!(
        rack.gui_size(),
        Some((420, 336)),
        "the strip (36) plus 400 x 300, at least the strip's width"
    );

    // A swap to a smaller, resizable editor: the window follows.
    rack.load_state(&snapshot(resizing, Isolation::InProcess, Vec::new()))
        .unwrap();
    poll_until(&mut rack, "the resizing editor's size", |_, requests| {
        last = wanted(requests).or(last);
        last == Some((420, 236))
    });
    assert_eq!(param_names(&rack)[1], "1: Zoom");

    // The editor zooms itself (macro 1 drives its Zoom): the rack asks for the new size.
    let macro_1 = rack.params()[1].id;
    rack.set_param(macro_1, 1.0).unwrap();
    poll_until(&mut rack, "the zoomed editor's size", |_, requests| {
        last = wanted(requests).or(last);
        last == Some((600, 486))
    });

    // The DAW forces a size: the rack accepts any (the editor follows, or is centred).
    assert_eq!(rack.adjust_gui_size(1000, 800), Some((1000, 800)));
    rack.set_gui_size(1000, 800).unwrap();
    pump(0.1);
    assert_eq!(rack.gui_size(), Some((1000, 800)));
    assert_eq!(
        rack.adjust_gui_size(10, 10),
        Some((360, 240)),
        "the rack's minimum"
    );
    // Linux: out of process the editor embeds too (an X11 window can be another process's
    // child), and the window follows it as it does in process.
    #[cfg(target_os = "linux")]
    {
        rack.set_gui_size(420, 236).unwrap();
        last = None;
        rack.load_state(&snapshot(
            identity(&plugins.sized, "com.freqlab.test.fixed-editor"),
            Isolation::OutOfProcess,
            Vec::new(),
        ))
        .unwrap();
        poll_until(
            &mut rack,
            "the out-of-process editor's size",
            |_, requests| {
                last = wanted(requests).or(last);
                last == Some((420, 336))
            },
        );
        println!("ok: out of process, the editor embeds in the rack's window");
    }
    rack.destroy_gui();
    approve(plugins, &[], &[]);
    println!("ok: the rack's window follows the hosted editor");
}

/// An in-process editor floats in a window of the host's when asked (a choice of view, not
/// of isolation): placed, asked where it is, resized as it asks, and closed.
pub(crate) fn an_in_process_editor_floats_by_choice(plugins: &Plugins) {
    use nova_host_kit::plugin::{EditorState, LoadOptions, LoadedPlugin};

    let description = describe(&plugins.sized, "com.freqlab.test.fixed-editor");
    let options = LoadOptions {
        isolation: Isolation::InProcess,
        ..LoadOptions::default()
    };
    let mut plugin = LoadedPlugin::load(&description, &options).unwrap();
    assert!(
        plugin.can_float_editor(),
        "every platform with a window system"
    );
    let size = match plugin.open_floating_editor("Fixed editor — rack test") {
        Ok(size) => size,
        Err(error) if cfg!(target_os = "linux") => {
            println!("SKIP: an in-process floating editor (no X11 display: {error})");
            return;
        }
        Err(error) => panic!("the editor floats: {error}"),
    };
    assert_eq!((size.width, size.height), (400, 300));
    assert_eq!(plugin.editor_state(), EditorState::Floating);
    plugin.place_floating_editor(120.0, 140.0, false).unwrap();
    assert!(plugin.floating_editor_position().is_some());
    pump(0.05);
    let closed = |requests: &[HostRequest]| {
        requests
            .iter()
            .any(|request| matches!(request, HostRequest::GuiClosed { .. }))
    };
    assert!(!closed(&plugin.poll()), "open until the user closes it");
    plugin.close_editor();
    assert_eq!(plugin.editor_state(), EditorState::Closed);
    assert!(plugin.floating_editor_position().is_none());
    println!("ok: an in-process editor floats in a window of the host's");
}

/// A host's window for the rack's editor, kept until it is dropped: an offscreen
/// borderless `NSWindow`, a top-level Win32 window, or an X11 window (when a display is
/// there).
mod host_window {
    use raw_window_handle::RawWindowHandle;

    #[cfg(target_os = "macos")]
    pub(super) fn open() -> Option<(RawWindowHandle, impl Drop)> {
        use std::ptr::NonNull;

        use objc2::MainThreadMarker;
        use objc2::rc::Retained;
        use objc2_app_kit::{NSApplication, NSBackingStoreType, NSWindow, NSWindowStyleMask};
        use objc2_foundation::{NSPoint, NSRect, NSSize};
        use raw_window_handle::AppKitWindowHandle;

        struct Window(Retained<NSWindow>);
        impl Drop for Window {
            fn drop(&mut self) {
                self.0.close();
            }
        }

        let mtm = MainThreadMarker::new()?;
        let _app = NSApplication::sharedApplication(mtm);
        let frame = NSRect::new(
            NSPoint::new(-30_000.0, -30_000.0),
            NSSize::new(820.0, 560.0),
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
        // SAFETY: kept alive by the returned guard until it is dropped.
        unsafe { window.setReleasedWhenClosed(false) };
        let view = window.contentView()?;
        let parent = RawWindowHandle::AppKit(AppKitWindowHandle::new(NonNull::from(&*view).cast()));
        Some((parent, Window(window)))
    }

    #[cfg(windows)]
    pub(super) fn open() -> Option<(RawWindowHandle, impl Drop)> {
        use std::num::NonZeroIsize;

        use raw_window_handle::Win32WindowHandle;
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
        };

        struct Window(HWND);
        impl Drop for Window {
            fn drop(&mut self) {
                // SAFETY: the window `open` made.
                unsafe { DestroyWindow(self.0) };
            }
        }

        let class: Vec<u16> = "STATIC".encode_utf16().chain(Some(0)).collect();
        // SAFETY: a top-level window of a system class, never shown.
        let window = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                0,
                0,
                820,
                560,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        let handle = NonZeroIsize::new(window as isize)?;
        Some((
            RawWindowHandle::Win32(Win32WindowHandle::new(handle)),
            Window(window),
        ))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn open() -> Option<(RawWindowHandle, impl Drop)> {
        use raw_window_handle::XlibWindowHandle;
        use x11_dl::xlib::{self, Xlib};

        struct Window {
            xlib: Xlib,
            display: *mut xlib::Display,
            window: xlib::Window,
        }
        impl Drop for Window {
            fn drop(&mut self) {
                // SAFETY: the connection and window `open` made.
                unsafe {
                    (self.xlib.XDestroyWindow)(self.display, self.window);
                    (self.xlib.XCloseDisplay)(self.display);
                }
            }
        }

        let xlib = Xlib::open().ok()?;
        // SAFETY: null opens `DISPLAY`'s; the window is a child of its root, never mapped.
        unsafe {
            let display = (xlib.XOpenDisplay)(std::ptr::null());
            if display.is_null() {
                return None;
            }
            let root = (xlib.XDefaultRootWindow)(display);
            let window = (xlib.XCreateSimpleWindow)(display, root, 0, 0, 820, 560, 0, 0, 0);
            (xlib.XFlush)(display);
            Some((
                RawWindowHandle::Xlib(XlibWindowHandle::new(window)),
                Window {
                    xlib,
                    display,
                    window,
                },
            ))
        }
    }
}
