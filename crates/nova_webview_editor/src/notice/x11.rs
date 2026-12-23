//! The notice on Linux: a child window of the host's X11 window, drawn with plain Xlib. It
//! has to work when the editor helper (and so GTK and WebKit) can't, and the plugin links
//! no toolkit, so libX11 is opened at run time (`x11-dl`) and the text is drawn with the
//! server's core font. The window has its own display connection; its events (exposure,
//! the button's click) are read whenever the editor polls the notice.
//!
//! The host's window can go at any time (a host may destroy it before it closes the
//! editor), and the server destroys the notice's window with it. Every request after that
//! is a protocol error, and Xlib's default handler for those ends the process, which here
//! is the host. So every request is made under an [`ErrorTrap`].

use std::cell::{Cell, RefCell};
use std::ffi::{c_int, c_uint, c_ulong};
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11_dl::xlib::{self, Xlib};

use super::*;

/// The editor's own background ([`nova_webview::DEFAULT_BACKGROUND`]) and text colours
/// (`fallback_page` uses them too), as 24-bit TrueColor pixels: the default visual on
/// every X server a DAW runs on.
const BACKGROUND: c_ulong = 0x15161c;
const FOREGROUND: c_ulong = 0xd8d9e3;
const BUTTON: c_ulong = 0x2a2c36;

type ErrorHandler = unsafe extern "C" fn(*mut xlib::Display, *mut xlib::XErrorEvent) -> c_int;

/// The connection whose errors the trap takes, the handler it stands in front of, and
/// the errors taken. Xlib has one error handler for the whole process, so the handler
/// finds its trap here.
static TRAPPED: AtomicPtr<xlib::Display> = AtomicPtr::new(ptr::null_mut());
static OUTER_HANDLER: AtomicUsize = AtomicUsize::new(0);
static TRAPPED_ERRORS: AtomicU32 = AtomicU32::new(0);

/// Counts protocol errors on the trapped connection instead of letting Xlib end the
/// process. Errors on any other connection (the host's own) go to the handler that was
/// installed before, as if the trap weren't there.
unsafe extern "C" fn count_error(
    display: *mut xlib::Display,
    event: *mut xlib::XErrorEvent,
) -> c_int {
    if display == TRAPPED.load(Ordering::Acquire) {
        TRAPPED_ERRORS.fetch_add(1, Ordering::Relaxed);
        return 0;
    }
    let outer = OUTER_HANDLER.load(Ordering::Acquire);
    // SAFETY: `outer` is 0 or the handler `XSetErrorHandler` returned when the trap was
    // set, a function pointer; `Option` of a function pointer is null for `None`.
    let outer = unsafe { std::mem::transmute::<usize, Option<ErrorHandler>>(outer) };
    match outer {
        // SAFETY: the arguments are Xlib's own, passed on unchanged.
        Some(outer) => unsafe { outer(display, event) },
        None => 0,
    }
}

/// While it lives, protocol errors on one connection are counted, not fatal. Xlib reports
/// an error when it reads the server's answer, which can be many requests later, so
/// [`Self::finish`] waits for the server to answer everything sent (`XSync`) before the
/// process's handler is put back. One trap at a time: notices are used from the GUI
/// thread alone, of which a plugin binary has one at a time (the editor host's lease),
/// and never nest them.
///
/// The handler is per process, not per connection. Between a trap's start and its end
/// another thread's Xlib errors pass through [`count_error`] to the handler they would
/// have reached anyway; a handler another thread installs in that window is replaced when
/// the trap ends, which Xlib gives no way to avoid.
struct ErrorTrap<'a> {
    xlib: &'a Xlib,
    display: *mut xlib::Display,
}

impl<'a> ErrorTrap<'a> {
    /// # Safety
    ///
    /// `display` is an open connection, and stays open while the trap lives.
    unsafe fn set(xlib: &'a Xlib, display: *mut xlib::Display) -> Self {
        TRAPPED_ERRORS.store(0, Ordering::Relaxed);
        TRAPPED.store(display, Ordering::Release);
        // SAFETY: `count_error` is a handler of the type Xlib calls, and stays loaded while
        // it is installed (the trap removes it before it ends).
        let outer = unsafe { (xlib.XSetErrorHandler)(Some(count_error)) };
        OUTER_HANDLER.store(outer.map_or(0, |outer| outer as usize), Ordering::Release);
        Self { xlib, display }
    }

