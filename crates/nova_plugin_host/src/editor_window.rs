//! A floating window of the host's own to show a plugin's editor in (macOS).
//!
//! The out-of-process helper puts every editor in one, since an editor can't be embedded in
//! another process's window without private API.

use std::ptr::NonNull;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString};
use raw_window_handle::{AppKitWindowHandle, RawWindowHandle};

use crate::HostError;

/// Set in the environment, editor windows stay offscreen (for tests).
pub const OFFSCREEN_ENV: &str = "NOVA_REMOTE_EDITOR_OFFSCREEN";

/// Gives a process with no Dock icon (the out-of-process helper) windows, still without a
/// Dock icon or menu bar. Never call it inside another application (a plugin in a DAW):
/// it changes the whole process. `[main-thread]`
///
/// # Errors
///
/// [`HostError::WrongThread`] off the main thread.
pub fn become_accessory_app() -> Result<(), HostError> {
    let mtm = MainThreadMarker::new().ok_or(HostError::WrongThread)?;
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    Ok(())
}

/// A titled, closable window whose content view takes a plugin editor.
#[derive(Debug)]
pub struct EditorWindow {
    window: Retained<NSWindow>,
    shown: std::cell::Cell<bool>,
    /// Whether [`OFFSCREEN_ENV`] was set when the window was made.
    offscreen: bool,
}

impl EditorWindow {
    /// A hidden window titled `title`, 400 × 300 points until
    /// [`show`](Self::show) sizes it. `[main-thread]`
    ///
    /// # Errors
    ///
    /// [`HostError::WrongThread`] off the main thread.
    pub fn new(title: &str) -> Result<Self, HostError> {
        let mtm = MainThreadMarker::new().ok_or(HostError::WrongThread)?;
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable;
        let frame = NSRect::new(NSPoint::new(200.0, 200.0), NSSize::new(400.0, 300.0));
        // SAFETY: plain AppKit window creation on the main thread.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: the window is kept alive by `Retained` until `close`.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(title));
        Ok(Self {
            window,
            shown: std::cell::Cell::new(false),
            offscreen: std::env::var_os(OFFSCREEN_ENV).is_some(),
        })
    }

    /// The content view, as the parent an editor embeds into.
    ///
    /// # Panics
    ///
    /// If the window has no content view, which AppKit gives every window `new` makes.
    #[expect(
        clippy::expect_used,
        reason = "a window made by `new` has the content view AppKit gives every window"
    )]
    pub fn parent(&self) -> RawWindowHandle {
        let view = self
            .window
            .contentView()
            .expect("a window has a content view");
        RawWindowHandle::AppKit(AppKitWindowHandle::new(NonNull::from(&*view).cast()))
    }

    /// Sizes the window to the editor and shows it (offscreen under [`OFFSCREEN_ENV`]).
    pub fn show(&self, width: u32, height: u32) {
        self.resize(width, height);
        if self.offscreen {
            // Tests: far off any screen, never ordered front.
            self.window
                .setFrameOrigin(NSPoint::new(-30_000.0, -30_000.0));
            return;
        }
        self.window.center();
        self.window.makeKeyAndOrderFront(None);
        self.shown.set(true);
    }

    /// Follows an editor that asked to be resized.
    pub fn resize(&self, width: u32, height: u32) {
        self.window
            .setContentSize(NSSize::new(f64::from(width), f64::from(height)));
    }

    /// Puts the window's top-left corner at `x`, `y` (AppKit screen points, y up), and
    /// brings it to the front when `focus`.
    pub fn place(&self, x: f64, y: f64, focus: bool) {
        if self.offscreen {
            return;
        }
        self.window.setFrameTopLeftPoint(NSPoint::new(x, y));
        if focus {
            self.window.makeKeyAndOrderFront(None);
            self.window.orderFrontRegardless();
        }
    }

    /// The window's top-left corner (AppKit screen points, y up), as [`place`](Self::place)
    /// takes it.
    pub fn top_left(&self) -> (f64, f64) {
        let frame = self.window.frame();
        (frame.origin.x, frame.origin.y + frame.size.height)
    }

    /// Keeps the window above ordinary windows, as DAWs float their plugin windows.
    pub fn set_floating(&self, floating: bool) {
        self.window.setLevel(if floating {
            objc2_app_kit::NSFloatingWindowLevel
        } else {
            objc2_app_kit::NSNormalWindowLevel
        });
    }

    /// Hides the window while this application isn't the active one, and shows it again
    /// when it is (`hidesOnDeactivate`): a floating editor then doesn't stay above other
    /// applications' windows while the host is in the background.
    pub fn set_hides_on_deactivate(&self, hides: bool) {
        self.window.setHidesOnDeactivate(hides);
    }

    /// Whether [`set_hides_on_deactivate`](Self::set_hides_on_deactivate) is on.
    pub fn hides_on_deactivate(&self) -> bool {
        self.window.hidesOnDeactivate()
    }

    /// False once the user closed it.
    pub fn is_open(&self) -> bool {
        !self.shown.get() || self.window.isVisible()
    }

    /// Closes the window (an editor in it should be destroyed first).
    pub fn close(self) {
        self.window.close();
    }
}

/// Runs pending AppKit work (events, timers, the editor's own run-loop sources), for a
/// process with no run loop of its own running (the helper between requests).
pub fn pump() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    loop {
        let event = app.nextEventMatchingMask_untilDate_inMode_dequeue(
            objc2_app_kit::NSEventMask::Any,
            None,
            // SAFETY: the run-loop mode constant.
            unsafe { objc2_foundation::NSDefaultRunLoopMode },
            true,
        );
        match event {
            Some(event) => app.sendEvent(&event),
            None => break,
        }
    }
    NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.0));
}
