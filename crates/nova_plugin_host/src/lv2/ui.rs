//! An LV2 plugin's own user interface, of the first kind this host can show:
//!
//! - the native kind for this platform (`ui:CocoaUI`, `ui:WindowsUI`, `ui:X11UI`), made
//!   with the host's window as its parent;
//! - on Linux in the plugin helper, a Gtk 3 or Gtk 2 UI, its widget put in the host's
//!   window (see [`gtk`]);
//! - a UI with a window of its own (`external-ui#Widget`), which the host shows, runs and
//!   hides.
//!
//! The host runs it when it polls: sends it the control values that changed and the
//! atoms the plugin sent, runs its idle function, and takes what it wrote (control values
//! and atoms for the plugin), the controls it says are being dragged, the size it asks
//! for, and whether it was closed.

mod given;
#[cfg(target_os = "linux")]
mod gtk;
mod native_size;

use std::cell::RefCell;
use std::ffi::{CString, c_char, c_void};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use libloading::Library;
use raw_window_handle::RawWindowHandle;

use super::features::map;
use super::ffi::{Feature, Handle, OptionsOption};
use super::uris::ui as kinds;
use super::world::{self, Plugin, Ui};
use crate::error::HostError;
use crate::gui::GuiResizeHints;
use given::{Given, Resize, Setup};

/// The native kind of user interface on this platform.
#[cfg(target_os = "macos")]
const NATIVE: &str = "http://lv2plug.in/ns/extensions/ui#CocoaUI";
#[cfg(windows)]
const NATIVE: &str = "http://lv2plug.in/ns/extensions/ui#WindowsUI";
#[cfg(not(any(target_os = "macos", windows)))]
const NATIVE: &str = "http://lv2plug.in/ns/extensions/ui#X11UI";

const IDLE_EXTENSION: &[u8] = b"http://lv2plug.in/ns/extensions/ui#idleInterface\0";
const RESIZE_EXTENSION: &[u8] = b"http://lv2plug.in/ns/extensions/ui#resize\0";
const DESCRIPTOR_SYMBOL: &[u8] = b"lv2ui_descriptor\0";
/// How a UI and the plugin pass atoms: one event at a time, or a port's whole value.
const EVENT_TRANSFER: &str = "http://lv2plug.in/ns/ext/atom#eventTransfer";
const ATOM_TRANSFER: &str = "http://lv2plug.in/ns/ext/atom#atomTransfer";
/// What the host polls a UI at, per second, as it tells the UI.
const UPDATE_RATE: f32 = 30.0;

type UiHandle = *mut c_void;
type Write = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void);
type PortEvent = unsafe extern "C" fn(UiHandle, u32, u32, u32, *const c_void);
pub(crate) type ExtensionData = unsafe extern "C" fn(*const c_char) -> *const c_void;

/// Set in the plugin helper, the one process toolkit UIs open in.
static TOOLKITS_ALLOWED: AtomicBool = AtomicBool::new(false);

/// Lets Gtk UIs open in this process: called by the plugin helper, which has no toolkit
/// of its own.
pub(crate) fn allow_toolkits() {
    TOOLKITS_ALLOWED.store(true, Ordering::Relaxed);
}

/// `LV2UI_Descriptor`.
#[repr(C)]
struct UiDescriptor {
    uri: *const c_char,
    instantiate: Option<
        unsafe extern "C" fn(
            *const UiDescriptor,
            *const c_char,
            *const c_char,
            Write,
            *mut c_void,
            *mut *mut c_void,
            *const *const Feature,
        ) -> UiHandle,
    >,
    cleanup: Option<unsafe extern "C" fn(UiHandle)>,
    port_event: Option<PortEvent>,
    extension_data: Option<ExtensionData>,
}

/// `LV2UI_Idle_Interface`.
#[repr(C)]
struct IdleInterface {
    idle: unsafe extern "C" fn(UiHandle) -> i32,
}