    /// Ends the trap, answering whether the server refused any request made under it.
    fn finish(self) -> bool {
        // The drop does the work; the count is final after it.
        drop(self);
        TRAPPED_ERRORS.load(Ordering::Relaxed) > 0
    }
}

impl Drop for ErrorTrap<'_> {
    fn drop(&mut self) {
        let outer = OUTER_HANDLER.swap(0, Ordering::AcqRel);
        // SAFETY: an open connection (`set`'s contract). `outer` is what `set` stored: 0 or
        // the handler Xlib returned, and `Option` of a function pointer is null for `None`.
        unsafe {
            (self.xlib.XSync)(self.display, xlib::False);
            (self.xlib.XSetErrorHandler)(std::mem::transmute::<usize, Option<ErrorHandler>>(outer));
        }
        TRAPPED.store(ptr::null_mut(), Ordering::Release);
    }
}

struct X11Notice {
    xlib: Xlib,
    display: *mut xlib::Display,
    parent: xlib::Window,
    window: xlib::Window,
    gc: xlib::GC,
    font: *mut xlib::XFontStruct,
    text: String,
    reload_button: bool,
    size: Cell<(u32, u32)>,
    reload: Cell<bool>,
    lines: RefCell<Vec<String>>,
    /// The host's window, and this one with it, has gone: nothing more is drawn.
    lost: Cell<bool>,
}

pub(super) fn show(
    parent: &ParentWindowHandle,
    text: &str,
    reload_button: bool,
) -> PluginResult<Box<dyn Notice>> {
    let failed =
        |what: &str| PluginError::Message(format!("can't show the editor's notice: {what}").into());
    let parent = match parent
        .window_handle()
        .map_err(|error| failed(&error.to_string()))?
        .as_raw()
    {
        RawWindowHandle::Xcb(handle) => xlib::Window::from(handle.window.get()),
        RawWindowHandle::Xlib(handle) => handle.window,
        _ => return Err(failed("the parent isn't an X11 window")),
    };
    let xlib = Xlib::open().map_err(|error| failed(&error.to_string()))?;
    // SAFETY: a null name asks for the display in `DISPLAY`.
    let display = unsafe { (xlib.XOpenDisplay)(ptr::null()) };
    if display.is_null() {
        return Err(failed("no X11 display"));
    }
    // SAFETY: Xlib calls on the connection just opened, which the notice owns from here
    // (its drop frees every resource made here and closes it); the trap ends before the
    // connection can. `XLoadQueryFont` answers null or a font to read `fid` from.
    let (notice, refused) = unsafe {
        let trap = ErrorTrap::set(&xlib, display);
        let (width, height) = window_size(&xlib, display, parent).unwrap_or((400, 300));
        let window = (xlib.XCreateSimpleWindow)(
            display,
            parent,
            0,
            0,
            width.max(1),
            height.max(1),
            0,
            BACKGROUND,
            BACKGROUND,
        );
        (xlib.XSelectInput)(display, window, xlib::ExposureMask | xlib::ButtonPressMask);
        let gc = (xlib.XCreateGC)(display, window, 0, ptr::null_mut());
        let font = (xlib.XLoadQueryFont)(display, c"fixed".as_ptr());
        if !font.is_null() {
            (xlib.XSetFont)(display, gc, (*font).fid);
        }
        (xlib.XMapRaised)(display, window);
        let refused = trap.finish();
        let notice = X11Notice {
            xlib,
            display,
            parent,
            window,
            gc,
            font,
            text: text.to_string(),
            reload_button,
            size: Cell::new((width, height)),
            reload: Cell::new(false),
            lines: RefCell::new(Vec::new()),
            lost: Cell::new(refused),
        };
        (notice, refused)
    };
    if refused {
        return Err(failed("the host's window is gone"));
    }
    notice.requests(|| notice.draw());
    Ok(Box::new(notice))
}

