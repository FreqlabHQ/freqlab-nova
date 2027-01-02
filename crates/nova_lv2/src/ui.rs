//! The plugin's editor as an LV2 UI (`lv2ui_descriptor`): one UI per plugin, in the
//! plugin's own binary, embedded in the host's window.
//!
//! `instantiate` makes a plain child of the host's window at once (`container`) and
//! returns it as the widget, then opens the editor in it through the instance:
//!
//! - **Given the instance** (`instance-access`), the UI calls the instance's editor
//!   directly, on the backend's main thread (`crate::editor`).
//! - **Without it**, the same calls go as messages through the plugin's event ports
//!   (`editor::bridge`), and the editor, still in the plugin's process, opens in the
//!   container by its window ID. A host that runs UIs in another process, or gives no
//!   instance, still shows the whole editor.
//!
//! Either way the UI passes the host what only it can: the plugin's parameter edits
//! (`write_function`, `ui:touch`), the editor's size (`ui:resize`, and the container's own
//! size), and hands the editor the sizes and scale the host gives. It does so when the host
//! calls its idle interface or sends it a port event, and on macOS and Windows also from
//! the main tick, which runs on the UI's thread there.

pub(crate) mod container;
mod features;

use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::{Arc, Mutex};

use nova_lv2_sys::ffi::OptionsOption;
use nova_lv2_sys::ports::{CONTROL, NOTIFY};
use nova_lv2_sys::ui::{
    Controller, IDLE_INTERFACE, IdleInterface, OPTIONS_ERR_BAD_KEY, OPTIONS_ERR_BAD_VALUE,
    OPTIONS_INTERFACE, OPTIONS_SUCCESS, OptionsInterface, OptionsStatus, RESIZE_INTERFACE, Resize,
    UiDescriptor, UiHandle, WriteFunction,
};
use nova_lv2_sys::uris;
use nova_plugin_api::GuiSize;

use self::container::Container;
#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) use self::container::{any_open as any_container, tick as tick_containers};
use self::features::Features;
use crate::editor::bridge::{self, BODY_BYTES, Message, Open, Title};
use crate::editor::{Edit, Opening};
use crate::entry::Lv2Entry;
use crate::guard;
use crate::instance::Instance;

/// The size a UI's window starts at when the editor's isn't known yet (a bridged UI's,
/// until the plugin says).
const START_SIZE: GuiSize = GuiSize {
    width: 640,
    height: 420,
};

/// One plugin's UI descriptor, with what its functions need to find the plugin again.
#[repr(C)]
pub(crate) struct UiSlot {
    descriptor: UiDescriptor,
    entry: &'static Lv2Entry,
    /// Owns the text `descriptor.uri` points at.
    uri: CString,
}

// SAFETY: the descriptor's pointers are to the slot's own URI and to functions, all
// immutable and living as long as the slot (the binary's lifetime).
unsafe impl Send for UiSlot {}
// SAFETY: as above.
unsafe impl Sync for UiSlot {}

impl UiSlot {
    /// The UI of the plugin at `plugin_uri`: `<plugin URI>#ui`, as the Turtle says.
    pub(crate) fn new(entry: &'static Lv2Entry, plugin_uri: &str) -> Option<Self> {
        let uri = CString::new(format!("{plugin_uri}#ui")).ok()?;
        Some(Self {
            descriptor: UiDescriptor {
                uri: uri.as_ptr(),
                instantiate: Some(instantiate),
                cleanup: Some(cleanup),
                port_event: Some(port_event),
                extension_data: Some(extension_data),
            },
            entry,
            uri,
        })
    }
}

/// `lv2ui_descriptor`: UI `index`'s descriptor, null past the last.
pub fn descriptor(entry: &'static Lv2Entry, index: u32) -> *const UiDescriptor {
    guard("lv2 lv2ui_descriptor", std::ptr::null(), || {
        entry
            .ui_slots()
            .get(index as usize)
            .map_or(std::ptr::null(), |slot| {
                &slot.descriptor as *const UiDescriptor
            })
    })
}