/// `LV2_External_UI_Widget`: a UI's own window.
#[repr(C)]
struct ExternalWidget {
    run: unsafe extern "C" fn(*mut ExternalWidget),
    show: unsafe extern "C" fn(*mut ExternalWidget),
    hide: unsafe extern "C" fn(*mut ExternalWidget),
}

/// How a kind of UI is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// In the host's window, by the UI itself.
    Native,
    /// In the host's window, through Gtk.
    #[cfg(target_os = "linux")]
    Gtk(gtk::Major),
    /// In a window of its own.
    External,
}

fn kind(ui: &Ui) -> Option<Kind> {
    match ui.kind.as_str() {
        NATIVE => Some(Kind::Native),
        #[cfg(target_os = "linux")]
        kinds::GTK3 => Some(Kind::Gtk(gtk::Major::Three)),
        #[cfg(target_os = "linux")]
        kinds::GTK => Some(Kind::Gtk(gtk::Major::Two)),
        kinds::EXTERNAL_WIDGET | kinds::EXTERNAL => Some(Kind::External),
        _ => None,
    }
}

/// How much a kind is preferred: embedded first, the plugin's own toolkit before Gtk.
fn rank(kind: Kind) -> u8 {
    match kind {
        Kind::Native => 0,
        #[cfg(target_os = "linux")]
        Kind::Gtk(gtk::Major::Three) => 1,
        #[cfg(target_os = "linux")]
        Kind::Gtk(gtk::Major::Two) => 2,
        Kind::External => 3,
    }
}

/// The UIs this host can show in some process, best first.
fn showable(plugin: &Plugin) -> impl Iterator<Item = (&Ui, Kind)> {
    let mut found: Vec<(&Ui, Kind)> = plugin
        .uis
        .iter()
        .filter(|ui| ui.required_features.iter().all(|f| given::supported(f)))
        .filter_map(|ui| Some((ui, kind(ui)?)))
        .collect();
    found.sort_by_key(|(_, kind)| rank(*kind));
    found.into_iter()
}

/// Whether the plugin has a UI this host can show, here or in the plugin helper.
pub(crate) fn any(plugin: &Plugin) -> bool {
    showable(plugin).next().is_some()
}

/// The UI to show in this process.
///
/// # Errors
///
/// [`HostError::Unsupported`] when there is none, or only Gtk ones outside the helper.
fn choose(plugin: &Plugin) -> Result<(&Ui, Kind), HostError> {
    let mut candidates = showable(plugin).peekable();
    if candidates.peek().is_none() {
        return Err(HostError::Unsupported("an LV2 UI for this platform"));
    }
    candidates
        .find(|(_, kind)| !is_toolkit(*kind) || TOOLKITS_ALLOWED.load(Ordering::Relaxed))
        .ok_or(HostError::Unsupported(
            "a Gtk LV2 UI in the host's own process (it opens when the plugin runs out of process)",
        ))
}

/// Whether a kind runs on a toolkit the host loads for it.
fn is_toolkit(kind: Kind) -> bool {
    match kind {
        #[cfg(target_os = "linux")]
        Kind::Gtk(_) => true,
        _ => false,
    }
}

/// Whether the UI this process would show opens a window of its own.
pub(crate) fn has_own_window(plugin: &Plugin) -> bool {
    choose(plugin).is_ok_and(|(_, kind)| kind == Kind::External)
}

/// An atom a UI sent or is sent: the port, the atom's type, its body.
pub(crate) type Message = (u32, u32, Vec<u8>);

/// What the UI did since it was last polled.
#[derive(Default, Debug)]
pub(crate) struct Outbox {
    /// Control values it set: port index and value.
    pub(crate) writes: Vec<(u32, f32)>,
    /// Atoms it sent the plugin.
    pub(crate) messages: Vec<Message>,
    /// Controls it started (true) or ended (false) dragging.
    pub(crate) gestures: Vec<(u32, bool)>,
    /// It asked to close, or its window was closed.
    pub(crate) closed: bool,
}