/// `window`'s size, or `None` when the server doesn't know it (it's gone).
///
/// # Safety
///
/// `display` is an open connection with an [`ErrorTrap`] set.
unsafe fn window_size(
    xlib: &Xlib,
    display: *mut xlib::Display,
    window: xlib::Window,
) -> Option<(u32, u32)> {
    // SAFETY: `XWindowAttributes` is integers and raw pointers, for which all-zero bytes
    // are a valid value.
    let mut attributes: xlib::XWindowAttributes = unsafe { std::mem::zeroed() };
    // SAFETY: `display` is an open connection (the caller's contract) and `attributes` is
    // a live struct for Xlib to fill. `window` is only an ID: one the server doesn't know
    // is a protocol error, which the caller's trap takes, and the call answers 0.
    let ok = unsafe { (xlib.XGetWindowAttributes)(display, window, &mut attributes) };
    (ok != 0).then(|| {
        (
            attributes.width.max(0) as u32,
            attributes.height.max(0) as u32,
        )
    })
}

impl X11Notice {
    /// Runs `requests`, which may send requests to the server, under an [`ErrorTrap`]. A
    /// refused request means the window has gone with the host's: the notice is lost.
    /// Skipped once it is.
    fn requests(&self, requests: impl FnOnce()) {
        if self.lost.get() {
            return;
        }
        // SAFETY: the notice's connection, open until its drop.
        let trap = unsafe { ErrorTrap::set(&self.xlib, self.display) };
        requests();
        if trap.finish() {
            log::debug!("the editor notice's window went with the host's");
            self.lost.set(true);
        }
    }

    fn text_width(&self, text: &str) -> f64 {
        if self.font.is_null() {
            // The server's default font is 6 pixels wide ("fixed").
            return 6.0 * text.chars().count() as f64;
        }
        // SAFETY: a font loaded on this connection; the bytes outlive the call.
        f64::from(unsafe {
            (self.xlib.XTextWidth)(self.font, text.as_ptr().cast(), text.len() as c_int)
        })
    }

    fn line_height(&self) -> f64 {
        if self.font.is_null() {
            return 13.0;
        }
        // SAFETY: a font loaded on this connection.
        let font = unsafe { &*self.font };
        f64::from(font.ascent + font.descent + 2)
    }

    /// The text wrapped to `width` pixels, paragraph by paragraph.
    fn wrap(&self, width: f64) -> Vec<String> {
        let mut lines = Vec::new();
        for paragraph in self.text.split('\n') {
            let mut line = String::new();
            for word in paragraph.split_whitespace() {
                let candidate = if line.is_empty() {
                    word.to_string()
                } else {
                    format!("{line} {word}")
                };
                if !line.is_empty() && self.text_width(&candidate) > width {
                    lines.push(std::mem::replace(&mut line, word.to_string()));
                } else {
                    line = candidate;
                }
            }
            lines.push(line);
        }
        lines
    }

    /// Draws the notice. Sends requests: call it inside [`Self::requests`].
    fn draw(&self) {
        let (width, height) = self.size.get();
        let (text, button) = layout(f64::from(width), f64::from(height), self.reload_button);
        *self.lines.borrow_mut() = self.wrap(text.2);
        let line_height = self.line_height();
        let ascent = if self.font.is_null() {
            10
        } else {
            // SAFETY: a font loaded on this connection.
            unsafe { (*self.font).ascent }
        };
        // SAFETY: drawing on this notice's own window and GC.
        unsafe {
            let xlib = &self.xlib;
            (xlib.XClearWindow)(self.display, self.window);
            (xlib.XSetForeground)(self.display, self.gc, FOREGROUND);
            for (index, line) in self.lines.borrow().iter().enumerate() {
                let y = text.1 + line_height * index as f64;
                if y + line_height > text.1 + text.3 {
                    break;
                }
                let x = text.0 + (text.2 - self.text_width(line)).max(0.0) / 2.0;
                (xlib.XDrawString)(
                    self.display,
                    self.window,
                    self.gc,
                    x as c_int,
                    y as c_int + ascent,
                    line.as_ptr().cast(),
                    line.len() as c_int,
                );
            }
            if let Some((x, y, w, h)) = button {
                (xlib.XSetForeground)(self.display, self.gc, BUTTON);
                (xlib.XFillRectangle)(
                    self.display,
                    self.window,
                    self.gc,
                    x as c_int,
                    y as c_int,
                    w as c_uint,
                    h as c_uint,
                );
                (xlib.XSetForeground)(self.display, self.gc, FOREGROUND);
                (xlib.XDrawRectangle)(
                    self.display,
                    self.window,
                    self.gc,
                    x as c_int,
                    y as c_int,
                    w as c_uint,
                    h as c_uint,
                );
                let label_x = x + (w - self.text_width(RELOAD_LABEL)).max(0.0) / 2.0;
                let label_y = y + (h - line_height) / 2.0;
                (xlib.XDrawString)(
                    self.display,
                    self.window,
                    self.gc,
                    label_x as c_int,
                    label_y as c_int + ascent,
                    RELOAD_LABEL.as_ptr().cast(),
                    RELOAD_LABEL.len() as c_int,
                );
            }
            (xlib.XFlush)(self.display);
        }
    }

