//! Two CLAP plugins whose editors are plain views of known sizes, for the rack's editor
//! sizing tests (macOS):
//!
//! - `com.freqlab.test.fixed-editor`: 400 × 300, not resizable.
//! - `com.freqlab.test.resizing-editor`: 300 × 200, resizable (at least 200 × 150), with a
//!   "Zoom" parameter: setting it above 0.5 makes the editor ask its host for 600 × 450,
//!   as a plugin's own zoom menu would.
//!
//! No audio ports; `process` only reads parameter events.

#![allow(
    clippy::missing_safety_doc,
    reason = "the unsafe functions are CLAP's callbacks, whose contract is the CLAP ABI"
)]

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_VALUE, clap_event_param_value, clap_input_events,
    clap_output_events,
};
use clap_sys::ext::gui::{
    CLAP_EXT_GUI, clap_gui_resize_hints, clap_host_gui, clap_plugin_gui, clap_window,
};
use clap_sys::ext::params::{
    CLAP_EXT_PARAMS, CLAP_PARAM_IS_AUTOMATABLE, clap_param_info, clap_plugin_params,
};
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{CLAP_PROCESS_CONTINUE, clap_process, clap_process_status};
use clap_sys::version::CLAP_VERSION;

struct Descriptor(clap_plugin_descriptor);
// SAFETY: static strings only.
unsafe impl Sync for Descriptor {}

const FEATURES: [*const c_char; 2] = [c"audio-effect".as_ptr(), ptr::null()];
struct Features([*const c_char; 2]);
// SAFETY: static strings only.
unsafe impl Sync for Features {}
static FEATURE_LIST: Features = Features(FEATURES);

const fn descriptor(id: &'static CStr, name: &'static CStr) -> Descriptor {
    Descriptor(clap_plugin_descriptor {
        clap_version: CLAP_VERSION,
        id: id.as_ptr(),
        name: name.as_ptr(),
        vendor: c"Freqlab".as_ptr(),
        url: c"".as_ptr(),
        manual_url: c"".as_ptr(),
        support_url: c"".as_ptr(),
        version: c"1.0.0".as_ptr(),
        description: c"".as_ptr(),
        features: FEATURE_LIST.0.as_ptr(),
    })
}

static FIXED: Descriptor = descriptor(c"com.freqlab.test.fixed-editor", c"Fixed Editor");
static RESIZING: Descriptor = descriptor(c"com.freqlab.test.resizing-editor", c"Resizing Editor");

struct Plugin {
    plugin: clap_plugin,
    host: *const clap_host,
    resizable: bool,
    size: Cell<(u32, u32)>,
    view: Cell<*mut c_void>,
    zoom: AtomicBool,
    zoomed: Cell<bool>,
}

unsafe fn this<'a>(plugin: *const clap_plugin) -> &'a Plugin {
    // SAFETY: plugin_data is the Plugin that owns `plugin`.
    unsafe { &*((*plugin).plugin_data as *const Plugin) }
}

unsafe extern "C" fn init(_: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    // SAFETY: created by Box::into_raw in create_plugin.
    let plugin = unsafe { Box::from_raw((*plugin).plugin_data as *mut Plugin) };
    view::remove(plugin.view.get());
}

