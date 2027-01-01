//! An LV2 plugin's own user interface, embedded in the host's window: the native kind for
//! this platform (`ui:CocoaUI`, `ui:WindowsUI`, `ui:X11UI`), made with the host's window as
//! its parent. The host calls its idle function when it polls, sends it the control values
//! that changed, and turns what it writes into parameter changes.

use std::cell::RefCell;
use std::ffi::{CString, c_char, c_void};
use std::rc::Rc;

use libloading::Library;
use raw_window_handle::RawWindowHandle;

use super::features::{URID_MAP, URID_UNMAP, map_callback, unmap_callback};
use super::ffi::{Feature, Handle, UridMap, UridUnmap};
use super::world::{self, Plugin, Ui};
use crate::error::HostError;

/// The native kind of user interface on this platform.
#[cfg(target_os = "macos")]
const NATIVE: &str = "http://lv2plug.in/ns/extensions/ui#CocoaUI";
#[cfg(windows)]
const NATIVE: &str = "http://lv2plug.in/ns/extensions/ui#WindowsUI";
#[cfg(not(any(target_os = "macos", windows)))]
const NATIVE: &str = "http://lv2plug.in/ns/extensions/ui#X11UI";

const PARENT: &str = "http://lv2plug.in/ns/extensions/ui#parent";
const RESIZE: &str = "http://lv2plug.in/ns/extensions/ui#resize";
const IDLE_INTERFACE: &str = "http://lv2plug.in/ns/extensions/ui#idleInterface";
const INSTANCE_ACCESS: &str = "http://lv2plug.in/ns/ext/instance-access";
const IDLE_EXTENSION: &[u8] = b"http://lv2plug.in/ns/extensions/ui#idleInterface\0";
const RESIZE_EXTENSION: &[u8] = b"http://lv2plug.in/ns/extensions/ui#resize\0";
const DESCRIPTOR_SYMBOL: &[u8] = b"lv2ui_descriptor\0";

type UiHandle = *mut c_void;
type Write = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void);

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
    port_event: Option<unsafe extern "C" fn(UiHandle, u32, u32, u32, *const c_void)>,
    extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

/// `LV2UI_Resize`, both ways: the host's for the UI to ask for a size, the UI's for the
/// host to give it one.
#[repr(C)]
struct Resize {
    handle: *mut c_void,
    ui_resize: unsafe extern "C" fn(*mut c_void, i32, i32) -> i32,
}

/// `LV2UI_Idle_Interface`.
#[repr(C)]
struct IdleInterface {
    idle: unsafe extern "C" fn(UiHandle) -> i32,
}

/// The UI that runs natively here, if the plugin has one.
pub(crate) fn native(plugin: &Plugin) -> Option<&Ui> {
    plugin.uis.iter().find(|ui| ui.kind == NATIVE)
}

/// What the UI wrote and asked for, read by the host at its next poll.
#[derive(Default)]
pub(crate) struct Inbox {
    /// Control values the UI set: port index and value.
    pub(crate) writes: Vec<(u32, f32)>,
    /// The size it asked for last.
    pub(crate) size: Option<(u32, u32)>,
}

unsafe extern "C" fn write(
    controller: *mut c_void,
    port: u32,
    size: u32,
    protocol: u32,
    buffer: *const c_void,
) {
    // SAFETY: the inbox the host passed as the controller, alive as long as the UI.
    let Some(inbox) = (unsafe { controller.cast::<RefCell<Inbox>>().as_ref() }) else {
        return;
    };
    // Protocol 0 is a float control value; events (atoms) aren't taken from a UI yet.
    if protocol == 0 && size == 4 && !buffer.is_null() {
        // SAFETY: four bytes the UI keeps valid for the call.
        let value = unsafe { buffer.cast::<f32>().read_unaligned() };
        if value.is_finite() {
            inbox.borrow_mut().writes.push((port, value));
        }
    }
}

unsafe extern "C" fn host_resize(handle: *mut c_void, width: i32, height: i32) -> i32 {
    // SAFETY: as in `write`.
    let Some(inbox) = (unsafe { handle.cast::<RefCell<Inbox>>().as_ref() }) else {
        return 1;
    };
    if width > 0 && height > 0 {
        inbox.borrow_mut().size = Some((width as u32, height as u32));
    }
    0
}

/// An open UI (main thread).
pub(crate) struct Editor {
    descriptor: *const UiDescriptor,
    handle: UiHandle,
    inbox: Rc<RefCell<Inbox>>,
    idle: Option<&'static IdleInterface>,
    resize: Option<&'static Resize>,
    /// The values last sent, by port index, so only changes go.
    sent: Vec<Option<f32>>,
    _features: Vec<Feature>,
    _feature_list: Vec<*const Feature>,
    _uris: Vec<CString>,
    _map: Box<UridMap>,
    _unmap: Box<UridUnmap>,
    _host_resize: Box<Resize>,
    /// Declared last: the code goes after the UI.
    _library: Library,
}

