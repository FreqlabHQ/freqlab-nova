//! Gtk UIs on Linux, in the plugin helper only: the toolkit the UI is built on (Gtk 2 or
//! Gtk 3, one of them per process), loaded when the first such UI opens, and a `GtkPlug`
//! that puts the UI's widget in the host's X11 window.
//!
//! The helper has no toolkit of its own, so the UI's is the only one there; a host's own
//! process may run another Gtk, or the same one on a main loop the host doesn't drive,
//! so Gtk UIs don't open there. The host pumps Gtk's events when it polls the UI.
//!
//! The host's window isn't a Gtk socket, so the host does what a socket would (XEmbed):
//! it maps the plug, which a plug leaves to its embedder (unmapped, nothing draws), and
//! tells it it is embedded, its window is active and it has the focus (a plug that never
//! hears so doesn't take the keyboard).

use std::ffi::{c_char, c_int, c_ulong, c_void};
use std::sync::OnceLock;

use libloading::Library;

use crate::error::HostError;

/// Gtk's major version a UI is built on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Major {
    Two,
    Three,
}

impl Major {
    fn library(self) -> &'static str {
        match self {
            Self::Two => "libgtk-x11-2.0.so.0",
            Self::Three => "libgtk-3.so.0",
        }
    }
}

/// `GtkRequisition`.
#[repr(C)]
#[derive(Default)]
struct Requisition {
    width: c_int,
    height: c_int,
}

type Widget = *mut c_void;

/// The Gtk functions the host calls, from the toolkit's library (kept loaded for good:
/// a toolkit can't be unloaded once it has run).
pub(super) struct Toolkit {
    major: Major,
    plug_new: unsafe extern "C" fn(c_ulong) -> Widget,
    plug_get_id: unsafe extern "C" fn(Widget) -> c_ulong,
    container_add: unsafe extern "C" fn(Widget, Widget),
    show_all: unsafe extern "C" fn(Widget),
    destroy: unsafe extern "C" fn(Widget),
    events_pending: unsafe extern "C" fn() -> c_int,
    iteration_do: unsafe extern "C" fn(c_int) -> c_int,
    window_resize: unsafe extern "C" fn(Widget, c_int, c_int),
    /// Gtk 3's `gtk_widget_get_preferred_size` (minimum, natural).
    preferred_size: Option<unsafe extern "C" fn(Widget, *mut Requisition, *mut Requisition)>,
    /// Gtk 2's `gtk_widget_size_request`.
    size_request: Option<unsafe extern "C" fn(Widget, *mut Requisition)>,
    _library: Library,
}

// SAFETY: function pointers into a library that is never unloaded; Gtk itself is only
// called on the thread that opens editors.
unsafe impl Send for Toolkit {}
// SAFETY: as above.
unsafe impl Sync for Toolkit {}

/// The process's Gtk, once loaded (or why it couldn't be).
static TOOLKIT: OnceLock<Result<Toolkit, String>> = OnceLock::new();

/// The toolkit for a UI on Gtk `major`, loaded and started on first use.
///
/// # Errors
///
/// [`HostError::Unsupported`] when the process already runs the other major version;
/// [`HostError::CreateFailed`] when Gtk isn't installed or won't start (no X11 display).
pub(super) fn toolkit(major: Major) -> Result<&'static Toolkit, HostError> {
    let loaded = TOOLKIT
        .get_or_init(|| load(major))
        .as_ref()
        .map_err(|error| HostError::CreateFailed(error.clone()))?;
    if loaded.major != major {
        return Err(HostError::Unsupported(
            "a UI on another Gtk than the one this process runs",
        ));
    }
    Ok(loaded)
}

fn load(major: Major) -> Result<Toolkit, String> {
    // SAFETY: loading Gtk runs its initialisers, as loading the UI would.
    let library = unsafe { Library::new(major.library()) }
        .map_err(|error| format!("Gtk isn't available: {error}"))?;
    /// A function from the library, copied out.
    fn get<T: Copy>(library: &Library, name: &[u8]) -> Result<T, String> {
        // SAFETY: each name's C signature is the type it is read as (see `Toolkit`).
        unsafe { library.get::<T>(name) }
            .map(|symbol| *symbol)
            .map_err(|error| error.to_string())
    }
    type Init = unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char) -> c_int;
    type Backends = unsafe extern "C" fn(*const c_char);
    // Gtk 3 draws on Wayland too: a plug is X11 only.
    if let Ok(allow) = get::<Backends>(&library, b"gdk_set_allowed_backends\0") {
        // SAFETY: called before Gtk starts, with a NUL-terminated list.
        unsafe { allow(c"x11".as_ptr()) };
    }
    let init: Init = get(&library, b"gtk_init_check\0")?;
    // SAFETY: Gtk's start, with no arguments to parse.
    if unsafe { init(std::ptr::null_mut(), std::ptr::null_mut()) } == 0 {
        return Err("Gtk couldn't start (no X11 display)".into());
    }
    Ok(Toolkit {
        major,
        plug_new: get(&library, b"gtk_plug_new\0")?,
        plug_get_id: get(&library, b"gtk_plug_get_id\0")?,
        container_add: get(&library, b"gtk_container_add\0")?,
        show_all: get(&library, b"gtk_widget_show_all\0")?,
        destroy: get(&library, b"gtk_widget_destroy\0")?,
        events_pending: get(&library, b"gtk_events_pending\0")?,
        iteration_do: get(&library, b"gtk_main_iteration_do\0")?,
        window_resize: get(&library, b"gtk_window_resize\0")?,
        preferred_size: get(&library, b"gtk_widget_get_preferred_size\0").ok(),
        size_request: get(&library, b"gtk_widget_size_request\0").ok(),
        _library: library,
    })
}