    /// Reads the window's events: redraws when exposed, notes a click on the button.
    fn read_events(&self) {
        let (width, height) = self.size.get();
        let (_, button) = layout(f64::from(width), f64::from(height), self.reload_button);
        let mut redraw = false;
        // SAFETY: events from this notice's own connection. Reading sends nothing, and
        // every request made earlier was answered before its trap ended, so no error can
        // arrive here.
        unsafe {
            while (self.xlib.XPending)(self.display) > 0 {
                let mut event: xlib::XEvent = std::mem::zeroed();
                (self.xlib.XNextEvent)(self.display, &mut event);
                match event.get_type() {
                    xlib::Expose => redraw = true,
                    xlib::ButtonPress => {
                        let click = event.button;
                        if let Some((x, y, w, h)) = button {
                            let (cx, cy) = (f64::from(click.x), f64::from(click.y));
                            if cx >= x && cx <= x + w && cy >= y && cy <= y + h {
                                self.reload.set(true);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if redraw {
            self.requests(|| self.draw());
        }
    }
}

impl Notice for X11Notice {
    fn fit_to_parent(&self) {
        self.requests(|| {
            // SAFETY: an open connection, under `requests`' trap.
            let Some(size) = (unsafe { window_size(&self.xlib, self.display, self.parent) }) else {
                return;
            };
            self.size.set(size);
            // SAFETY: this notice's own window.
            unsafe {
                (self.xlib.XResizeWindow)(self.display, self.window, size.0.max(1), size.1.max(1));
            }
            self.draw();
        });
    }

    fn set_visible(&self, visible: bool) {
        self.requests(|| {
            // SAFETY: this notice's own window.
            unsafe {
                if visible {
                    (self.xlib.XMapRaised)(self.display, self.window);
                } else {
                    (self.xlib.XUnmapWindow)(self.display, self.window);
                }
            }
        });
    }

    fn reload_requested(&self) -> bool {
        if self.lost.get() {
            return false;
        }
        self.read_events();
        self.reload.replace(false)
    }
}

impl Drop for X11Notice {
    fn drop(&mut self) {
        // SAFETY: everything `show` made, freed once. The window may have gone with the
        // host's already, so freeing it is trapped like any other request; the trap ends
        // before the connection closes.
        unsafe {
            let trap = ErrorTrap::set(&self.xlib, self.display);
            if !self.font.is_null() {
                (self.xlib.XFreeFont)(self.display, self.font);
            }
            (self.xlib.XFreeGC)(self.display, self.gc);
            (self.xlib.XDestroyWindow)(self.display, self.window);
            drop(trap);
            (self.xlib.XCloseDisplay)(self.display);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use nova_plugin_api::HostWindow;

    use super::*;

    /// A host's window on a connection of its own, or `None` without an X server.
    struct HostWindowOnX11 {
        xlib: Xlib,
        display: *mut xlib::Display,
        window: xlib::Window,
    }

    impl HostWindowOnX11 {
        fn open() -> Option<Self> {
            let xlib = Xlib::open().ok()?;
            // SAFETY: plain Xlib calls on a connection this test owns.
            unsafe {
                let display = (xlib.XOpenDisplay)(ptr::null());
                if display.is_null() {
                    return None;
                }
                let root = (xlib.XDefaultRootWindow)(display);
                let window = (xlib.XCreateSimpleWindow)(display, root, 0, 0, 320, 240, 0, 0, 0);
                (xlib.XMapWindow)(display, window);
                (xlib.XSync)(display, xlib::False);
                Some(Self {
                    xlib,
                    display,
                    window,
                })
            }
        }

        fn handle(&self) -> ParentWindowHandle {
            let window = NonZeroU32::new(self.window as u32).unwrap();
            ParentWindowHandle::try_from(HostWindow::X11 {
                window: window.into(),
            })
            .unwrap()
        }

        /// What a host does when it frees its window before it closes the editor.
        fn destroy(&self) {
            // SAFETY: the test's own window and connection.
            unsafe {
                (self.xlib.XDestroyWindow)(self.display, self.window);
                (self.xlib.XSync)(self.display, xlib::False);
            }
        }
    }

    impl Drop for HostWindowOnX11 {
        fn drop(&mut self) {
            // SAFETY: the test's own connection, closed once.
            unsafe { (self.xlib.XCloseDisplay)(self.display) };
        }
    }

    /// The error handler is the process's: tests that set one take turns.
    static HANDLER_TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn turn() -> std::sync::MutexGuard<'static, ()> {
        HANDLER_TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // Without the trap each of these ends the test process: Xlib's default error handler
    // calls `exit`.

    #[test]
    fn a_notice_outlives_the_hosts_window_being_destroyed_under_it() {
        let _turn = turn();
        let Some(host) = HostWindowOnX11::open() else {
            eprintln!("skipped: no X11 display");
            return;
        };
        let notice = show(&host.handle(), "The editor couldn't start.", true).unwrap();
        notice.fit_to_parent();

        host.destroy();

        notice.fit_to_parent();
        notice.set_visible(false);
        notice.set_visible(true);
        assert!(!notice.reload_requested());
        drop(notice);
    }

    #[test]
    fn a_notice_for_a_window_that_is_already_gone_is_refused() {
        let _turn = turn();
        let Some(host) = HostWindowOnX11::open() else {
            eprintln!("skipped: no X11 display");
            return;
        };
        let stale = host.handle();
        host.destroy();

        let error = show(&stale, "The editor couldn't start.", false)
            .err()
            .unwrap();

        assert!(error.to_string().contains("the host's window is gone"));
    }

    #[test]
    fn errors_on_another_connection_still_reach_the_handler_that_was_there() {
        static SEEN_BY_HOST: AtomicU32 = AtomicU32::new(0);
        unsafe extern "C" fn hosts_handler(
            _display: *mut xlib::Display,
            _event: *mut xlib::XErrorEvent,
        ) -> c_int {
            SEEN_BY_HOST.fetch_add(1, Ordering::Relaxed);
            0
        }
        let _turn = turn();
        let (Some(host), Some(other)) = (HostWindowOnX11::open(), HostWindowOnX11::open()) else {
            eprintln!("skipped: no X11 display");
            return;
        };
        // SAFETY: the test's own connections; the handler is restored below.
        unsafe {
            let before = (host.xlib.XSetErrorHandler)(Some(hosts_handler));
            let trap = ErrorTrap::set(&other.xlib, other.display);
            // An error on the host's connection, made while the trap is set for another.
            (host.xlib.XDestroyWindow)(host.display, 0x7fff_fff0);
            (host.xlib.XSync)(host.display, xlib::False);
            assert!(!trap.finish(), "not the trapped connection's error");
            assert_eq!(SEEN_BY_HOST.load(Ordering::Relaxed), 1);
            let restored = (host.xlib.XSetErrorHandler)(before);
            assert_eq!(
                restored.map(|handler| handler as *const ()),
                Some(hosts_handler as *const ()),
                "the trap put the host's handler back"
            );
        }
    }
}