/// The host's side of the UI.
struct Host {
    write: WriteFunction,
    controller: Controller,
    resize: Option<(
        *mut c_void,
        unsafe extern "C" fn(*mut c_void, i32, i32) -> i32,
    )>,
    touch: Option<(*mut c_void, unsafe extern "C" fn(*mut c_void, u32, bool))>,
}

/// How the UI reaches the plugin instance.
enum Link {
    /// Through `instance-access`.
    Direct(Arc<Instance>),
    /// Through the event ports.
    Bridged,
}

/// A UI instance: made, called and ended on the host's UI thread.
pub(crate) struct Ui {
    link: Link,
    host: Host,
    container: Container,
    urids: bridge::Urids,
    /// `ui:scaleFactor`, for the options the host sets later.
    scale_factor: u32,
    /// The size the editor and its window have.
    size: Cell<Option<GuiSize>>,
    /// A size to tell the host, once its own call to the UI has returned.
    tell_host: Cell<Option<GuiSize>>,
}

// SAFETY: a UI is used on the host's UI thread only. The one other reference, the main
// tick's (`Editor::set_pump`), is used only when the tick runs on that same thread.
unsafe impl Send for Ui {}
// SAFETY: as above.
unsafe impl Sync for Ui {}

/// Runs `call` on the instance on the main thread, waiting for its answer; `None` when the
/// main thread didn't answer in time.
fn on_main<R: Send + 'static>(
    instance: &Arc<Instance>,
    call: impl FnOnce(&Instance) -> R + Send + 'static,
) -> Option<R> {
    let answer = Arc::new(Mutex::new(None));
    let slot = answer.clone();
    let instance = instance.clone();
    crate::main_thread::run_sync(move || {
        let result = call(&instance);
        *slot.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(result);
    });
    answer
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .take()
}

impl Ui {
    /// Makes the UI for `slot`'s plugin with the host's `features`.
    fn open(slot: &UiSlot, features: &Features, host: Host) -> Option<Arc<Self>> {
        if !features.maps() {
            log::warn!("lv2: the host offers the UI no urid:map");
            return None;
        }
        let Some(parent) = features.parent else {
            log::warn!("lv2: the host gave the UI no ui:parent to go in");
            return None;
        };
        let urids = bridge::Urids::new(|uri| features.map(uri));
        let opening = features.opening();
        // A handle is only used as an instance once this binary's registry has it.
        let instance = features
            .instance
            .and_then(crate::main_thread::find)
            .filter(|instance| std::ptr::eq(instance.entry, slot.entry));
        let Some(instance) = instance else {
            log::info!(
                "lv2: {} was given no instance of its own; the editor is reached through the \
                 plugin's ports",
                slot.uri.to_string_lossy()
            );
            let scale_factor = features.map(uris::ui::SCALE_FACTOR);
            return Self::open_bridged(host, urids, scale_factor, opening, parent);
        };
        if !instance.editor.exists() {
            log::warn!("lv2: the plugin has no editor for this platform");
            return None;
        }
        let start = instance
            .caps
            .gui
            .as_ref()
            .and_then(|gui| gui.query().get_size().ok())
            .unwrap_or(START_SIZE);
        let container = Container::new(parent, start)?;
        let window = container.window()?;
        let size = on_main(&instance, move |instance| {
            instance.editor.open(window, &opening, false)
        })
        .flatten()?;
        let ui = Arc::new(Self {
            link: Link::Direct(instance.clone()),
            host,
            container,
            urids,
            scale_factor: features.map(uris::ui::SCALE_FACTOR),
            size: Cell::new(None),
            tell_host: Cell::new(None),
        });
        ui.show_size(size);
        let thread = std::thread::current().id();
        instance
            .editor
            .set_pump(Some((thread, Arc::downgrade(&ui))));
        Some(ui)
    }

