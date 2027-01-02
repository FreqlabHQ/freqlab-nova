//! The app's X11 connection and windows, through libX11 opened at run time (`x11-dl`), so
//! the app needs no X library to start and runs without a window where there is no
//! display. The main window holds the menu bar and, below it, the window the editor's
//! helper process embeds its view in. Open menus are override-redirect windows of their
//! own.

use std::ffi::{CString, c_int, c_long, c_uint, c_ulong};
use std::ptr;

use x11_dl::xlib::{self, Xlib};

use crate::drawn_menu::Rect;

/// The window's colours as 24-bit TrueColor pixels, the editor's dark ground
/// (`nova_gui_host::DEFAULT_BACKGROUND`) among them.
pub(super) const EDITOR_GROUND: c_ulong = 0x15161c;

/// A protocol error is logged, not fatal: Xlib's default handler ends the process, and a
/// window the editor's helper has destroyed under ours is no reason to.
unsafe extern "C" fn log_error(
    _display: *mut xlib::Display,
    event: *mut xlib::XErrorEvent,
) -> c_int {
    // SAFETY: Xlib passes the error it is reporting.
    if let Some(event) = unsafe { event.as_ref() } {
        log::debug!(
            "X11 error {} on request {}.{} (resource {:#x})",
            event.error_code,
            event.request_code,
            event.minor_code,
            event.resourceid
        );
    }
    0
}

/// The atoms the windows use.
struct Atoms {
    protocols: xlib::Atom,
    delete_window: xlib::Atom,
    net_wm_name: xlib::Atom,
    utf8_string: xlib::Atom,
    net_wm_pid: xlib::Atom,
    window_type: xlib::Atom,
    type_popup_menu: xlib::Atom,
}

/// The connection to the X server, for the main thread.
pub(super) struct Connection {
    pub(super) xlib: Xlib,
    pub(super) display: *mut xlib::Display,
    pub(super) screen: c_int,
    pub(super) root: xlib::Window,
    atoms: Atoms,
    /// For fills and shapes.
    pub(super) gc: xlib::GC,
    /// This process's one X11 connection at a time (see [`X11`]); last, so it is let go
    /// after the display has closed.
    _only: std::sync::MutexGuard<'static, ()>,
}