unsafe extern "C" fn activate(_: *const clap_plugin, _: f64, _: u32, _: u32) -> bool {
    true
}
unsafe extern "C" fn deactivate(_: *const clap_plugin) {}
unsafe extern "C" fn start_processing(_: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn stop_processing(_: *const clap_plugin) {}
unsafe extern "C" fn reset(_: *const clap_plugin) {}

/// A zoom above 0.5 asks for the big editor at the next main-thread callback.
unsafe fn read_events(plugin: &Plugin, events: *const clap_input_events) {
    // SAFETY: the host's event list, valid during the call.
    let events = unsafe { &*events };
    let (Some(size), Some(get)) = (events.size, events.get) else {
        return;
    };
    // SAFETY: the list's own function, on the list.
    let count = unsafe { size(events) };
    for index in 0..count {
        // SAFETY: an index below size.
        let header = unsafe { get(events, index) };
        // SAFETY: a header the host gave.
        if header.is_null() || unsafe { (*header).space_id } != CLAP_CORE_EVENT_SPACE_ID {
            continue;
        }
        // SAFETY: as above.
        if unsafe { (*header).type_ } == CLAP_EVENT_PARAM_VALUE {
            // SAFETY: a param-value event.
            let value = unsafe { (*(header as *const clap_event_param_value)).value };
            if value > 0.5 && !plugin.zoom.swap(true, Ordering::AcqRel) {
                // SAFETY: the host's request_callback is thread-safe.
                unsafe {
                    if let Some(request) = (*plugin.host).request_callback {
                        request(plugin.host);
                    }
                }
            }
        }
    }
}

unsafe extern "C" fn process(
    plugin: *const clap_plugin,
    process: *const clap_process,
) -> clap_process_status {
    // SAFETY: the host's process data.
    unsafe { read_events(this(plugin), (*process).in_events) };
    CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn on_main_thread(plugin: *const clap_plugin) {
    // SAFETY: main thread.
    let plugin = unsafe { this(plugin) };
    if plugin.zoom.load(Ordering::Acquire) && !plugin.zoomed.replace(true) {
        // SAFETY: the host's gui extension, asked on the main thread.
        unsafe {
            let gui = (*plugin.host)
                .get_extension
                .map_or(ptr::null(), |get| get(plugin.host, CLAP_EXT_GUI.as_ptr()))
                as *const clap_host_gui;
            if let Some(request) = gui.as_ref().and_then(|gui| gui.request_resize) {
                request(plugin.host, 600, 450);
            }
        }
    }
}

unsafe extern "C" fn params_count(plugin: *const clap_plugin) -> u32 {
    // SAFETY: a live plugin.
    u32::from(unsafe { this(plugin) }.resizable)
}

unsafe extern "C" fn params_info(
    plugin: *const clap_plugin,
    index: u32,
    info: *mut clap_param_info,
) -> bool {
    // SAFETY: a live plugin; `info` is the host's.
    if index != 0 || !unsafe { this(plugin) }.resizable {
        return false;
    }
    let mut name = [0; 256];
    for (to, from) in name.iter_mut().zip(b"Zoom") {
        *to = *from as c_char;
    }
    // SAFETY: the host's out pointer.
    unsafe {
        *info = clap_param_info {
            id: 1,
            flags: CLAP_PARAM_IS_AUTOMATABLE,
            cookie: ptr::null_mut(),
            name,
            module: [0; 1024],
            min_value: 0.0,
            max_value: 1.0,
            default_value: 0.0,
        };
    }
    true
}

unsafe extern "C" fn params_value(
    plugin: *const clap_plugin,
    id: clap_id,
    value: *mut f64,
) -> bool {
    // SAFETY: a live plugin; the host's out pointer.
    unsafe {
        if id != 1 || !this(plugin).resizable {
            return false;
        }
        *value = f64::from(u8::from(this(plugin).zoom.load(Ordering::Acquire)));
    }
    true
}

unsafe extern "C" fn params_text(
    _: *const clap_plugin,
    _: clap_id,
    _: f64,
    _: *mut c_char,
    _: u32,
) -> bool {
    false
}
unsafe extern "C" fn params_parse(
    _: *const clap_plugin,
    _: clap_id,
    _: *const c_char,
    _: *mut f64,
) -> bool {
    false
}
unsafe extern "C" fn params_flush(
    plugin: *const clap_plugin,
    events: *const clap_input_events,
    _: *const clap_output_events,
) {
    // SAFETY: the host's events.
    unsafe { read_events(this(plugin), events) };
}

static PARAMS: clap_plugin_params = clap_plugin_params {
    count: Some(params_count),
    get_info: Some(params_info),
    get_value: Some(params_value),
    value_to_text: Some(params_text),
    text_to_value: Some(params_parse),
    flush: Some(params_flush),
};

unsafe extern "C" fn gui_supported(
    _: *const clap_plugin,
    api: *const c_char,
    floating: bool,
) -> bool {
    // SAFETY: a NUL-terminated API name.
    !floating && unsafe { CStr::from_ptr(api) } == view::API
}
unsafe extern "C" fn gui_preferred(
    _: *const clap_plugin,
    api: *mut *const c_char,
    floating: *mut bool,
) -> bool {
    // SAFETY: the host's out pointers.
    unsafe {
        *api = view::API.as_ptr();
        *floating = false;
    }
    true
}
unsafe extern "C" fn gui_create(_: *const clap_plugin, _: *const c_char, floating: bool) -> bool {
    !floating
}
unsafe extern "C" fn gui_destroy(plugin: *const clap_plugin) {
    // SAFETY: main thread.
    let plugin = unsafe { this(plugin) };
    view::remove(plugin.view.replace(ptr::null_mut()));
}
unsafe extern "C" fn gui_scale(_: *const clap_plugin, _: f64) -> bool {
    false
}
unsafe extern "C" fn gui_get_size(
    plugin: *const clap_plugin,
    width: *mut u32,
    height: *mut u32,
) -> bool {
    // SAFETY: main thread; the host's out pointers.
    unsafe {
        let (w, h) = this(plugin).size.get();
        *width = w;
        *height = h;
    }
    true
}
unsafe extern "C" fn gui_can_resize(plugin: *const clap_plugin) -> bool {
    // SAFETY: a live plugin.
    unsafe { this(plugin) }.resizable
}
unsafe extern "C" fn gui_hints(
    plugin: *const clap_plugin,
    hints: *mut clap_gui_resize_hints,
) -> bool {
    // SAFETY: a live plugin; the host's out pointer.
    unsafe {
        let resizable = this(plugin).resizable;
        *hints = clap_gui_resize_hints {
            can_resize_horizontally: resizable,
            can_resize_vertically: resizable,
            preserve_aspect_ratio: false,
            aspect_ratio_width: 0,
            aspect_ratio_height: 0,
        };
    }
    true
}
unsafe extern "C" fn gui_adjust(
    plugin: *const clap_plugin,
    width: *mut u32,
    height: *mut u32,
) -> bool {
    // SAFETY: a live plugin; the host's in/out pointers.
    unsafe {
        if !this(plugin).resizable {
            return false;
        }
        *width = (*width).max(200);
        *height = (*height).max(150);
    }
    true
}
unsafe extern "C" fn gui_set_size(plugin: *const clap_plugin, width: u32, height: u32) -> bool {
    // SAFETY: main thread.
    let plugin = unsafe { this(plugin) };
    if !plugin.resizable && (width, height) != plugin.size.get() {
        return false;
    }
    plugin.size.set((width, height));
    view::resize(plugin.view.get(), width, height);
    true
}
unsafe extern "C" fn gui_set_parent(
    plugin: *const clap_plugin,
    window: *const clap_window,
) -> bool {
    // SAFETY: main thread; the host's window, of the platform's API (the only one this
    // editor takes).
    let (plugin, parent) = unsafe { (this(plugin), view::parent(&*window)) };
    let (width, height) = plugin.size.get();
    plugin.view.set(view::add(parent, width, height));
    !plugin.view.get().is_null()
}
unsafe extern "C" fn gui_transient(_: *const clap_plugin, _: *const clap_window) -> bool {
    false
}
unsafe extern "C" fn gui_title(_: *const clap_plugin, _: *const c_char) {}
unsafe extern "C" fn gui_show(_: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn gui_hide(_: *const clap_plugin) -> bool {
    true
}

static GUI: clap_plugin_gui = clap_plugin_gui {
    is_api_supported: Some(gui_supported),
    get_preferred_api: Some(gui_preferred),
    create: Some(gui_create),
    destroy: Some(gui_destroy),
    set_scale: Some(gui_scale),
    get_size: Some(gui_get_size),
    can_resize: Some(gui_can_resize),
    get_resize_hints: Some(gui_hints),
    adjust_size: Some(gui_adjust),
    set_size: Some(gui_set_size),
    set_parent: Some(gui_set_parent),
    set_transient: Some(gui_transient),
    suggest_title: Some(gui_title),
    show: Some(gui_show),
    hide: Some(gui_hide),
};

unsafe extern "C" fn get_extension(_: *const clap_plugin, id: *const c_char) -> *const c_void {
    // SAFETY: a NUL-terminated extension ID.
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_GUI {
        &GUI as *const _ as *const c_void
    } else if id == CLAP_EXT_PARAMS {
        &PARAMS as *const _ as *const c_void
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn factory_count(_: *const clap_plugin_factory) -> u32 {
    2
}

unsafe extern "C" fn factory_descriptor(
    _: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    match index {
        0 => &FIXED.0,
        1 => &RESIZING.0,
        _ => ptr::null(),
    }
}

unsafe extern "C" fn create_plugin(
    _: *const clap_plugin_factory,
    host: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    // SAFETY: a NUL-terminated plugin ID.
    let id = unsafe { CStr::from_ptr(id) };
    let (descriptor, resizable, size) = if id == c"com.freqlab.test.fixed-editor" {
        (&FIXED.0, false, (400, 300))
    } else if id == c"com.freqlab.test.resizing-editor" {
        (&RESIZING.0, true, (300, 200))
    } else {
        return ptr::null();
    };
    let plugin = Box::into_raw(Box::new(Plugin {
        plugin: clap_plugin {
            desc: descriptor,
            plugin_data: ptr::null_mut(),
            init: Some(init),
            destroy: Some(destroy),
            activate: Some(activate),
            deactivate: Some(deactivate),
            start_processing: Some(start_processing),
            stop_processing: Some(stop_processing),
            reset: Some(reset),
            process: Some(process),
            get_extension: Some(get_extension),
            on_main_thread: Some(on_main_thread),
        },
        host,
        resizable,
        size: Cell::new(size),
        view: Cell::new(ptr::null_mut()),
        zoom: AtomicBool::new(false),
        zoomed: Cell::new(false),
    }));
    // SAFETY: just made.
    unsafe {
        (*plugin).plugin.plugin_data = plugin as *mut c_void;
        &(*plugin).plugin
    }
}

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(factory_count),
    get_plugin_descriptor: Some(factory_descriptor),
    create_plugin: Some(create_plugin),
};

unsafe extern "C" fn entry_init(_: *const c_char) -> bool {
    true
}
unsafe extern "C" fn entry_deinit() {}
unsafe extern "C" fn entry_factory(id: *const c_char) -> *const c_void {
    // SAFETY: a NUL-terminated factory ID.
    if unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        &FACTORY as *const _ as *const c_void
    } else {
        ptr::null()
    }
}

#[unsafe(no_mangle)]
/// The CLAP entry point.
pub static clap_entry: clap_plugin_entry = clap_plugin_entry {
    clap_version: CLAP_VERSION,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(entry_factory),
};

/// The editor: an empty NSView of the editor's size in the host's view.
#[cfg(target_os = "macos")]
mod view {
    use std::ffi::{CStr, c_void};

    use clap_sys::ext::gui::{CLAP_WINDOW_API_COCOA, clap_window};
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::NSView;
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    pub(super) const API: &CStr = CLAP_WINDOW_API_COCOA;

    /// # Safety
    ///
    /// `window` is a Cocoa window.
    pub(super) unsafe fn parent(window: &clap_window) -> *mut c_void {
        // SAFETY: a Cocoa window, as the caller promises.
        unsafe { window.specific.cocoa }
    }

    pub(super) fn add(parent: *mut c_void, width: u32, height: u32) -> *mut c_void {
        let Some(mtm) = MainThreadMarker::new() else {
            return std::ptr::null_mut();
        };
        // SAFETY: the host's NSView.
        let Some(parent) = (unsafe { Retained::retain(parent as *mut NSView) }) else {
            return std::ptr::null_mut();
        };
        let frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(f64::from(width), f64::from(height)),
        );
        let view = NSView::initWithFrame(mtm.alloc(), frame);
        parent.addSubview(&view);
        Retained::into_raw(view) as *mut c_void
    }

    pub(super) fn resize(view: *mut c_void, width: u32, height: u32) {
        // SAFETY: the view `add` made, or null.
        if let Some(view) = unsafe { (view as *mut NSView).as_ref() } {
            view.setFrameSize(NSSize::new(f64::from(width), f64::from(height)));
        }
    }

    pub(super) fn remove(view: *mut c_void) {
        // SAFETY: the view `add` made (owned here), or null.
        if let Some(view) = unsafe { Retained::from_raw(view as *mut NSView) } {
            view.removeFromSuperview();
        }
    }
}

/// The editor: an empty child window of the editor's size in the host's window.
#[cfg(windows)]
mod view {
    use std::ffi::{CStr, c_void};

    use clap_sys::ext::gui::{CLAP_WINDOW_API_WIN32, clap_window};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, IsWindow, MoveWindow, WS_CHILD, WS_VISIBLE,
    };

    pub(super) const API: &CStr = CLAP_WINDOW_API_WIN32;

    /// # Safety
    ///
    /// `window` is a Win32 window.
    pub(super) unsafe fn parent(window: &clap_window) -> *mut c_void {
        // SAFETY: a Win32 window, as the caller promises.
        unsafe { window.specific.win32 }
    }

    pub(super) fn add(parent: *mut c_void, width: u32, height: u32) -> *mut c_void {
        let class: Vec<u16> = "STATIC".encode_utf16().chain(Some(0)).collect();
        // SAFETY: the host's window; a NUL-terminated system class name.
        unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                width as i32,
                height as i32,
                parent as HWND,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        }
    }

    pub(super) fn resize(view: *mut c_void, width: u32, height: u32) {
        if !view.is_null() {
            // SAFETY: the window `add` made.
            unsafe { MoveWindow(view as HWND, 0, 0, width as i32, height as i32, 1) };
        }
    }

    pub(super) fn remove(view: *mut c_void) {
        // SAFETY: the window `add` made, destroyed if it still exists.
        unsafe {
            if !view.is_null() && IsWindow(view as HWND) != 0 {
                DestroyWindow(view as HWND);
            }
        }
    }
}

