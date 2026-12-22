//! The X11 calls GTK doesn't make for a window inside another program's: keyboard focus,
//! the host's top-level window, and keys handed to the host. They run on GDK's own
//! connection, on GTK's thread.
//!
//! The windows they name are the host's, which can go at any time, and the editor's own,
//! which goes with the host's. A request naming a window that has gone is a protocol
//! error, and GDK ends the program on one it wasn't told to expect ("Unignored errors
//! (when no trap is pushed) will abort the application", `gdk_x11_display_error_trap_push`).
//! So each request here is made inside a GDK error trap ([`X11::ignoring_errors`]).

use std::os::raw::{c_int, c_long, c_uint, c_ulong};

use gtk::prelude::*;
use x11_dl::xlib::{self, Xlib};

pub(crate) type Window = c_ulong;

pub(crate) struct X11 {
    xlib: Xlib,
    gdk: gdkx11::X11Display,
    display: *mut xlib::Display,
}

/// A key press or release as the X server reports one.
pub(crate) struct Key {
    pub(crate) press: bool,
    pub(crate) time: u32,
    pub(crate) state: c_uint,
    pub(crate) keycode: u16,
}

impl X11 {
    /// GDK's X11 connection; `None` when GDK isn't on X11 (a floating editor on Wayland).
    pub(crate) fn new() -> Option<Self> {
        let display = gtk::gdk::Display::default()?;
        let gdk = display.downcast::<gdkx11::X11Display>().ok()?;
        // SAFETY: GDK's display is open for the process's life; its Xlib connection too.
        let display = unsafe { gdkx11::ffi::gdk_x11_display_get_xdisplay(gdk.as_ptr().cast()) }
            as *mut xlib::Display;
        let xlib = Xlib::open().ok()?;
        Some(Self { xlib, gdk, display })
    }

    /// Runs `requests` with their protocol errors ignored, whenever the server reports
    /// them: GDK ignores errors for the requests sent between the push and the pop, so
    /// nothing waits for the server here.
    fn ignoring_errors<R>(&self, requests: impl FnOnce() -> R) -> R {
        self.gdk.error_trap_push();
        let result = requests();
        self.gdk.error_trap_pop_ignored();
        result
    }

    /// The top-level window `window` is inside (the root's child above it); `window`
    /// itself when it has gone.
    pub(crate) fn toplevel_of(&self, window: Window) -> Window {
        self.ignoring_errors(|| self.walk_to_toplevel(window))
    }

    fn walk_to_toplevel(&self, mut window: Window) -> Window {
        loop {
            let mut root: Window = 0;
            let mut parent: Window = 0;
            let mut children: *mut Window = std::ptr::null_mut();
            let mut count: c_uint = 0;
            // SAFETY: an open connection and out-pointers for the server's answer; the
            // children list is freed below. A window that has gone answers 0 (the caller
            // traps the error).
            let ok = unsafe {
                (self.xlib.XQueryTree)(
                    self.display,
                    window,
                    &mut root,
                    &mut parent,
                    &mut children,
                    &mut count,
                )
            };
            if !children.is_null() {
                // SAFETY: allocated by Xlib for this call.
                unsafe { (self.xlib.XFree)(children.cast()) };
            }
            if ok == 0 || parent == 0 || parent == root {
                return window;
            }
            window = parent;
        }
    }

    /// The window with the keyboard focus.
    pub(crate) fn focused(&self) -> Window {
        let mut window: Window = 0;
        let mut revert: c_int = 0;
        // SAFETY: an open connection and out-pointers.
        unsafe { (self.xlib.XGetInputFocus)(self.display, &mut window, &mut revert) };
        window
    }

    /// Gives `window` the keyboard focus, if it is still there and viewable.
    pub(crate) fn focus(&self, window: Window) {
        // SAFETY: an open connection. A window that has gone (BadWindow) or isn't viewable
        // (BadMatch) is refused by the server, which the trap ignores.
        self.ignoring_errors(|| unsafe {
            (self.xlib.XSetInputFocus)(
                self.display,
                window,
                xlib::RevertToParent,
                xlib::CurrentTime,
            );
            (self.xlib.XFlush)(self.display);
        });
    }

    /// Sends a key press or release to `window` as the X server would have; dropped if
    /// the window has gone.
    pub(crate) fn send_key(&self, window: Window, key: &Key) {
        let press = key.press;
        // SAFETY: an open connection; the event is fully initialised below. A window that
        // has gone is a BadWindow the trap ignores.
        self.ignoring_errors(|| unsafe {
            let root = (self.xlib.XDefaultRootWindow)(self.display);
            let mut event: xlib::XEvent = std::mem::zeroed();
            event.key = xlib::XKeyEvent {
                type_: if press {
                    xlib::KeyPress
                } else {
                    xlib::KeyRelease
                },
                serial: 0,
                send_event: xlib::True,
                display: self.display,
                window,
                root,
                subwindow: 0,
                time: c_ulong::from(key.time),
                x: 1,
                y: 1,
                x_root: 1,
                y_root: 1,
                state: key.state,
                keycode: c_uint::from(key.keycode),
                same_screen: xlib::True,
            };
            let mask: c_long = if press {
                xlib::KeyPressMask
            } else {
                xlib::KeyReleaseMask
            };
            (self.xlib.XSendEvent)(self.display, window, xlib::True, mask, &mut event);
            (self.xlib.XFlush)(self.display);
        });
    }

    /// Maps `window` (a GtkPlug waits for an XEmbed embedder to map it; a host that only
    /// gave a window id never will).
    pub(crate) fn map(&self, window: Window) {
        // SAFETY: an open connection and our own window, which the server destroys with
        // the host's: then the trap ignores the BadWindow.
        self.ignoring_errors(|| unsafe {
            (self.xlib.XMapWindow)(self.display, window);
            (self.xlib.XFlush)(self.display);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window id no client has: the top of the id space belongs to no connection.
    const GONE: Window = 0x7fff_fff0;

    // Without the traps GDK ends the test process at the first of these errors.
    #[test]
    fn requests_naming_a_window_that_has_gone_do_not_end_the_helper() {
        if gtk::init().is_err() {
            eprintln!("skipped: no display");
            return;
        }
        let x11 = X11::new().expect("GDK is on X11 here");

        assert_eq!(x11.toplevel_of(GONE), GONE);
        x11.focus(GONE);
        x11.map(GONE);
        for press in [true, false] {
            let key = Key {
                press,
                time: 0,
                state: 0,
                keycode: 38,
            };
            x11.send_key(GONE, &key);
        }
        // A round trip: the server answers everything sent, and the errors arrive.
        x11.focused();
        gtk::gdk::Display::default().unwrap().sync();
    }
}
