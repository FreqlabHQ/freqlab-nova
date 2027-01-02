//! A top-level X11 window for an in-process editor to float in (Linux): titled, closable
//! through the window manager (`WM_DELETE_WINDOW`), on a display connection of its own.
//! Every request is made under the editor host's [`ErrorTrap`], so a window the server
//! already destroyed is a counted error, not the end of the host.

use std::cell::Cell;
use std::ffi::{CString, c_int, c_ulong};
use std::ptr;

use nova_gui_host::x11_trap::ErrorTrap;
use nova_plugin_host::HostError;
use raw_window_handle::{RawWindowHandle, XlibWindowHandle};
use x11_dl::xlib::{self, Xlib};

/// A titled window an editor embeds into, shown by [`show`](Self::show).
pub(crate) struct FloatingWindow {
    xlib: Xlib,
    display: *mut xlib::Display,
    window: xlib::Window,
    delete: xlib::Atom,
    closed: Cell<bool>,
}

impl std::fmt::Debug for FloatingWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FloatingWindow")
            .field("window", &self.window)
            .field("closed", &self.closed.get())
            .finish_non_exhaustive()
    }
}

impl FloatingWindow {
    /// A hidden window titled `title`, 400 × 300 until [`show`](Self::show) sizes it.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] without libX11 or a display.
    pub(crate) fn new(title: &str) -> Result<Self, HostError> {
        let xlib =
            Xlib::open().map_err(|_| HostError::Unsupported("floating editors without libX11"))?;
        // SAFETY: null opens the display `DISPLAY` names.
        let display = unsafe { (xlib.XOpenDisplay)(ptr::null()) };
        if display.is_null() {
            return Err(HostError::Unsupported(
                "floating editors without an X11 display",
            ));
        }
        let name = CString::new(title.replace('\0', "")).unwrap_or_default();
        // SAFETY: the connection just opened; the strings outlive the calls.
        let (window, delete) = unsafe {
            let trap = ErrorTrap::set(&xlib, display);
            let root = (xlib.XDefaultRootWindow)(display);
            let window = (xlib.XCreateSimpleWindow)(display, root, 200, 200, 400, 300, 0, 0, 0);
            (xlib.XStoreName)(display, window, name.as_ptr());
            let mut delete = (xlib.XInternAtom)(display, c"WM_DELETE_WINDOW".as_ptr(), xlib::False);
            (xlib.XSetWMProtocols)(display, window, &mut delete, 1);
            (xlib.XSelectInput)(display, window, xlib::StructureNotifyMask);
            let refused = trap.finish();
            if refused || window == 0 {
                (xlib.XCloseDisplay)(display);
                return Err(HostError::Unsupported(
                    "a floating editor window on this display",
                ));
            }
            (window, delete)
        };
        Ok(Self {
            xlib,
            display,
            window,
            delete,
            closed: Cell::new(false),
        })
    }

    /// Runs `requests` under the error trap and sends them.
    fn trapped(&self, requests: impl FnOnce(&Xlib, *mut xlib::Display, xlib::Window)) {
        // SAFETY: the window's own open connection.
        unsafe {
            let trap = ErrorTrap::set(&self.xlib, self.display);
            requests(&self.xlib, self.display, self.window);
            (self.xlib.XFlush)(self.display);
            trap.finish();
        }
    }

    /// The window, as the parent an editor embeds into.
    #[allow(
        clippy::unnecessary_cast,
        reason = "an X11 window ID is a C `unsigned long`, 32 bits on some targets"
    )]
    pub(crate) fn parent(&self) -> RawWindowHandle {
        RawWindowHandle::Xlib(XlibWindowHandle::new(self.window as c_ulong))
    }

    /// Sizes the window to the editor and maps it.
    pub(crate) fn show(&self, width: u32, height: u32) {
        self.trapped(|xlib, display, window| {
            // SAFETY: the connection and window `new` made.
            unsafe {
                (xlib.XResizeWindow)(display, window, width.max(1), height.max(1));
                (xlib.XMapRaised)(display, window);
            }
        });
    }

    /// Follows an editor that asked to be resized.
    pub(crate) fn resize(&self, width: u32, height: u32) {
        self.trapped(|xlib, display, window| {
            // SAFETY: as in `show`.
            unsafe { (xlib.XResizeWindow)(display, window, width.max(1), height.max(1)) };
        });
    }

    /// Puts the window's top-left corner at `x`, `y` (root-window pixels, y down), and
    /// raises it when `focus`.
    pub(crate) fn place(&self, x: f64, y: f64, focus: bool) {
        self.trapped(|xlib, display, window| {
            // SAFETY: as in `show`.
            unsafe {
                (xlib.XMoveWindow)(display, window, x as c_int, y as c_int);
                if focus {
                    (xlib.XRaiseWindow)(display, window);
                }
            }
        });
    }

    /// The window's top-left corner, as [`place`](Self::place) takes it.
    pub(crate) fn top_left(&self) -> (f64, f64) {
        let (mut x, mut y): (c_int, c_int) = (0, 0);
        self.trapped(|xlib, display, window| {
            let mut child: xlib::Window = 0;
            // SAFETY: as in `show`; the out-values are on the stack.
            unsafe {
                let root = (xlib.XDefaultRootWindow)(display);
                (xlib.XTranslateCoordinates)(
                    display, window, root, 0, 0, &mut x, &mut y, &mut child,
                );
            }
        });
        (f64::from(x), f64::from(y))
    }

    /// Nothing to do: the window manager keeps it above the host's as transient windows
    /// go, and X11 has no level for a window of one process to float over others.
    pub(crate) fn set_floating(&self, _floating: bool) {}

    /// False once the user closed it (the window manager's close, or the window gone):
    /// reads the window's events, which only this connection gets.
    pub(crate) fn is_open(&self) -> bool {
        // SAFETY: the window's own open connection; the event is on the stack.
        unsafe {
            while (self.xlib.XPending)(self.display) > 0 {
                let mut event: xlib::XEvent = std::mem::zeroed();
                (self.xlib.XNextEvent)(self.display, &mut event);
                let closed = match event.get_type() {
                    xlib::ClientMessage => {
                        event.client_message.data.get_long(0) as c_ulong == self.delete as c_ulong
                    }
                    xlib::DestroyNotify => event.destroy_window.window == self.window,
                    _ => false,
                };
                if closed {
                    self.closed.set(true);
                }
            }
        }
        !self.closed.get()
    }

    /// Destroys the window (an editor in it should be destroyed first).
    pub(crate) fn close(self) {
        // `Drop` does it.
        drop(self);
    }
}

impl Drop for FloatingWindow {
    fn drop(&mut self) {
        // One the server destroyed already is a trapped error.
        self.trapped(|xlib, display, window| {
            // SAFETY: the connection and window `new` made, destroyed once.
            unsafe { (xlib.XDestroyWindow)(display, window) };
        });
        // SAFETY: the connection `new` opened, used by nothing after this.
        unsafe { (self.xlib.XCloseDisplay)(self.display) };
    }
}