/// The editor: an empty X11 child window of the editor's size in the host's window, on a
/// display connection of its own.
#[cfg(target_os = "linux")]
mod view {
    use std::ffi::{CStr, c_void};

    use clap_sys::ext::gui::{CLAP_WINDOW_API_X11, clap_window};
    use x11_dl::xlib::{self, Xlib};

    pub(super) const API: &CStr = CLAP_WINDOW_API_X11;

    struct View {
        xlib: Xlib,
        display: *mut xlib::Display,
        window: xlib::Window,
    }

    /// # Safety
    ///
    /// `window` is an X11 window.
    pub(super) unsafe fn parent(window: &clap_window) -> *mut c_void {
        // SAFETY: an X11 window, as the caller promises; its ID travels as a pointer here.
        unsafe { window.specific.x11 as usize as *mut c_void }
    }

    pub(super) fn add(parent: *mut c_void, width: u32, height: u32) -> *mut c_void {
        let Ok(xlib) = Xlib::open() else {
            return std::ptr::null_mut();
        };
        // SAFETY: null opens the host's display; the window is made in the host's.
        unsafe {
            let display = (xlib.XOpenDisplay)(std::ptr::null());
            if display.is_null() {
                return std::ptr::null_mut();
            }
            let window = (xlib.XCreateSimpleWindow)(
                display,
                parent as usize as xlib::Window,
                0,
                0,
                width.max(1),
                height.max(1),
                0,
                0,
                0,
            );
            (xlib.XMapWindow)(display, window);
            (xlib.XFlush)(display);
            Box::into_raw(Box::new(View {
                xlib,
                display,
                window,
            }))
            .cast()
        }
    }

