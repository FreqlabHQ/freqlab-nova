//! The rack's native views on Linux: two X11 child windows of the host's window, the
//! strip's (which the WebView fills) and, below it, the one the hosted editor embeds in,
//! in process or out (an X11 window can be the child of another process's).
//!
//! libX11 is opened at run time (`x11-dl`), as the editor host's notice opens it, and the
//! views keep a display connection of their own. The host can destroy its window at any
//! time, and the server the views' windows with it; every request is made under the
//! editor host's [`ErrorTrap`], so a request on a window that's gone is counted, not the
//! end of the host.

use std::ffi::{CStr, c_int, c_uint, c_ulong};
use std::ptr;

use nova_gui_host::x11_trap::ErrorTrap;
use nova_plugin_api::HostWindow;
use raw_window_handle::{RawWindowHandle, XlibWindowHandle};
use x11_dl::xlib::{self, Xlib};

use super::gui::CHROME;
use crate::sizing::{self, Size};

/// The strip's colour before its page draws (the host kit UI's `--nhk-bg`), as a 24-bit
/// TrueColor pixel: behind a hosted editor smaller than the area too.
const BACKGROUND: c_ulong = 0x17191d;

/// The native views, in the host's window.
pub(super) struct Views {
    xlib: Xlib,
    display: *mut xlib::Display,
    parent: xlib::Window,
    chrome: xlib::Window,
    holder: xlib::Window,
}

impl Views {
    /// The views, in the host's X11 window; `None` for another kind of parent, without
    /// libX11 or a display, or when the host's window is already gone.
    pub(super) fn new(parent: HostWindow) -> Option<Self> {
        let HostWindow::X11 { window } = parent else {
            return None;
        };
        let parent = window.get() as xlib::Window;
        let xlib = Xlib::open().ok()?;
        // SAFETY: null opens the display `DISPLAY` names, the host's.
        let display = unsafe { (xlib.XOpenDisplay)(ptr::null()) };
        if display.is_null() {
            return None;
        }
        // SAFETY: an open connection, closed on every path below or by `Drop`.
        let (holder, chrome, refused) = unsafe {
            let trap = ErrorTrap::set(&xlib, display);
            let make = || {
                let window = (xlib.XCreateSimpleWindow)(
                    display, parent, 0, 0, 10, 10, 0, BACKGROUND, BACKGROUND,
                );
                (xlib.XMapWindow)(display, window);
                window
            };
            // Made first, so the strip's window, made after, is above it: an open drawer
            // covers the hosted editor.
            let holder = make();
            let chrome = make();
            (xlib.XFlush)(display);
            (holder, chrome, trap.finish())
        };
        if refused || holder == 0 || chrome == 0 {
            // SAFETY: the connection opened above, no longer used.
            unsafe { (xlib.XCloseDisplay)(display) };
            return None;
        }
        Some(Self {
            xlib,
            display,
            parent,
            chrome,
            holder,
        })
    }

    /// Runs `requests` under the error trap and sends them. False when the server refused
    /// any (the host's window is gone).
    fn trapped(&self, requests: impl FnOnce(&Xlib, *mut xlib::Display)) -> bool {
        // SAFETY: the views' own open connection.
        unsafe {
            let trap = ErrorTrap::set(&self.xlib, self.display);
            requests(&self.xlib, self.display);
            (self.xlib.XFlush)(self.display);
            !trap.finish()
        }
    }