/// What the UI wrote and asked for, read by the host at its next poll.
struct Inbox {
    out: Outbox,
    /// The size it asked for last.
    size: Option<(u32, u32)>,
    /// The URIDs of the atom protocols.
    event_transfer: u32,
    atom_transfer: u32,
}

/// The inbox a UI's callbacks were handed.
///
/// # Safety
///
/// `controller` is null or the inbox the host passed, alive as long as the UI.
unsafe fn inbox<'a>(controller: *mut c_void) -> Option<&'a RefCell<Inbox>> {
    // SAFETY: as the caller promises.
    unsafe { controller.cast::<RefCell<Inbox>>().as_ref() }
}

unsafe extern "C" fn write(
    controller: *mut c_void,
    port: u32,
    size: u32,
    protocol: u32,
    buffer: *const c_void,
) {
    // SAFETY: the controller the host passed the UI.
    let Some(inbox) = (unsafe { inbox(controller) }) else {
        return;
    };
    if buffer.is_null() {
        return;
    }
    let mut inbox = inbox.borrow_mut();
    if protocol == 0 {
        if size == 4 {
            // SAFETY: four bytes the UI keeps valid for the call.
            let value = unsafe { buffer.cast::<f32>().read_unaligned() };
            if value.is_finite() {
                inbox.out.writes.push((port, value));
            }
        }
    } else if (protocol == inbox.event_transfer || protocol == inbox.atom_transfer) && size >= 8 {
        // SAFETY: an atom of `size` bytes the UI keeps valid for the call: a header of
        // its body's size and type, then the body.
        let bytes = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), size as usize) };
        let word = |at: usize| {
            u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let (length, kind) = (word(0) as usize, word(4));
        if let Some(body) = bytes.get(8..8 + length) {
            inbox.out.messages.push((port, kind, body.to_vec()));
        }
    }
}

unsafe extern "C" fn host_resize(controller: *mut c_void, width: i32, height: i32) -> i32 {
    // SAFETY: the controller, handed to the resize feature.
    let Some(inbox) = (unsafe { inbox(controller) }) else {
        return 1;
    };
    if width > 0 && height > 0 {
        inbox.borrow_mut().size = Some((width as u32, height as u32));
    }
    0
}

unsafe extern "C" fn touch(controller: *mut c_void, port: u32, grabbed: bool) {
    // SAFETY: the controller, handed to the touch feature.
    if let Some(inbox) = unsafe { inbox(controller) } {
        inbox.borrow_mut().out.gestures.push((port, grabbed));
    }
}

unsafe extern "C" fn closed(controller: *mut c_void) {
    // SAFETY: the controller, handed to the external UI host.
    if let Some(inbox) = unsafe { inbox(controller) } {
        inbox.borrow_mut().out.closed = true;
    }
}

/// Where the UI shows.
enum View {
    /// It put itself in the host's window.
    Native,
    #[cfg(target_os = "linux")]
    Gtk(gtk::Plug),
    /// Its own window, shown.
    External(*mut ExternalWidget),
}

/// What an editor is opened with, besides the plugin and its UI.
pub(crate) struct Opening<'a> {
    pub(crate) parent: RawWindowHandle,
    pub(crate) instance: Handle,
    pub(crate) plugin_data: Option<ExtensionData>,
    pub(crate) scale: f32,
    pub(crate) sample_rate: f32,
    pub(crate) title: &'a str,
    /// The plugin's log feature, which its UI is given too.
    pub(crate) log: *const Feature,
}

/// An open UI (main thread).
pub(crate) struct Editor {
    descriptor: *const UiDescriptor,
    handle: UiHandle,
    inbox: Rc<RefCell<Inbox>>,
    view: View,
    idle: Option<&'static IdleInterface>,
    resize: Option<&'static Resize>,
    /// Its options interface, for a scale given after it opened.
    options: Option<&'static nova_lv2_sys::ui::OptionsInterface>,
    /// The UI doesn't say it has one size.
    user_resizable: bool,
    /// The values last sent, by port index, so only changes go.
    sent: Vec<Option<f32>>,
    /// Which port indexes are control ports, the only ones sent values.
    controls: Vec<bool>,
    /// An atom being sent, 8-byte aligned as atoms must be.
    scratch: Vec<u64>,
    _given: Given,
    /// Declared last: the code goes after the UI. `None` once it is kept for good.
    _library: Option<Library>,
}

