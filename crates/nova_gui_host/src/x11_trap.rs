//! A trap for X11 protocol errors on one display connection (Linux). Windows a plugin makes
//! in a host's window can go at any time (a host may destroy its window before it closes
//! the editor), and a request on a window that's gone is a protocol error, which Xlib's
//! default handler answers by ending the process: the host. Requests made under an
//! [`ErrorTrap`] are counted instead.

use std::ffi::c_int;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering};

use x11_dl::xlib::{self, Xlib};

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
/// and never nest them. The editor host's notice and a host kit's rack views share it, so
/// one handler stands in front of the process's.
///
/// The handler is per process, not per connection. Between a trap's start and its end
/// another thread's Xlib errors pass through [`count_error`] to the handler they would
/// have reached anyway; a handler another thread installs in that window is replaced when
/// the trap ends, which Xlib gives no way to avoid.
pub struct ErrorTrap<'a> {
    xlib: &'a Xlib,
    display: *mut xlib::Display,
}

impl std::fmt::Debug for ErrorTrap<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErrorTrap")
            .field("display", &self.display)
            .finish_non_exhaustive()
    }
}

impl<'a> ErrorTrap<'a> {
    /// # Safety
    ///
    /// `display` is an open connection, and stays open while the trap lives.
    pub unsafe fn set(xlib: &'a Xlib, display: *mut xlib::Display) -> Self {
        TRAPPED_ERRORS.store(0, Ordering::Relaxed);
        TRAPPED.store(display, Ordering::Release);
        // SAFETY: `count_error` is a handler of the type Xlib calls, and stays loaded while
        // it is installed (the trap removes it before it ends).
        let outer = unsafe { (xlib.XSetErrorHandler)(Some(count_error)) };
        OUTER_HANDLER.store(outer.map_or(0, |outer| outer as usize), Ordering::Release);
        Self { xlib, display }
    }

    /// Ends the trap, answering whether the server refused any request made under it.
    pub fn finish(self) -> bool {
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