    /// A UI given no instance: it asks the plugin, through its ports, to open the editor
    /// in the window it made.
    fn open_bridged(
        host: Host,
        urids: bridge::Urids,
        scale_factor: u32,
        opening: Opening,
        parent: *mut c_void,
    ) -> Option<Arc<Self>> {
        let container = Container::new(parent, START_SIZE)?;
        let ui = Arc::new(Self {
            link: Link::Bridged,
            host,
            container,
            urids,
            scale_factor,
            size: Cell::new(None),
            tell_host: Cell::new(None),
        });
        ui.send(Message::Open(Open {
            window: ui.container.raw(),
            process: std::process::id(),
            scale: opening.scale.unwrap_or(0.0) as f32,
            transient: opening.transient.unwrap_or(0),
            title: Title::new(opening.title.as_deref().unwrap_or_default()),
        }));
        Some(ui)
    }

    fn widget(&self) -> *mut c_void {
        self.container.widget()
    }

    /// Writes a bridge message to the plugin's `control` port.
    fn send(&self, message: Message) {
        let body = message.encode(&self.urids);
        let body = body.as_bytes();
        let mut words = [0u64; (8 + BODY_BYTES) / 8];
        // SAFETY: the words' own memory, as bytes.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), 8 + body.len())
        };
        bytes[..4].copy_from_slice(&(body.len() as u32).to_ne_bytes());
        bytes[4..8].copy_from_slice(&self.urids.object.to_ne_bytes());
        bytes[8..].copy_from_slice(body);
        // SAFETY: the host's write function with its controller, and an 8-byte aligned
        // atom of that many bytes, valid for the call.
        unsafe {
            (self.host.write)(
                self.host.controller,
                CONTROL,
                bytes.len() as u32,
                self.urids.event_transfer,
                words.as_ptr().cast(),
            );
        }
    }

    /// Passes one of the plugin's edits to the host.
    fn pass_edit(&self, edit: Edit) {
        match edit {
            Edit::Value { port, value } => {
                // SAFETY: the host's write function with its controller, and a float
                // valid for the call.
                unsafe {
                    (self.host.write)(self.host.controller, port, 4, 0, (&raw const value).cast());
                }
            }
            Edit::Touch { port, grabbed } => {
                if let Some((handle, touch)) = self.host.touch {
                    // SAFETY: the host's touch feature with its own handle.
                    unsafe { touch(handle, port, grabbed) };
                }
            }
        }
    }

    /// Asks the host for `size` (`ui:resize`); false when it refused.
    fn ask_host(&self, size: GuiSize) -> bool {
        let Some((handle, resize)) = self.host.resize else {
            // The host follows the window's own size (the wrappers watch it).
            return true;
        };
        let clamp = |value: u32| value.min(i32::MAX as u32) as i32;
        // SAFETY: the host's resize feature with its own handle.
        unsafe { resize(handle, clamp(size.width), clamp(size.height)) == 0 }
    }

    /// The editor is `size` (it opened, or it asks to be): the window follows, the host is
    /// asked, and the editor takes the size the host agreed to.
    fn show_size(&self, size: GuiSize) {
        if self.size.get() == Some(size) {
            return;
        }
        if !self.ask_host(size) {
            return;
        }
        self.host_resized(size);
    }

    /// The host gave the window `size` (by the UI's `ui:resize`, or by resizing the window
    /// itself, or by agreeing to the editor's): the editor takes the nearest it can, and
    /// the host hears of a difference.
    fn host_resized(&self, size: GuiSize) {
        self.size.set(Some(size));
        self.container.resize(size);
        match &self.link {
            Link::Direct(instance) => {
                let taken = on_main(instance, move |instance| instance.editor.resize(size));
                if let Some(Some(taken)) = taken
                    && taken != size
                {
                    self.size.set(Some(taken));
                    self.container.resize(taken);
                    self.tell_host.set(Some(taken));
                }
            }
            Link::Bridged => self.send(Message::Resize(size)),
        }
    }

    /// The host's scale changed.
    fn set_scale(&self, scale: f64) -> bool {
        match &self.link {
            Link::Direct(instance) => {
                on_main(instance, move |instance| instance.editor.set_scale(scale)).unwrap_or(false)
            }
            Link::Bridged => {
                self.send(Message::Scale(scale as f32));
                true
            }
        }
    }

    /// Passes on what waits: the plugin's edits and size requests, a size the host gave
    /// the window, and a size the host is still to hear.
    pub(crate) fn pump(&self) {
        if let Link::Direct(instance) = &self.link {
            while let Some(edit) = instance.editor.edits.pop() {
                self.pass_edit(edit);
            }
            if let Some(size) = instance.editor.take_asked() {
                self.show_size(size);
            }
        }
        if let Some(size) = self.container.host_size()
            && self.size.get() != Some(size)
        {
            self.host_resized(size);
        }
        if let Some(size) = self.tell_host.take() {
            self.ask_host(size);
        }
    }

    /// An atom the plugin sent the UI from `notify`: a bridged UI's messages.
    fn heard(&self, kind: u32, body: &[u8]) {
        match Message::decode(&self.urids, kind, body) {
            Some(Message::Size(size)) => self.show_size(size),
            Some(Message::Value { port, value }) => self.pass_edit(Edit::Value { port, value }),
            Some(Message::Touch { port, grabbed }) => {
                self.pass_edit(Edit::Touch { port, grabbed });
            }
            _ => {}
        }
    }

    /// Closes the editor; the window goes with the UI.
    fn close(&self) {
        match &self.link {
            Link::Direct(instance) => {
                instance.editor.set_pump(None);
                on_main(instance, |instance| instance.editor.close());
            }
            Link::Bridged => self.send(Message::Close),
        }
    }
}