impl Editor {
    /// Makes the UI this process shows for `plugin`.
    ///
    /// # Errors
    ///
    /// - [`HostError::Unsupported`] when there is none to show here.
    /// - [`HostError::InvalidArgument`] for a parent of another kind than an embedded
    ///   UI's.
    /// - [`HostError::CreateFailed`] when its library, descriptor or toolkit can't be had
    ///   or it makes no UI.
    pub(crate) fn open(plugin: &Plugin, opening: Opening<'_>) -> Result<Self, HostError> {
        let (ui, kind) = choose(plugin)?;
        let parent = native_parent(opening.parent);
        let embedded_parent = match kind {
            Kind::External => None,
            _ => Some(parent.ok_or_else(|| {
                HostError::InvalidArgument("a window of another kind than the LV2 UI's".into())
            })?),
        };
        #[cfg(target_os = "linux")]
        let toolkit = match kind {
            Kind::Gtk(major) => Some(gtk::toolkit(major)?),
            _ => None,
        };
        // SAFETY: loading a UI's library runs its initialisers, as any host does.
        let library = unsafe { Library::new(&ui.binary) }
            .map_err(|error| HostError::CreateFailed(error.to_string()))?;
        let descriptor = find(&library, &ui.uri)?;
        let inbox = Rc::new(RefCell::new(Inbox {
            out: Outbox::default(),
            size: None,
            event_transfer: map(EVENT_TRANSFER),
            atom_transfer: map(ATOM_TRANSFER),
        }));
        let controller = Rc::as_ptr(&inbox).cast_mut().cast::<c_void>();
        let ports = plugin
            .ports
            .iter()
            .filter_map(|port| Some((CString::new(port.symbol.as_str()).ok()?, port.index)))
            .collect();
        // A Gtk UI is given no parent: the plug is its window.
        let given_parent = match kind {
            Kind::Native => embedded_parent,
            _ => None,
        };
        let transient = match (kind, opening.parent) {
            #[cfg(not(any(target_os = "macos", windows)))]
            (Kind::External, RawWindowHandle::Xlib(handle)) => Some(handle.window as i64),
            _ => None,
        };
        let given = Given::new(
            Setup {
                parent: given_parent,
                transient,
                instance: opening.instance,
                plugin_data: opening.plugin_data,
                ports,
                scale: opening.scale,
                sample_rate: opening.sample_rate,
                update_rate: UPDATE_RATE,
                title: opening.title,
                log: opening.log,
                host_resize,
                touch,
                closed,
            },
            controller,
        );
        let plugin_uri = CString::new(plugin.uri.as_str())
            .map_err(|_| HostError::CreateFailed("the plugin's URI has a NUL".into()))?;
        let bundle = world::bundle_path(&plugin.bundle)
            .and_then(|path| CString::new(path).ok())
            .ok_or_else(|| HostError::CreateFailed("the bundle's path isn't text".into()))?;
        let mut widget: *mut c_void = std::ptr::null_mut();
        // SAFETY: the UI's descriptor; every pointer outlives the UI (kept in the editor).
        let handle = unsafe {
            let instantiate = (*descriptor)
                .instantiate
                .ok_or_else(|| HostError::CreateFailed("no instantiate".into()))?;
            instantiate(
                descriptor,
                plugin_uri.as_ptr(),
                bundle.as_ptr(),
                write,
                controller,
                &mut widget,
                given.as_ptr(),
            )
        };
        if handle.is_null() {
            return Err(HostError::CreateFailed(format!(
                "{} made no UI",
                plugin.name
            )));
        }
        let extension = |uri: &[u8]| {
            // SAFETY: the UI's own function with a NUL-terminated URI; what it returns is
            // static data of its library, of the type the URI names, or null.
            unsafe {
                (*descriptor)
                    .extension_data
                    .map_or(std::ptr::null(), |data| data(uri.as_ptr().cast()))
            }
        };
        // SAFETY: as above.
        let idle = unsafe { extension(IDLE_EXTENSION).cast::<IdleInterface>().as_ref() };
        // SAFETY: as above.
        let resize = unsafe { extension(RESIZE_EXTENSION).cast::<Resize>().as_ref() };
        // SAFETY: as above.
        let options = unsafe {
            extension(nova_lv2_sys::ui::OPTIONS_INTERFACE)
                .cast::<nova_lv2_sys::ui::OptionsInterface>()
                .as_ref()
        };
        let ports = plugin
            .ports
            .iter()
            .map(|port| port.index as usize + 1)
            .max()
            .unwrap_or(0);
        // A toolkit's UI, or one that asks to, keeps its library loaded for good: the
        // types it registered can't be taken back.
        let resident = is_toolkit(kind)
            || ui.required_features.iter().any(|feature| {
                feature == given::MAKE_RESIDENT || feature == given::MAKE_SONAME_RESIDENT
            });
        let mut editor = Self {
            descriptor,
            handle,
            inbox,
            view: View::Native,
            idle,
            resize,
            options,
            user_resizable: !ui.fixed_size,
            sent: vec![None; ports],
            controls: (0..ports)
                .map(|index| {
                    plugin.ports.iter().any(|port| {
                        port.index as usize == index && port.kind == world::PortKind::Control
                    })
                })
                .collect(),
            scratch: Vec::new(),
            _given: given,
            _library: Some(library),
        };
        if resident {
            std::mem::forget(editor._library.take());
        }
        editor.view = match kind {
            Kind::Native => {
                // A UI that never asks for a size has the size of the view it made.
                if editor.inbox.borrow().size.is_none()
                    && let Some(parent) = embedded_parent
                {
                    editor.inbox.borrow_mut().size = native_size::of(widget, parent);
                }
                View::Native
            }
            #[cfg(target_os = "linux")]
            Kind::Gtk(_) => {
                let (Some(toolkit), Some(parent)) = (toolkit, embedded_parent) else {
                    return Err(HostError::CreateFailed("no Gtk".into()));
                };
                let plug = gtk::Plug::new(toolkit, parent as std::ffi::c_ulong, widget)?;
                if editor.inbox.borrow().size.is_none() {
                    editor.inbox.borrow_mut().size = plug.size();
                }
                View::Gtk(plug)
            }
            Kind::External => {
                let widget = widget.cast::<ExternalWidget>();
                if widget.is_null() {
                    return Err(HostError::CreateFailed("the LV2 UI made no window".into()));
                }
                // SAFETY: the UI's widget, alive until its cleanup.
                unsafe { ((*widget).show)(widget) };
                View::External(widget)
            }
        };
        Ok(editor)
    }

