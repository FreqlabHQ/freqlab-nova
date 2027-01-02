//! The container on X11: a plain child window of the host's, on a display connection of
//! its own.
//!
//! Every X11 call is made on the backend's main thread, the editor's GUI thread, where
//! protocol errors are trapped (`nova_gui_host::x11_trap`, one trap at a time on that one
//! thread): the host's window can go at any moment, and Xlib's default answer to a
//! request on a window that has gone is to end the process. The main thread also reads the
//! window's events at each tick:
//!
//! - a size the host gave it (suil's wrappers resize the UI's window rather than call
//!   `ui:resize`), for the UI's next idle to pass to the editor;
//! - keys the host forwards to it (the same wrappers send the keys their own window gets
//!   to the UI's), passed on to the editor's window inside it.

use std::ffi::{c_int, c_long, c_void};
use std::sync::{Arc, Weak};

use nova_gui_host::x11_trap::ErrorTrap;
use nova_plugin_api::{GuiSize, HostWindow};
use parking_lot::Mutex;
use x11_dl::xlib::{self, Xlib};

use crate::main_thread::run_sync;

/// The open containers, for the main thread's tick.
static OPEN: Mutex<Vec<Weak<Inner>>> = Mutex::new(Vec::new());

/// A display connection, used on the main thread only.
struct Connection {
    xlib: Xlib,
    display: *mut xlib::Display,
}

// SAFETY: the connection is only used on the backend's main thread (every use is inside a
// `run_sync` job or its tick); it moves there in the job that opens it.
unsafe impl Send for Connection {}

struct Inner {
    connection: Mutex<Option<Connection>>,
    window: xlib::Window,
    /// The size the window was last given by this side.
    size: Mutex<GuiSize>,
    /// A size the host gave the window since the UI last looked.
    host_size: Mutex<Option<GuiSize>>,
}

pub(crate) struct Container(Arc<Inner>);

impl Container {
    /// A shown child window of the host's `parent` of `size`.
    pub(crate) fn new(parent: *mut c_void, size: GuiSize) -> Option<Self> {
        let parent = parent as usize as xlib::Window;
        let made = Arc::new(Mutex::new(None));
        let slot = made.clone();
        run_sync(move || *slot.lock() = open(parent, size));
        let (connection, window) = made.lock().take()?;
        let inner = Arc::new(Inner {
            connection: Mutex::new(Some(connection)),
            window,
            size: Mutex::new(size),
            host_size: Mutex::new(None),
        });
        OPEN.lock().push(Arc::downgrade(&inner));
        Some(Self(inner))
    }

    /// The window the editor goes in.
    pub(crate) fn window(&self) -> Option<HostWindow> {
        HostWindow::x11(self.0.window)
    }

    /// The window as the host and the bridge name it: its ID.
    pub(crate) fn raw(&self) -> u64 {
        self.0.window
    }

    /// What the UI hands the host as its widget: the window ID.
    pub(crate) fn widget(&self) -> *mut c_void {
        self.0.window as usize as *mut c_void
    }

    /// Gives the window `size`.
    pub(crate) fn resize(&self, size: GuiSize) {
        let inner = self.0.clone();
        *inner.size.lock() = size;
        run_sync(move || {
            if let Some(connection) = &*inner.connection.lock() {
                connection.trapped(|xlib, display| {
                    // SAFETY: an open connection and this container's window.
                    unsafe {
                        (xlib.XResizeWindow)(
                            display,
                            inner.window,
                            size.width.max(1),
                            size.height.max(1),
                        );
                    }
                });
            }
        });
    }

    /// A size the host gave the window since the last look.
    pub(crate) fn host_size(&self) -> Option<GuiSize> {
        self.0.host_size.lock().take()
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let inner = self.0.clone();
        OPEN.lock()
            .retain(|open| !std::ptr::eq(open.as_ptr(), Arc::as_ptr(&inner)));
        run_sync(move || {
            if let Some(connection) = inner.connection.lock().take() {
                connection.trapped(|xlib, display| {
                    // An editor still inside is one a bridged plugin hasn't closed yet: it
                    // moves out, hidden, so its window outlives this one until the plugin
                    // closes it (destroying a window someone else already destroyed is an
                    // error its own connection may not expect).
                    // SAFETY: an open connection, this container's window and its children.
                    unsafe {
                        let root = (xlib.XDefaultRootWindow)(display);
                        for child in children(xlib, display, inner.window) {
                            (xlib.XUnmapWindow)(display, child);
                            (xlib.XReparentWindow)(display, child, root, 0, 0);
                        }
                        (xlib.XDestroyWindow)(display, inner.window);
                    }
                });
                // SAFETY: the connection, closed once, with nothing of it left in use.
                unsafe { (connection.xlib.XCloseDisplay)(connection.display) };
            }
        });
    }
}

impl Connection {
    /// Makes requests with protocol errors counted rather than fatal; false when any was
    /// refused. `[main-thread]`
    fn trapped(&self, requests: impl FnOnce(&Xlib, *mut xlib::Display)) -> bool {
        // SAFETY: the connection is open while `self` is.
        let trap = unsafe { ErrorTrap::set(&self.xlib, self.display) };
        requests(&self.xlib, self.display);
        !trap.finish()
    }
}