/// A UI's widget in a plug in the host's window.
pub(super) struct Plug {
    toolkit: &'static Toolkit,
    plug: Widget,
    widget: Widget,
}

impl Plug {
    /// Puts `widget` in a plug in the X11 window `parent` and shows it.
    ///
    /// # Errors
    ///
    /// [`HostError::CreateFailed`] when the UI made no widget or Gtk no plug.
    pub(super) fn new(
        toolkit: &'static Toolkit,
        parent: c_ulong,
        widget: Widget,
    ) -> Result<Self, HostError> {
        if widget.is_null() {
            return Err(HostError::CreateFailed("the Gtk UI made no widget".into()));
        }
        // SAFETY: Gtk, started, on the thread it started on.
        let plug = unsafe { (toolkit.plug_new)(parent) };
        if plug.is_null() {
            return Err(HostError::CreateFailed("Gtk made no plug".into()));
        }
        // SAFETY: the plug just made and the UI's widget, which the plug now holds.
        unsafe {
            (toolkit.container_add)(plug, widget);
            (toolkit.show_all)(plug);
        }
        let made = Self {
            toolkit,
            plug,
            widget,
        };
        made.pump();
        // SAFETY: the plug, realised by `show_all`.
        let window = unsafe { (toolkit.plug_get_id)(plug) };
        if let Err(error) = xembed::activate(window, parent) {
            log::warn!(target: "nova_plugin_host::lv2", "the Gtk plug wasn't shown or told it is embedded: {error}");
        }
        made.pump();
        Ok(made)
    }

    /// Runs what Gtk has waiting (drawing, input), without blocking.
    pub(super) fn pump(&self) {
        // Bounded: a UI that keeps queuing work still leaves the host its turn.
        for _ in 0..256 {
            // SAFETY: Gtk, on its thread.
            if unsafe { (self.toolkit.events_pending)() } == 0 {
                break;
            }
            // SAFETY: as above; 0 asks it not to block.
            unsafe { (self.toolkit.iteration_do)(0) };
        }
    }

    /// The size the widget asks for.
    pub(super) fn size(&self) -> Option<(u32, u32)> {
        let mut minimum = Requisition::default();
        let mut natural = Requisition::default();
        // SAFETY: the UI's widget, alive while the plug is; the requisitions are ours.
        unsafe {
            if let Some(preferred) = self.toolkit.preferred_size {
                preferred(self.widget, &mut minimum, &mut natural);
            } else if let Some(request) = self.toolkit.size_request {
                request(self.widget, &mut natural);
            }
        }
        (natural.width > 0 && natural.height > 0)
            .then_some((natural.width as u32, natural.height as u32))
    }

    /// Gives the plug (and so the widget) a size.
    pub(super) fn set_size(&self, width: u32, height: u32) {
        let clamp = |value: u32| value.clamp(1, i32::MAX as u32) as c_int;
        // SAFETY: the plug, a window.
        unsafe { (self.toolkit.window_resize)(self.plug, clamp(width), clamp(height)) };
        self.pump();
    }
}

impl Drop for Plug {
    /// The plug goes with the widget in it, before the UI is ended.
    fn drop(&mut self) {
        // SAFETY: the plug, destroyed once.
        unsafe { (self.toolkit.destroy)(self.plug) };
        self.pump();
    }
}

/// What an XEmbed socket tells its plug, sent from the host's side.
mod xembed {
    use std::ffi::{c_long, c_ulong};

    use x11_dl::xlib::{self, Xlib};

    /// `XEMBED_EMBEDDED_NOTIFY`, `XEMBED_WINDOW_ACTIVATE`, `XEMBED_FOCUS_IN` (with
    /// `XEMBED_FOCUS_CURRENT`).
    const EMBEDDED_NOTIFY: c_long = 0;
    const WINDOW_ACTIVATE: c_long = 1;
    const FOCUS_IN: c_long = 4;

    /// Tells the plug `plug` it is embedded in `parent`, maps it, and tells it its window
    /// is active and it has the focus.
    pub(super) fn activate(plug: c_ulong, parent: c_ulong) -> Result<(), String> {
        let xlib = Xlib::open().map_err(|error| error.to_string())?;
        // SAFETY: Xlib's own connection, closed below; the plug's window exists (Gtk just
        // made and showed it), and each event is a whole client message.
        unsafe {
            let display = (xlib.XOpenDisplay)(std::ptr::null());
            if display.is_null() {
                return Err("no X display".into());
            }
            let atom = (xlib.XInternAtom)(display, c"_XEMBED".as_ptr(), 0);
            for (message, detail, data) in [
                (EMBEDDED_NOTIFY, 0, parent as c_long),
                (WINDOW_ACTIVATE, 0, 0),
                (FOCUS_IN, 0, 0),
            ] {
                let mut longs = xlib::ClientMessageData::new();
                for (at, value) in [xlib::CurrentTime as c_long, message, detail, data, 0]
                    .into_iter()
                    .enumerate()
                {
                    longs.set_long(at, value);
                }
                let mut event: xlib::XEvent = std::mem::zeroed();
                event.client_message = xlib::XClientMessageEvent {
                    type_: xlib::ClientMessage,
                    serial: 0,
                    send_event: 1,
                    display,
                    window: plug,
                    message_type: atom,
                    format: 32,
                    data: longs,
                };
                (xlib.XSendEvent)(display, plug, 0, xlib::NoEventMask, &mut event);
                if message == EMBEDDED_NOTIFY {
                    (xlib.XMapWindow)(display, plug);
                }
            }
            (xlib.XSync)(display, 0);
            (xlib.XCloseDisplay)(display);
        }
        Ok(())
    }
}