    /// Whether the UI is in a window of its own rather than the host's.
    pub(crate) fn has_own_window(&self) -> bool {
        matches!(self.view, View::External(_))
    }

    /// The size the UI asked for last.
    pub(crate) fn size(&self) -> Option<(u32, u32)> {
        self.inbox.borrow().size
    }

    /// How the host may resize the UI: freely when it takes a size (`ui:resize`, or its
    /// Gtk plug) and doesn't say it has one size; `None` otherwise, and for a UI in a
    /// window of its own.
    pub(crate) fn resize_hints(&self) -> Option<GuiResizeHints> {
        #[cfg(target_os = "linux")]
        let takes_size = self.resize.is_some() || matches!(self.view, View::Gtk(_));
        #[cfg(not(target_os = "linux"))]
        let takes_size = self.resize.is_some();
        (takes_size && self.user_resizable && !self.has_own_window()).then_some(GuiResizeHints {
            horizontal: true,
            vertical: true,
            aspect: None,
        })
    }

    /// Gives the UI a new size, if it takes one (`ui:resize`, or its Gtk plug).
    pub(crate) fn set_size(&mut self, width: u32, height: u32) -> bool {
        #[cfg(target_os = "linux")]
        if let View::Gtk(plug) = &self.view {
            plug.set_size(width, height);
            self.inbox.borrow_mut().size = Some((width, height));
            return true;
        }
        let Some(resize) = self.resize else {
            return false;
        };
        // SAFETY: the UI's own resize, with its handle.
        let refused = unsafe { (resize.ui_resize)(self.handle, width as i32, height as i32) };
        if refused == 0 {
            self.inbox.borrow_mut().size = Some((width, height));
        }
        refused == 0
    }