/// The UI behind a handle, for a call that borrows it.
///
/// # Safety
///
/// `handle` must be null or a handle `instantiate` returned that `cleanup` hasn't ended.
unsafe fn ui<'a>(handle: UiHandle) -> Option<&'a Ui> {
    // SAFETY: the caller's contract: a live `Arc<Ui>` turned into a raw pointer.
    unsafe { handle.cast::<Ui>().cast_const().as_ref() }
}

unsafe extern "C" fn instantiate(
    descriptor: *const UiDescriptor,
    _plugin_uri: *const c_char,
    _bundle_path: *const c_char,
    write_function: WriteFunction,
    controller: Controller,
    widget: *mut *mut c_void,
    features: *const *const nova_lv2_sys::ffi::Feature,
) -> UiHandle {
    guard("lv2 ui instantiate", std::ptr::null_mut(), || {
        if descriptor.is_null() || widget.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: the host hands back a descriptor `lv2ui_descriptor` gave it, which is the
        // first field of its `#[repr(C)]` slot.
        let slot = unsafe { &*descriptor.cast::<UiSlot>() };
        // SAFETY: the host's null-terminated feature list, valid for the UI's life.
        let features = unsafe { Features::read(features) };
        let host = Host {
            write: write_function,
            controller,
            resize: features.resize,
            touch: features.touch,
        };
        match Ui::open(slot, &features, host) {
            Some(ui) => {
                // SAFETY: the host's out-parameter, checked above.
                unsafe { *widget = ui.widget() };
                Arc::into_raw(ui).cast_mut().cast()
            }
            None => std::ptr::null_mut(),
        }
    })
}

unsafe extern "C" fn cleanup(handle: UiHandle) {
    guard("lv2 ui cleanup", (), || {
        if handle.is_null() {
            return;
        }
        // SAFETY: the host's handle, which `instantiate` made from an `Arc` and which the
        // host gives up here.
        let ui = unsafe { Arc::from_raw(handle.cast::<Ui>().cast_const()) };
        ui.close();
    })
}

unsafe extern "C" fn port_event(
    handle: UiHandle,
    port: u32,
    size: u32,
    protocol: u32,
    buffer: *const c_void,
) {
    guard("lv2 ui port_event", (), || {
        // SAFETY: the host's live handle.
        let Some(ui) = (unsafe { ui(handle) }) else {
            return;
        };
        // A control port's value needs nothing: the editor reads the plugin itself.
        if matches!(ui.link, Link::Bridged)
            && port == NOTIFY
            && protocol == ui.urids.event_transfer
            && size >= 8
            && !buffer.is_null()
        {
            // SAFETY: an atom of `size` bytes the host keeps valid for the call.
            let bytes = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), size as usize) };
            let word = |at: usize| {
                u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
            };
            let (length, kind) = (word(0) as usize, word(4));
            if let Some(body) = bytes.get(8..8 + length) {
                ui.heard(kind, body);
            }
        }
        ui.pump();
    })
}