    pub(super) fn resize(view: *mut c_void, width: u32, height: u32) {
        // SAFETY: the view `add` made, or null.
        if let Some(view) = unsafe { (view as *const View).as_ref() } {
            // SAFETY: the view's own connection and window.
            unsafe {
                (view.xlib.XResizeWindow)(view.display, view.window, width.max(1), height.max(1));
                (view.xlib.XFlush)(view.display);
            }
        }
    }

    pub(super) fn remove(view: *mut c_void) {
        if view.is_null() {
            return;
        }
        // SAFETY: the view `add` made, owned here.
        let view = unsafe { Box::from_raw(view as *mut View) };
        // SAFETY: the view's own connection and window, closed after.
        unsafe {
            (view.xlib.XDestroyWindow)(view.display, view.window);
            (view.xlib.XCloseDisplay)(view.display);
        }
    }
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
mod view {
    use std::ffi::{CStr, c_void};

    use clap_sys::ext::gui::clap_window;

    pub(super) const API: &CStr = c"none";
    pub(super) unsafe fn parent(_: &clap_window) -> *mut c_void {
        std::ptr::null_mut()
    }
    pub(super) fn add(_: *mut c_void, _: u32, _: u32) -> *mut c_void {
        std::ptr::null_mut()
    }
    pub(super) fn resize(_: *mut c_void, _: u32, _: u32) {}
    pub(super) fn remove(_: *mut c_void) {}
}