    /// The strip's window, which the WebView fills.
    #[allow(
        clippy::unnecessary_cast,
        reason = "an X11 window ID is a C `unsigned long`, 32 bits on some targets"
    )]
    pub(super) fn strip(&self) -> Option<HostWindow> {
        HostWindow::x11(self.chrome as u64)
    }

    /// The window the hosted editor embeds in.
    pub(super) fn holder_handle(&self) -> RawWindowHandle {
        RawWindowHandle::Xlib(XlibWindowHandle::new(self.holder as c_ulong))
    }

    /// Lays the windows out for a window of `window`'s size: the strip on top (the whole
    /// window while `full`), the hosted editor placed in the area below it. An editor
    /// bigger than the area is cut at its edges.
    pub(super) fn layout(&self, window: Size, full: bool, child: Option<Size>) {
        let strip = if full {
            window.height
        } else {
            CHROME.height.min(window.height)
        };
        let area = sizing::area_in(window, CHROME);
        let shown = child.is_some() && !full;
        let child = child.unwrap_or_default();
        let placement = sizing::place(area, child);
        let (chrome, holder) = (self.chrome, self.holder);
        self.trapped(|xlib, display| {
            // SAFETY: the views' connection and windows; X11 sizes are at least 1.
            unsafe {
                (xlib.XMoveResizeWindow)(
                    display,
                    chrome,
                    0,
                    0,
                    window.width.max(1) as c_uint,
                    strip.max(1) as c_uint,
                );
                (xlib.XMoveResizeWindow)(
                    display,
                    holder,
                    placement.x as c_int,
                    (CHROME.height.min(window.height) + placement.y) as c_int,
                    child.width.max(1) as c_uint,
                    child.height.max(1) as c_uint,
                );
                if shown {
                    (xlib.XMapWindow)(display, holder);
                } else {
                    (xlib.XUnmapWindow)(display, holder);
                }
            }
        });
    }

    /// The area's top-left corner on the root window (X11's: y down).
    pub(super) fn area_top_left(&self) -> Option<(f64, f64)> {
        let (mut x, mut y, mut child) = (0, 0, 0);
        let parent = self.parent;
        let mut translated = false;
        let sent = self.trapped(|xlib, display| {
            // SAFETY: the views' connection; the outputs are on the stack.
            unsafe {
                let root = (xlib.XDefaultRootWindow)(display);
                translated = (xlib.XTranslateCoordinates)(
                    display,
                    parent,
                    root,
                    0,
                    CHROME.height as c_int,
                    &mut x,
                    &mut y,
                    &mut child,
                ) != 0;
            }
        });
        (sent && translated).then(|| (f64::from(x), f64::from(y)))
    }

    /// Where a window of `size` goes beside the rack's: right of its area, at the same
    /// height. (A plugin out of process embeds on Linux, so no window of its own needs a
    /// place; kept for the same interface.)
    pub(super) fn beside(&self, size: Size) -> Option<(f64, f64)> {
        let _ = size;
        self.area_top_left()
    }

    /// The default screen's size: X11 gives no work area without a window manager's
    /// hints, and the host's window manager keeps windows on screen.
    pub(super) fn screen(views: Option<&Self>) -> Option<Size> {
        let views = views?;
        // SAFETY: the views' open connection.
        let (width, height) = unsafe {
            let screen = (views.xlib.XDefaultScreen)(views.display);
            (
                (views.xlib.XDisplayWidth)(views.display, screen),
                (views.xlib.XDisplayHeight)(views.display, screen),
            )
        };
        Some(Size::new(width.max(0) as u32, height.max(0) as u32))
    }

    /// The scale the desktop asks for (`Xft.dpi`), as the server had it when the views
    /// connected (each editor opened connects afresh); X11 has no scale per window.
    pub(super) fn scale(&self) -> Option<f64> {
        // SAFETY: the views' open connection; the string is the connection's, read here.
        let resources = unsafe { (self.xlib.XResourceManagerString)(self.display) };
        if resources.is_null() {
            return None;
        }
        // SAFETY: a NUL-terminated string the connection holds while it is open.
        let text = unsafe { CStr::from_ptr(resources) }.to_string_lossy();
        super::scale::xft_scale(&text)
    }

    /// Destroys the windows (the host may have destroyed them with its own already).
    pub(super) fn remove(&self) {
        let (chrome, holder) = (self.chrome, self.holder);
        self.trapped(|xlib, display| {
            // SAFETY: the views' connection and windows.
            unsafe {
                (xlib.XDestroyWindow)(display, chrome);
                (xlib.XDestroyWindow)(display, holder);
            }
        });
    }
}

impl Drop for Views {
    fn drop(&mut self) {
        // SAFETY: the connection `new` opened, used by nothing after this.
        unsafe { (self.xlib.XCloseDisplay)(self.display) };
    }
}