/// Opens a connection and the window in it. `[main-thread]`
fn open(parent: xlib::Window, size: GuiSize) -> Option<(Connection, xlib::Window)> {
    let xlib = Xlib::open()
        .inspect_err(|error| log::warn!("lv2: no Xlib for the editor's window: {error}"))
        .ok()?;
    // SAFETY: Xlib's own call; null opens the default display.
    let display = unsafe { (xlib.XOpenDisplay)(std::ptr::null()) };
    if display.is_null() {
        log::warn!("lv2: no X display for the editor's window");
        return None;
    }
    let connection = Connection { xlib, display };
    let mut window = 0;
    let made = connection.trapped(|xlib, display| {
        // SAFETY: an open connection; the host's parent may be gone, which the trap takes.
        unsafe {
            window = (xlib.XCreateSimpleWindow)(
                display,
                parent,
                0,
                0,
                size.width.max(1),
                size.height.max(1),
                0,
                0,
                0,
            );
            // No background: nothing flashes before the editor draws.
            (xlib.XSetWindowBackgroundPixmap)(display, window, 0);
            (xlib.XSelectInput)(
                display,
                window,
                xlib::StructureNotifyMask | xlib::KeyPressMask | xlib::KeyReleaseMask,
            );
            (xlib.XMapWindow)(display, window);
        }
    });
    if made && window != 0 {
        return Some((connection, window));
    }
    log::warn!("lv2: the host's window refused the editor's window in it");
    // SAFETY: the connection, closed once; a window made in it goes with it.
    unsafe { (connection.xlib.XCloseDisplay)(connection.display) };
    None
}

/// Reads every open container's events. `[main-thread]`
pub(crate) fn tick() {
    let open: Vec<Arc<Inner>> = {
        let mut list = OPEN.lock();
        list.retain(|open| open.strong_count() > 0);
        list.iter().filter_map(Weak::upgrade).collect()
    };
    for inner in open {
        if let Some(connection) = &*inner.connection.lock() {
            read_events(&inner, connection);
        }
    }
}

/// Whether any container is open: the main thread then ticks with no instance to serve
/// (a UI whose plugin runs in another process).
pub(crate) fn any_open() -> bool {
    OPEN.lock().iter().any(|open| open.strong_count() > 0)
}

fn read_events(inner: &Inner, connection: &Connection) {
    let (xlib, display) = (&connection.xlib, connection.display);
    // SAFETY: an open connection; reading events makes no requests.
    while unsafe { (xlib.XPending)(display) } > 0 {
        // SAFETY: `XEvent` is a C union of plain data, for which all zeroes is valid.
        let mut event: xlib::XEvent = unsafe { std::mem::zeroed() };
        // SAFETY: as above; the event is written whole.
        unsafe { (xlib.XNextEvent)(display, &mut event) };
        let kind = event.get_type();
        if kind == xlib::ConfigureNotify {
            // SAFETY: a ConfigureNotify event's data is `configure`.
            let configure = unsafe { event.configure };
            if configure.window != inner.window {
                continue;
            }
            let size = GuiSize {
                width: configure.width.max(1) as u32,
                height: configure.height.max(1) as u32,
            };
            let mut ours = inner.size.lock();
            if *ours != size {
                *ours = size;
                *inner.host_size.lock() = Some(size);
            }
        } else if kind == xlib::KeyPress || kind == xlib::KeyRelease {
            forward_key(inner, connection, event);
        }
    }
}

/// The windows inside `window`, bottom to top; none when it has gone. `[main-thread]`,
/// inside a trap.
fn children(xlib: &Xlib, display: *mut xlib::Display, window: xlib::Window) -> Vec<xlib::Window> {
    let (mut root, mut parent) = (0, 0);
    let mut list: *mut xlib::Window = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: an open connection; the list Xlib returns is copied and freed here.
    unsafe {
        (xlib.XQueryTree)(
            display,
            window,
            &mut root,
            &mut parent,
            &mut list,
            &mut count,
        );
        if list.is_null() {
            return Vec::new();
        }
        let found = std::slice::from_raw_parts(list, count as usize).to_vec();
        (xlib.XFree)(list.cast());
        found
    }
}

/// Passes a key the host sent the container to the editor's window inside it.
fn forward_key(inner: &Inner, connection: &Connection, mut event: xlib::XEvent) {
    connection.trapped(|xlib, display| {
        let Some(editor) = children(xlib, display, inner.window).last().copied() else {
            return;
        };
        let press = event.get_type() == xlib::KeyPress;
        // SAFETY: a key event's data is `key`; it is sent on, addressed to the editor.
        unsafe {
            event.key.window = editor;
            event.key.subwindow = 0;
            event.key.send_event = xlib::True;
            let mask: c_long = if press {
                xlib::KeyPressMask
            } else {
                xlib::KeyReleaseMask
            };
            (xlib.XSendEvent)(display, editor, xlib::True as c_int, mask, &mut event);
        }
    });
}