    /// Gives the UI a new display scale (`ui:scaleFactor`) through its options interface;
    /// false when it has none or refused.
    pub(crate) fn set_scale(&self, scale: f32) -> bool {
        let Some(options) = self.options else {
            return false;
        };
        let list = [
            OptionsOption {
                context: 0,
                subject: 0,
                key: map(given::SCALE_FACTOR),
                size: size_of::<f32>() as u32,
                value_type: map(given::ATOM_FLOAT),
                value: (&raw const scale).cast(),
            },
            OptionsOption {
                context: 0,
                subject: 0,
                key: 0,
                size: 0,
                value_type: 0,
                value: std::ptr::null(),
            },
        ];
        // SAFETY: the UI's own interface with its handle, and a list ended by a zero
        // option, valid for the call.
        unsafe { (options.set)(self.handle, list.as_ptr()) == 0 }
    }

    /// Sends the UI the control values (`values` by port index) that changed since it
    /// was last sent them: control ports' only, as a float is all a UI reads of one.
    pub(crate) fn send(&mut self, values: &[f32]) {
        let Some(port_event) = self.port_event() else {
            return;
        };
        for (port, value) in values.iter().enumerate() {
            if !self.controls.get(port).copied().unwrap_or(false) {
                continue;
            }
            if self.sent.get(port).copied().flatten() != Some(*value) {
                if let Some(sent) = self.sent.get_mut(port) {
                    *sent = Some(*value);
                }
                // SAFETY: the UI, a port index and four bytes of float for the call.
                unsafe { port_event(self.handle, port as u32, 4, 0, (value as *const f32).cast()) };
            }
        }
    }

    /// Sends the UI an atom the plugin sent from `port`.
    pub(crate) fn deliver(&mut self, port: u32, kind: u32, body: &[u8]) {
        let Some(port_event) = self.port_event() else {
            return;
        };
        let Ok(length) = u32::try_from(body.len()) else {
            return;
        };
        let size = 8 + body.len();
        self.scratch.clear();
        self.scratch.resize(size.div_ceil(8), 0);
        // SAFETY: the scratch words' own memory, as bytes.
        let bytes =
            unsafe { std::slice::from_raw_parts_mut(self.scratch.as_mut_ptr().cast::<u8>(), size) };
        bytes[..4].copy_from_slice(&length.to_ne_bytes());
        bytes[4..8].copy_from_slice(&kind.to_ne_bytes());
        bytes[8..].copy_from_slice(body);
        let protocol = self.inbox.borrow().event_transfer;
        // SAFETY: the UI, a port index and an aligned atom of `size` bytes for the call.
        unsafe {
            port_event(
                self.handle,
                port,
                size as u32,
                protocol,
                self.scratch.as_ptr().cast(),
            );
        }
    }