/// Held by the connection for its life. Xft keeps its per-display state in a process-wide
/// list without a lock, so it isn't safe on two displays from two threads at once: the app
/// has one connection on its main thread, and anything else in the process that opens one
/// (a test beside another) waits for it to close.
static X11: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Connection {
    /// Opens the display `DISPLAY` names.
    ///
    /// # Errors
    ///
    /// Without libX11, or when there is no display to open.
    pub(super) fn open() -> Result<Self, String> {
        let only = X11.lock().unwrap_or_else(|poison| poison.into_inner());
        let xlib = Xlib::open().map_err(|error| format!("no libX11 ({error})"))?;
        // Xlib's process-wide state (the error handler, resources, locale) is only safe for
        // more than one thread once `XInitThreads` has run, before any other Xlib call:
        // another part of the process, or a test beside this one, may open a display too.
        static THREADS: std::sync::Once = std::sync::Once::new();
        // SAFETY: called once, before this process's first display is opened here.
        THREADS.call_once(|| unsafe {
            (xlib.XInitThreads)();
        });
        // SAFETY: null opens the display `DISPLAY` names.
        let display = unsafe { (xlib.XOpenDisplay)(ptr::null()) };
        if display.is_null() {
            return Err("no X11 display (DISPLAY is unset or unreachable)".into());
        }
        // SAFETY: the open connection; the names are NUL-terminated.
        unsafe {
            (xlib.XSetErrorHandler)(Some(log_error));
            let screen = (xlib.XDefaultScreen)(display);
            let root = (xlib.XRootWindow)(display, screen);
            let atom =
                |name: &std::ffi::CStr| (xlib.XInternAtom)(display, name.as_ptr(), xlib::False);
            let atoms = Atoms {
                protocols: atom(c"WM_PROTOCOLS"),
                delete_window: atom(c"WM_DELETE_WINDOW"),
                net_wm_name: atom(c"_NET_WM_NAME"),
                utf8_string: atom(c"UTF8_STRING"),
                net_wm_pid: atom(c"_NET_WM_PID"),
                window_type: atom(c"_NET_WM_WINDOW_TYPE"),
                type_popup_menu: atom(c"_NET_WM_WINDOW_TYPE_POPUP_MENU"),
            };
            let gc = (xlib.XCreateGC)(display, root, 0, ptr::null_mut());
            Ok(Self {
                xlib,
                display,
                screen,
                root,
                atoms,
                gc,
                _only: only,
            })
        }
    }

    /// The connection's descriptor, to wait on with others.
    pub(super) fn fd(&self) -> c_int {
        // SAFETY: the open connection.
        unsafe { (self.xlib.XConnectionNumber)(self.display) }
    }

    /// The X resources (`xrdb`), where desktops put `Xft.dpi`.
    pub(super) fn resources(&self) -> Option<String> {
        // SAFETY: the open connection; the string is Xlib's, read before the next call.
        unsafe {
            let text = (self.xlib.XResourceManagerString)(self.display);
            (!text.is_null()).then(|| {
                std::ffi::CStr::from_ptr(text)
                    .to_string_lossy()
                    .into_owned()
            })
        }
    }

    /// The whole screen (every monitor), in pixels.
    pub(super) fn screen_rect(&self) -> Rect {
        // SAFETY: the open connection and its default screen.
        unsafe {
            Rect {
                x: 0,
                y: 0,
                width: (self.xlib.XDisplayWidth)(self.display, self.screen),
                height: (self.xlib.XDisplayHeight)(self.display, self.screen),
            }
        }
    }

    /// The next event already read or waiting, without blocking.
    pub(super) fn next_event(&self) -> Option<xlib::XEvent> {
        // SAFETY: the open connection; the event is plain data filled by Xlib.
        unsafe {
            if (self.xlib.XPending)(self.display) == 0 {
                return None;
            }
            let mut event: xlib::XEvent = std::mem::zeroed();
            (self.xlib.XNextEvent)(self.display, &mut event);
            Some(event)
        }
    }

    /// Sends what is queued and waits until the server has done it, so another process
    /// (the editor's helper) finds the windows made.
    pub(super) fn sync(&self) {
        // SAFETY: the open connection.
        unsafe { (self.xlib.XSync)(self.display, xlib::False) };
    }

    /// Sends what is queued.
    pub(super) fn flush(&self) {
        // SAFETY: the open connection.
        unsafe { (self.xlib.XFlush)(self.display) };
    }

    /// Whether `event` is the window manager asking to close a window.
    pub(super) fn is_close_request(&self, event: &xlib::XEvent) -> bool {
        // SAFETY: a client message's data is read only when the event is one.
        unsafe {
            event.get_type() == xlib::ClientMessage
                && event.client_message.message_type == self.atoms.protocols
                && event.client_message.data.get_long(0) as xlib::Atom == self.atoms.delete_window
        }
    }

    fn create_window(
        &self,
        parent: xlib::Window,
        frame: Rect,
        background: c_ulong,
        events: c_long,
        override_redirect: bool,
    ) -> xlib::Window {
        let mut attributes = xlib::XSetWindowAttributes {
            background_pixel: background,
            event_mask: events,
            override_redirect: c_int::from(override_redirect),
            save_under: c_int::from(override_redirect),
            // SAFETY: the rest of the struct is integers, for which zero is valid.
            ..unsafe { std::mem::zeroed() }
        };
        let mut mask = xlib::CWBackPixel | xlib::CWEventMask;
        if override_redirect {
            mask |= xlib::CWOverrideRedirect | xlib::CWSaveUnder;
        }
        // SAFETY: the open connection, a window of it as parent, and complete attributes.
        unsafe {
            (self.xlib.XCreateWindow)(
                self.display,
                parent,
                frame.x,
                frame.y,
                frame.width.max(1) as c_uint,
                frame.height.max(1) as c_uint,
                0,
                xlib::CopyFromParent,
                xlib::InputOutput as c_uint,
                ptr::null_mut(),
                mask,
                &mut attributes,
            )
        }
    }

    fn set_utf8_property(&self, window: xlib::Window, property: xlib::Atom, text: &str) {
        // SAFETY: the open connection, a window of it, and the text's bytes for the call.
        unsafe {
            (self.xlib.XChangeProperty)(
                self.display,
                window,
                property,
                self.atoms.utf8_string,
                8,
                xlib::PropModeReplace,
                text.as_ptr(),
                text.len() as c_int,
            );
        }
    }

    /// Makes the main window titled `title`, not yet shown, with the bar's and the editor's
    /// windows in it.
    pub(super) fn main_window(&self, title: &str, bar_height: i32, content: Rect) -> MainWindow {
        let frame_rect = Rect {
            x: 0,
            y: 0,
            width: content.width,
            height: content.height + bar_height,
        };
        let frame = self.create_window(
            self.root,
            frame_rect,
            EDITOR_GROUND,
            xlib::StructureNotifyMask | xlib::KeyPressMask,
            false,
        );
        let bar = self.create_window(
            frame,
            Rect {
                height: bar_height,
                ..frame_rect
            },
            super::paint::BAR,
            xlib::ExposureMask
                | xlib::ButtonPressMask
                | xlib::ButtonReleaseMask
                | xlib::PointerMotionMask
                | xlib::KeyPressMask,
            false,
        );
        let editor = self.create_window(
            frame,
            Rect {
                x: 0,
                y: bar_height,
                ..content
            },
            EDITOR_GROUND,
            0,
            false,
        );
        let name = CString::new(title.replace('\0', "")).unwrap_or_default();
        // SAFETY: the open connection and the windows just made; the strings and the
        // class hint live across the calls that read them.
        unsafe {
            (self.xlib.XStoreName)(self.display, frame, name.as_ptr());
            self.set_utf8_property(frame, self.atoms.net_wm_name, title);
            let mut delete = self.atoms.delete_window;
            (self.xlib.XSetWMProtocols)(self.display, frame, &mut delete, 1);
            let pid = c_ulong::from(std::process::id());
            (self.xlib.XChangeProperty)(
                self.display,
                frame,
                self.atoms.net_wm_pid,
                xlib::XA_CARDINAL,
                32,
                xlib::PropModeReplace,
                ptr::from_ref(&pid).cast(),
                1,
            );
            let class = CString::new(class_name(title)).unwrap_or_default();
            let mut hint = xlib::XClassHint {
                res_name: class.as_ptr().cast_mut(),
                res_class: class.as_ptr().cast_mut(),
            };
            (self.xlib.XSetClassHint)(self.display, frame, &mut hint);
            (self.xlib.XMapWindow)(self.display, bar);
            (self.xlib.XMapWindow)(self.display, editor);
        }
        MainWindow { frame, bar, editor }
    }

    /// Sizes the main window for an editor of `content`, with the bar `bar_height` tall, and
    /// tells the window manager whether the user may resize it. At `position` (the window's
    /// own top left, not its frame's) when given.
    pub(super) fn size_main_window(
        &self,
        window: &MainWindow,
        content: (i32, i32),
        bar_height: i32,
        resizable: bool,
        position: Option<(i32, i32)>,
    ) {
        let (width, height) = (content.0.max(1), content.1.max(1) + bar_height);
        // SAFETY: the open connection and its windows; the hints are Xlib's, freed below.
        unsafe {
            (self.xlib.XResizeWindow)(
                self.display,
                window.frame,
                width as c_uint,
                height as c_uint,
            );
            (self.xlib.XResizeWindow)(
                self.display,
                window.bar,
                width as c_uint,
                bar_height as c_uint,
            );
            (self.xlib.XMoveResizeWindow)(
                self.display,
                window.editor,
                0,
                bar_height,
                width as c_uint,
                (height - bar_height) as c_uint,
            );
            let hints = (self.xlib.XAllocSizeHints)();
            if let Some(hints) = hints.as_mut() {
                hints.flags = xlib::PMinSize | xlib::PWinGravity;
                // The position is the window's own, under the window manager's frame.
                hints.win_gravity = xlib::StaticGravity;
                hints.min_width = if resizable { 1 } else { width };
                hints.min_height = if resizable { bar_height + 1 } else { height };
                if !resizable {
                    hints.flags |= xlib::PMaxSize;
                    hints.max_width = width;
                    hints.max_height = height;
                }
                if let Some((x, y)) = position {
                    hints.flags |= xlib::USPosition;
                    hints.x = x;
                    hints.y = y;
                    (self.xlib.XMoveWindow)(self.display, window.frame, x, y);
                }
                (self.xlib.XSetWMNormalHints)(self.display, window.frame, hints);
                (self.xlib.XFree)(ptr::from_mut(hints).cast());
            }
        }
    }

    /// Follows the main window's new size: the bar spans it, the editor's window fills the
    /// rest.
    pub(super) fn fit_children(
        &self,
        window: &MainWindow,
        width: i32,
        height: i32,
        bar_height: i32,
    ) {
        // SAFETY: the open connection and its windows.
        unsafe {
            (self.xlib.XResizeWindow)(
                self.display,
                window.bar,
                width.max(1) as c_uint,
                bar_height as c_uint,
            );
            (self.xlib.XMoveResizeWindow)(
                self.display,
                window.editor,
                0,
                bar_height,
                width.max(1) as c_uint,
                (height - bar_height).max(1) as c_uint,
            );
        }
    }

    pub(super) fn map(&self, window: xlib::Window) {
        // SAFETY: the open connection and one of its windows.
        unsafe { (self.xlib.XMapRaised)(self.display, window) };
    }

    /// Where `(x, y)` in `window` is on the screen.
    pub(super) fn to_screen(&self, window: xlib::Window, x: i32, y: i32) -> (i32, i32) {
        let (mut root_x, mut root_y, mut child) = (0, 0, 0);
        // SAFETY: the open connection; the out-values are on the stack.
        unsafe {
            (self.xlib.XTranslateCoordinates)(
                self.display,
                window,
                self.root,
                x,
                y,
                &mut root_x,
                &mut root_y,
                &mut child,
            );
        }
        (root_x, root_y)
    }

    /// Takes the pointer and keyboard for open menus, so a click anywhere closes them and
    /// the keys reach them. False while another client holds either (a button still down
    /// in the editor).
    pub(super) fn grab(&self, window: xlib::Window) -> bool {
        let events =
            (xlib::ButtonPressMask | xlib::ButtonReleaseMask | xlib::PointerMotionMask) as c_uint;
        // SAFETY: the open connection and one of its windows.
        unsafe {
            let pointer = (self.xlib.XGrabPointer)(
                self.display,
                window,
                xlib::True,
                events,
                xlib::GrabModeAsync,
                xlib::GrabModeAsync,
                0,
                0,
                xlib::CurrentTime,
            );
            if pointer != xlib::GrabSuccess {
                return false;
            }
            let keyboard = (self.xlib.XGrabKeyboard)(
                self.display,
                window,
                xlib::True,
                xlib::GrabModeAsync,
                xlib::GrabModeAsync,
                xlib::CurrentTime,
            );
            if keyboard != xlib::GrabSuccess {
                (self.xlib.XUngrabPointer)(self.display, xlib::CurrentTime);
                return false;
            }
        }
        true
    }

    pub(super) fn ungrab(&self) {
        // SAFETY: the open connection; releasing grabs it doesn't hold is harmless.
        unsafe {
            (self.xlib.XUngrabPointer)(self.display, xlib::CurrentTime);
            (self.xlib.XUngrabKeyboard)(self.display, xlib::CurrentTime);
        }
    }

    /// Passes Ctrl+`keysym` (with Shift when `shift`) to `window` wherever the focus is in
    /// it, the editor's view included, whatever Caps Lock and Num Lock are.
    pub(super) fn grab_shortcut(&self, window: xlib::Window, keysym: u64, shift: bool) {
        let modifiers = xlib::ControlMask | if shift { xlib::ShiftMask } else { 0 };
        // SAFETY: the open connection and one of its windows.
        unsafe {
            let keycode = (self.xlib.XKeysymToKeycode)(self.display, keysym as xlib::KeySym);
            if keycode == 0 {
                return;
            }
            for locks in [
                0,
                xlib::LockMask,
                xlib::Mod2Mask,
                xlib::LockMask | xlib::Mod2Mask,
            ] {
                (self.xlib.XGrabKey)(
                    self.display,
                    c_int::from(keycode),
                    modifiers | locks,
                    window,
                    xlib::False,
                    xlib::GrabModeAsync,
                    xlib::GrabModeAsync,
                );
            }
        }
    }

    /// A window for an open menu at `frame` on the screen, shown above everything.
    pub(super) fn popup(&self, frame: Rect) -> xlib::Window {
        let window = self.create_window(
            self.root,
            frame,
            super::paint::MENU,
            xlib::ExposureMask
                | xlib::ButtonPressMask
                | xlib::ButtonReleaseMask
                | xlib::PointerMotionMask,
            true,
        );
        // SAFETY: the open connection and the window just made; the atom lives across it.
        unsafe {
            let kind = self.atoms.type_popup_menu;
            (self.xlib.XChangeProperty)(
                self.display,
                window,
                self.atoms.window_type,
                xlib::XA_ATOM,
                32,
                xlib::PropModeReplace,
                ptr::from_ref(&kind).cast(),
                1,
            );
            (self.xlib.XMapRaised)(self.display, window);
        }
        window
    }

    pub(super) fn move_resize(&self, window: xlib::Window, frame: Rect) {
        // SAFETY: the open connection and one of its windows.
        unsafe {
            (self.xlib.XMoveResizeWindow)(
                self.display,
                window,
                frame.x,
                frame.y,
                frame.width.max(1) as c_uint,
                frame.height.max(1) as c_uint,
            );
            (self.xlib.XRaiseWindow)(self.display, window);
        }
    }

    pub(super) fn destroy(&self, window: xlib::Window) {
        // SAFETY: the open connection and one of its windows, destroyed once.
        unsafe { (self.xlib.XDestroyWindow)(self.display, window) };
    }

    /// The top left of `window` on the screen and its size.
    pub(super) fn frame_of(&self, window: xlib::Window) -> Option<Rect> {
        // SAFETY: plain data for Xlib to fill.
        let mut attributes: xlib::XWindowAttributes = unsafe { std::mem::zeroed() };
        // SAFETY: the open connection and one of its windows.
        if unsafe { (self.xlib.XGetWindowAttributes)(self.display, window, &mut attributes) } == 0 {
            return None;
        }
        let (x, y) = self.to_screen(window, 0, 0);
        Some(Rect {
            x,
            y,
            width: attributes.width,
            height: attributes.height,
        })
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: the connection `open` made, used by nothing after this; its windows go
        // with it.
        unsafe {
            (self.xlib.XFreeGC)(self.display, self.gc);
            (self.xlib.XCloseDisplay)(self.display);
        }
    }
}

/// The main window and the two in it.
#[derive(Debug, Clone, Copy)]
pub(super) struct MainWindow {
    pub(super) frame: xlib::Window,
    pub(super) bar: xlib::Window,
    /// Where the editor's view is embedded.
    pub(super) editor: xlib::Window,
}

/// The window class desktops match the app's `.desktop` entry by: the name without
/// spaces or characters a class doesn't take.
fn class_name(title: &str) -> String {
    let class: String = title
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    if class.is_empty() {
        "NovaStandalone".to_string()
    } else {
        class
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_class_is_the_name_without_spaces() {
        assert_eq!(class_name("Nova Gain"), "NovaGain");
        assert_eq!(class_name("Synth-2 (beta)"), "Synth-2beta");
        assert_eq!(class_name("Über"), "ber");
        assert_eq!(class_name("  "), "NovaStandalone");
    }
}