unsafe extern "C" fn idle(handle: UiHandle) -> i32 {
    guard("lv2 ui idle", 0, || {
        // SAFETY: the host's live handle.
        if let Some(ui) = unsafe { ui(handle) } {
            ui.pump();
        }
        0
    })
}

unsafe extern "C" fn ui_resize(handle: *mut c_void, width: i32, height: i32) -> i32 {
    guard("lv2 ui resize", 1, || {
        // SAFETY: the host's live handle, which the UI's resize interface is called with.
        let Some(ui) = (unsafe { ui(handle) }) else {
            return 1;
        };
        if width <= 0 || height <= 0 {
            return 1;
        }
        ui.host_resized(GuiSize {
            width: width as u32,
            height: height as u32,
        });
        0
    })
}

unsafe extern "C" fn options_get(
    _handle: *mut c_void,
    _options: *mut OptionsOption,
) -> OptionsStatus {
    guard("lv2 ui options get", OPTIONS_ERR_BAD_KEY, || {
        OPTIONS_ERR_BAD_KEY
    })
}

unsafe extern "C" fn options_set(
    handle: *mut c_void,
    options: *const OptionsOption,
) -> OptionsStatus {
    guard("lv2 ui options set", OPTIONS_ERR_BAD_KEY, || {
        // SAFETY: the host's live handle.
        let Some(ui) = (unsafe { ui(handle) }) else {
            return OPTIONS_ERR_BAD_KEY;
        };
        let (scale_key, float, double) = (
            ui.scale_factor,
            ui.urids.numbers.float,
            ui.urids.numbers.double,
        );
        let mut status = OPTIONS_SUCCESS;
        let mut option = options;
        // SAFETY: the host's list, ended by an all-zero option.
        while let Some(entry) = unsafe { option.as_ref() }.filter(|entry| entry.key != 0) {
            option = option.wrapping_add(1);
            // SAFETY: an option's value is `size` bytes of `value_type`.
            let scale = unsafe {
                match (entry.key == scale_key, entry.value_type, entry.size) {
                    (true, kind, 4) if kind == float && !entry.value.is_null() => {
                        Some(f64::from(entry.value.cast::<f32>().read_unaligned()))
                    }
                    (true, kind, 8) if kind == double && !entry.value.is_null() => {
                        Some(entry.value.cast::<f64>().read_unaligned())
                    }
                    _ => None,
                }
            };
            match scale {
                Some(scale) if ui.set_scale(scale) => {}
                Some(_) => status |= OPTIONS_ERR_BAD_VALUE,
                None => status |= OPTIONS_ERR_BAD_KEY,
            }
        }
        status
    })
}

static IDLE: IdleInterface = IdleInterface { idle };

/// The UI's own resize interface: `handle` is the UI's, as the host is told.
struct UiResize(Resize);

// SAFETY: a null handle and a function pointer, immutable.
unsafe impl Sync for UiResize {}

static RESIZE: UiResize = UiResize(Resize {
    handle: std::ptr::null_mut(),
    ui_resize,
});

static OPTIONS: OptionsInterface = OptionsInterface {
    get: options_get,
    set: options_set,
};

unsafe extern "C" fn extension_data(uri: *const c_char) -> *const c_void {
    guard("lv2 ui extension_data", std::ptr::null(), || {
        if uri.is_null() {
            return std::ptr::null();
        }
        // SAFETY: the host's NUL-terminated URI, valid for the call.
        let uri = unsafe { CStr::from_ptr(uri) }.to_bytes_with_nul();
        if uri == IDLE_INTERFACE {
            (&raw const IDLE).cast()
        } else if uri == RESIZE_INTERFACE {
            (&raw const RESIZE.0).cast()
        } else if uri == OPTIONS_INTERFACE {
            (&raw const OPTIONS).cast()
        } else {
            std::ptr::null()
        }
    })
}