    /// Runs the UI (its toolkit's events, its window, its idle function); returns what it
    /// did since the last time.
    pub(crate) fn idle(&mut self) -> Outbox {
        match &self.view {
            View::Native => {}
            #[cfg(target_os = "linux")]
            View::Gtk(plug) => {
                plug.pump();
                if let Some(size) = plug.size()
                    && self.inbox.borrow().size != Some(size)
                {
                    self.inbox.borrow_mut().size = Some(size);
                }
            }
            View::External(widget) => {
                if !self.inbox.borrow().out.closed {
                    // SAFETY: the UI's widget, alive until its cleanup.
                    unsafe { ((**widget).run)(*widget) };
                }
            }
        }
        let asked_to_close = self.idle.is_some_and(|idle| {
            // SAFETY: the UI's own idle, with its handle.
            unsafe { (idle.idle)(self.handle) != 0 }
        });
        let mut out = std::mem::take(&mut self.inbox.borrow_mut().out);
        out.closed |= asked_to_close;
        if out.closed {
            // Its window is gone: it isn't hidden again when it ends.
            self.inbox.borrow_mut().out.closed = true;
        }
        // What the UI set is what it shows: not sent back.
        for (port, value) in &out.writes {
            if let Some(sent) = self.sent.get_mut(*port as usize) {
                *sent = Some(*value);
            }
        }
        out
    }

    /// Ends the UI; what it wrote as it ended (a UI whose plugin it reaches through its
    /// ports says goodbye there).
    pub(crate) fn close(self) -> Outbox {
        let inbox = self.inbox.clone();
        drop(self);
        std::mem::take(&mut inbox.borrow_mut().out)
    }

    fn port_event(&self) -> Option<PortEvent> {
        // SAFETY: static data of the UI's library.
        unsafe { (*self.descriptor).port_event }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        match std::mem::replace(&mut self.view, View::Native) {
            View::Native => {}
            // The plug and the widget in it go first.
            #[cfg(target_os = "linux")]
            View::Gtk(plug) => drop(plug),
            View::External(widget) => {
                if !self.inbox.borrow().out.closed {
                    // SAFETY: the UI's widget, alive until its cleanup.
                    unsafe { ((*widget).hide)(widget) };
                }
            }
        }
        // SAFETY: the UI, ended once; its features and code outlive the call.
        if let Some(cleanup) = unsafe { (*self.descriptor).cleanup } {
            // SAFETY: as above.
            unsafe { cleanup(self.handle) };
        }
    }
}

impl std::fmt::Debug for Editor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Editor")
            .field("size", &self.size())
            .field("own_window", &self.has_own_window())
            .finish_non_exhaustive()
    }
}

/// The parent as LV2 takes it: an `NSView*`, an `HWND`, an X11 window ID.
fn native_parent(parent: RawWindowHandle) -> Option<*mut c_void> {
    match parent {
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(handle) => Some(handle.ns_view.as_ptr()),
        #[cfg(windows)]
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as *mut c_void),
        #[cfg(not(any(target_os = "macos", windows)))]
        RawWindowHandle::Xlib(handle) => Some(handle.window as *mut c_void),
        #[cfg(not(any(target_os = "macos", windows)))]
        RawWindowHandle::Xcb(handle) => Some(handle.window.get() as usize as *mut c_void),
        _ => None,
    }
}

fn find(library: &Library, uri: &str) -> Result<*const UiDescriptor, HostError> {
    type Function = unsafe extern "C" fn(u32) -> *const UiDescriptor;
    // SAFETY: LV2's UI entry point, with its declared signature.
    let function = unsafe { library.get::<Function>(DESCRIPTOR_SYMBOL) }
        .map_err(|error| HostError::CreateFailed(format!("no lv2ui_descriptor: {error}")))?;
    for index in 0..1024 {
        // SAFETY: the UI library's own function; null ends the list.
        let descriptor = unsafe { function(index) };
        if descriptor.is_null() {
            break;
        }
        // SAFETY: a descriptor it returned, with a NUL-terminated URI (or none).
        let found = unsafe { (*descriptor).uri };
        if found.is_null() {
            continue;
        }
        // SAFETY: as above, not null.
        if unsafe { std::ffi::CStr::from_ptr(found) }.to_bytes() == uri.as_bytes() {
            return Ok(descriptor);
        }
    }
    Err(HostError::CreateFailed(format!(
        "the UI library has no {uri}"
    )))
}