impl Editor {
    /// Makes `ui` in `parent` for the plugin instance `instance`.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] for a parent of another kind than the UI's;
    /// [`HostError::CreateFailed`] when its library or descriptor can't be had or it makes
    /// no UI.
    pub(crate) fn open(
        plugin: &Plugin,
        ui: &Ui,
        parent: RawWindowHandle,
        instance: Handle,
    ) -> Result<Self, HostError> {
        let parent = native_parent(parent).ok_or_else(|| {
            HostError::InvalidArgument("a window of another kind than the LV2 UI's".into())
        })?;
        // SAFETY: loading a UI's library runs its initialisers, as any host does.
        let library = unsafe { Library::new(&ui.binary) }
            .map_err(|error| HostError::CreateFailed(error.to_string()))?;
        let descriptor = find(&library, &ui.uri)?;
        let inbox = Rc::new(RefCell::new(Inbox::default()));
        let inbox_pointer = Rc::as_ptr(&inbox).cast_mut().cast::<c_void>();
        let mut urid_map_data = Box::new(UridMap {
            handle: std::ptr::null_mut(),
            map: map_callback,
        });
        let mut urid_unmap_data = Box::new(UridUnmap {
            handle: std::ptr::null_mut(),
            unmap: unmap_callback,
        });
        let mut host_resize_data = Box::new(Resize {
            handle: inbox_pointer,
            ui_resize: host_resize,
        });
        let given: [(&str, *mut c_void); 6] = [
            (PARENT, parent),
            (RESIZE, (&mut *host_resize_data as *mut Resize).cast()),
            (URID_MAP, (&mut *urid_map_data as *mut UridMap).cast()),
            (URID_UNMAP, (&mut *urid_unmap_data as *mut UridUnmap).cast()),
            (IDLE_INTERFACE, std::ptr::null_mut()),
            (INSTANCE_ACCESS, instance),
        ];
        let uris: Vec<CString> = given
            .iter()
            .filter_map(|(uri, _)| CString::new(*uri).ok())
            .collect();
        let features: Vec<Feature> = uris
            .iter()
            .zip(given)
            .map(|(uri, (_, data))| Feature {
                uri: uri.as_ptr(),
                data,
            })
            .collect();
        let mut feature_list: Vec<*const Feature> =
            features.iter().map(|f| f as *const Feature).collect();
        feature_list.push(std::ptr::null());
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
                inbox_pointer,
                &mut widget,
                feature_list.as_ptr(),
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
        let ports = plugin
            .ports
            .iter()
            .map(|port| port.index as usize + 1)
            .max()
            .unwrap_or(0);
        Ok(Self {
            descriptor,
            handle,
            inbox,
            idle,
            resize,
            sent: vec![None; ports],
            _features: features,
            _feature_list: feature_list,
            _uris: uris,
            _map: urid_map_data,
            _unmap: urid_unmap_data,
            _host_resize: host_resize_data,
            _library: library,
        })
    }

    /// The size the UI asked for last.
    pub(crate) fn size(&self) -> Option<(u32, u32)> {
        self.inbox.borrow().size
    }

    /// Gives the UI a new size, if it takes one (`ui:resize`).
    pub(crate) fn set_size(&mut self, width: u32, height: u32) -> bool {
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

    /// Sends the UI the control values (`values` by port index) that changed since it
    /// was last sent them.
    pub(crate) fn send(&mut self, values: &[f32]) {
        let Some(port_event) = self.port_event() else {
            return;
        };
        for (port, value) in values.iter().enumerate() {
            if self.sent.get(port).copied().flatten() != Some(*value) {
                if let Some(sent) = self.sent.get_mut(port) {
                    *sent = Some(*value);
                }
                // SAFETY: the UI, a port index and four bytes of float for the call.
                unsafe { port_event(self.handle, port as u32, 4, 0, (value as *const f32).cast()) };
            }
        }
    }

    /// Runs the UI's idle function; returns what it wrote since the last time, and whether
    /// it asked to close.
    pub(crate) fn idle(&mut self) -> (Vec<(u32, f32)>, bool) {
        let closed = self.idle.is_some_and(|idle| {
            // SAFETY: the UI's own idle, with its handle.
            unsafe { (idle.idle)(self.handle) != 0 }
        });
        let writes = std::mem::take(&mut self.inbox.borrow_mut().writes);
        // What the UI set is what it shows: not sent back.
        for (port, value) in &writes {
            if let Some(sent) = self.sent.get_mut(*port as usize) {
                *sent = Some(*value);
            }
        }
        (writes, closed)
    }

    fn port_event(&self) -> Option<unsafe extern "C" fn(UiHandle, u32, u32, u32, *const c_void)> {
        // SAFETY: static data of the UI's library.
        unsafe { (*self.descriptor).port_event }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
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
