//! The LV2 gain fixture's user interfaces, built by `rustc` alone.
//!
//! `#ui` makes no window: it keeps the parent it was given, asks the host for 320 × 200
//! while it is made, records the gain values it is sent, and on its first idle sets the
//! gain to 1.5 (with a touch before and after) and sends the plugin's `control` port a
//! string atom, "hello". It records what comes back on `notify`, the gain port's index
//! from the port map, whether it reached the plugin's state interface, and the scale
//! factor it was given.
//!
//! `#external` has a window of its own, as an external UI widget: it counts being shown,
//! run and hidden, and on its second run says the user closed it.
//!
//! `#gtk` (Linux) is a Gtk 3 label, from the Gtk the host loaded. At each idle it writes
//! whether its window has the keyboard focus (`1` or `0`) to the file
//! `NOVA_LV2_FIXTURE_FOCUS` names, if set.

#![allow(clippy::missing_safety_doc)]

use std::ffi::{CStr, c_char, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

type Write = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void);

#[repr(C)]
pub struct Feature {
    uri: *const c_char,
    data: *mut c_void,
}

#[repr(C)]
pub struct Descriptor {
    uri: *const c_char,
    instantiate: unsafe extern "C" fn(*const Descriptor, *const c_char, *const c_char, Write, *mut c_void, *mut *mut c_void, *const *const Feature) -> *mut c_void,
    cleanup: unsafe extern "C" fn(*mut c_void),
    port_event: unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void),
    extension_data: unsafe extern "C" fn(*const c_char) -> *const c_void,
}

// SAFETY: immutable static data.
unsafe impl Sync for Descriptor {}

#[repr(C)]
pub struct Resize {
    handle: *mut c_void,
    ui_resize: unsafe extern "C" fn(*mut c_void, i32, i32) -> i32,
}

// SAFETY: immutable static data.
unsafe impl Sync for Resize {}

#[repr(C)]
pub struct Idle {
    idle: unsafe extern "C" fn(*mut c_void) -> i32,
}

#[repr(C)]
struct UridMap {
    handle: *mut c_void,
    map: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

#[repr(C)]
struct PortMap {
    handle: *mut c_void,
    port_index: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

#[repr(C)]
struct Touch {
    handle: *mut c_void,
    touch: unsafe extern "C" fn(*mut c_void, u32, bool),
}

#[repr(C)]
struct DataAccess {
    data_access: unsafe extern "C" fn(*const c_char) -> *const c_void,
}

#[repr(C)]
struct OptionsOption {
    context: u32,
    subject: u32,
    key: u32,
    size: u32,
    value_type: u32,
    value: *const c_void,
}

#[repr(C)]
struct ExternalHost {
    ui_closed: unsafe extern "C" fn(*mut c_void),
    plugin_human_id: *const c_char,
}

#[repr(C)]
struct Widget {
    run: unsafe extern "C" fn(*mut Widget),
    show: unsafe extern "C" fn(*mut Widget),
    hide: unsafe extern "C" fn(*mut Widget),
}

struct Ui {
    write: Write,
    controller: *mut c_void,
    touch: *const Touch,
    event_transfer: u32,
    string: u32,
    idles: u32,
}

/// The external UI: its widget first, as the host calls it with the widget's address.
#[repr(C)]
struct External {
    widget: Widget,
    host: *const ExternalHost,
    controller: *mut c_void,
    runs: u32,
}

static DESCRIPTORS: [Descriptor; 3] = [
    Descriptor {
        uri: c"urn:nova:test:lv2-gain#ui".as_ptr(),
        instantiate,
        cleanup,
        port_event,
        extension_data,
    },
    Descriptor {
        uri: c"urn:nova:test:lv2-gain#external".as_ptr(),
        instantiate: instantiate_external,
        cleanup: cleanup_external,
        port_event: no_port_event,
        extension_data: no_extension_data,
    },
    Descriptor {
        uri: c"urn:nova:test:lv2-gain#gtk".as_ptr(),
        instantiate: instantiate_gtk,
        cleanup: cleanup_gtk,
        port_event: no_port_event,
        extension_data: gtk_extension_data,
    },
];
static IDLE: Idle = Idle { idle };
static RESIZE: Resize = Resize { handle: std::ptr::null_mut(), ui_resize };
static PARENT: AtomicUsize = AtomicUsize::new(0);
static LAST_GAIN: AtomicU32 = AtomicU32::new(0);
static SIZE: AtomicU32 = AtomicU32::new(0);
static GAIN_PORT: AtomicU32 = AtomicU32::new(0);
static REACHED_STATE: AtomicBool = AtomicBool::new(false);
static SCALE: AtomicU32 = AtomicU32::new(0);
static ECHOED: Mutex<Vec<u8>> = Mutex::new(Vec::new());
/// The external UI's shows, runs, hides and cleanups.
static EXTERNAL: [AtomicU32; 4] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];

unsafe fn feature(features: *const *const Feature, uri: &CStr) -> *mut c_void {
    let mut at = features;
    while !at.is_null() && !(*at).is_null() {
        if CStr::from_ptr((**at).uri) == uri {
            return (**at).data;
        }
        at = at.add(1);
    }
    std::ptr::null_mut()
}

unsafe fn map(features: *const *const Feature, uri: &CStr) -> u32 {
    let map = feature(features, c"http://lv2plug.in/ns/ext/urid#map") as *const UridMap;
    if map.is_null() { 0 } else { ((*map).map)((*map).handle, uri.as_ptr()) }
}

unsafe extern "C" fn instantiate(
    _: *const Descriptor,
    _plugin: *const c_char,
    _bundle: *const c_char,
    write: Write,
    controller: *mut c_void,
    _widget: *mut *mut c_void,
    features: *const *const Feature,
) -> *mut c_void {
    PARENT.store(feature(features, c"http://lv2plug.in/ns/extensions/ui#parent") as usize, Ordering::Relaxed);
    let resize = feature(features, c"http://lv2plug.in/ns/extensions/ui#resize") as *const Resize;
    if !resize.is_null() {
        ((*resize).ui_resize)((*resize).handle, 320, 200);
    }
    let ports = feature(features, c"http://lv2plug.in/ns/extensions/ui#portMap") as *const PortMap;
    if !ports.is_null() {
        GAIN_PORT.store(((*ports).port_index)((*ports).handle, c"gain".as_ptr()), Ordering::Relaxed);
    }
    let access = feature(features, c"http://lv2plug.in/ns/ext/data-access") as *const DataAccess;
    if !access.is_null() {
        let state = ((*access).data_access)(c"http://lv2plug.in/ns/ext/state#interface".as_ptr());
        REACHED_STATE.store(!state.is_null(), Ordering::Relaxed);
    }
    let scale_key = map(features, c"http://lv2plug.in/ns/extensions/ui#scaleFactor");
    let mut option = feature(features, c"http://lv2plug.in/ns/ext/options#options") as *const OptionsOption;
    while !option.is_null() && (*option).key != 0 {
        if (*option).key == scale_key {
            SCALE.store((*((*option).value as *const f32)).to_bits(), Ordering::Relaxed);
        }
        option = option.add(1);
    }
    Box::into_raw(Box::new(Ui {
        write,
        controller,
        touch: feature(features, c"http://lv2plug.in/ns/extensions/ui#touch") as *const Touch,
        event_transfer: map(features, c"http://lv2plug.in/ns/ext/atom#eventTransfer"),
        string: map(features, c"http://lv2plug.in/ns/ext/atom#String"),
        idles: 0,
    }))
    .cast()
}

unsafe extern "C" fn cleanup(ui: *mut c_void) {
    drop(Box::from_raw(ui as *mut Ui));
}

unsafe extern "C" fn port_event(ui: *mut c_void, port: u32, size: u32, protocol: u32, buffer: *const c_void) {
    let ui = &*(ui as *const Ui);
    if port == 2 && size == 4 && protocol == 0 {
        LAST_GAIN.store((*(buffer as *const f32)).to_bits(), Ordering::Relaxed);
    } else if port == 6 && protocol == ui.event_transfer && size >= 8 {
        let header = buffer as *const u32;
        if *header.add(1) == ui.string {
            let body = std::slice::from_raw_parts((buffer as *const u8).add(8), *header as usize);
            *ECHOED.lock().unwrap_or_else(|poison| poison.into_inner()) = body.to_vec();
        }
    }
}

unsafe extern "C" fn idle(ui: *mut c_void) -> i32 {
    let ui = &mut *(ui as *mut Ui);
    ui.idles += 1;
    if ui.idles == 1 {
        let gain = 1.5_f32;
        if !ui.touch.is_null() {
            ((*ui.touch).touch)((*ui.touch).handle, 2, true);
        }
        (ui.write)(ui.controller, 2, 4, 0, (&gain as *const f32).cast());
        if !ui.touch.is_null() {
            ((*ui.touch).touch)((*ui.touch).handle, 2, false);
        }
        // An atom: its body's size and type, then the body, 8-byte aligned.
        let mut atom = [0_u64; 2];
        let bytes = atom.as_mut_ptr() as *mut u8;
        *(bytes as *mut u32) = 6;
        *(bytes as *mut u32).add(1) = ui.string;
        std::ptr::copy_nonoverlapping(b"hello\0".as_ptr(), bytes.add(8), 6);
        (ui.write)(ui.controller, 5, 14, ui.event_transfer, atom.as_ptr().cast());
    }
    0
}

unsafe extern "C" fn ui_resize(_: *mut c_void, width: i32, height: i32) -> i32 {
    SIZE.store((width as u32) << 16 | height as u32, Ordering::Relaxed);
    0
}

unsafe extern "C" fn extension_data(uri: *const c_char) -> *const c_void {
    let uri = CStr::from_ptr(uri);
    if uri == c"http://lv2plug.in/ns/extensions/ui#idleInterface" {
        (&IDLE as *const Idle).cast()
    } else if uri == c"http://lv2plug.in/ns/extensions/ui#resize" {
        (&RESIZE as *const Resize).cast()
    } else {
        std::ptr::null()
    }
}

unsafe extern "C" fn instantiate_external(
    _: *const Descriptor,
    _plugin: *const c_char,
    _bundle: *const c_char,
    _write: Write,
    controller: *mut c_void,
    widget: *mut *mut c_void,
    features: *const *const Feature,
) -> *mut c_void {
    let host = feature(features, c"http://kxstudio.sf.net/ns/lv2ext/external-ui#Host") as *const ExternalHost;
    if host.is_null() {
        return std::ptr::null_mut();
    }
    let external = Box::into_raw(Box::new(External {
        widget: Widget { run, show, hide },
        host,
        controller,
        runs: 0,
    }));
    *widget = external.cast();
    external.cast()
}

unsafe extern "C" fn show(_: *mut Widget) {
    EXTERNAL[0].fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn run(widget: *mut Widget) {
    EXTERNAL[1].fetch_add(1, Ordering::Relaxed);
    let external = &mut *(widget as *mut External);
    external.runs += 1;
    if external.runs == 2 {
        ((*external.host).ui_closed)(external.controller);
    }
}

unsafe extern "C" fn hide(_: *mut Widget) {
    EXTERNAL[2].fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn cleanup_external(ui: *mut c_void) {
    EXTERNAL[3].fetch_add(1, Ordering::Relaxed);
    drop(Box::from_raw(ui as *mut External));
}

#[cfg(target_os = "linux")]
extern "C" {
    fn dlopen(name: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
}

/// A label from the Gtk 3 the host loaded (the library a Gtk UI links to, in a real one).
#[cfg(target_os = "linux")]
unsafe fn gtk_label() -> *mut c_void {
    const RTLD_NOW: i32 = 2;
    let gtk = dlopen(c"libgtk-3.so.0".as_ptr(), RTLD_NOW);
    let new_label = if gtk.is_null() { gtk } else { dlsym(gtk, c"gtk_label_new".as_ptr()) };
    if new_label.is_null() {
        return std::ptr::null_mut();
    }
    let new_label: unsafe extern "C" fn(*const c_char) -> *mut c_void = std::mem::transmute(new_label);
    new_label(c"Nova LV2 Gtk".as_ptr())
}

#[cfg(not(target_os = "linux"))]
unsafe fn gtk_label() -> *mut c_void {
    std::ptr::null_mut()
}

unsafe extern "C" fn instantiate_gtk(
    _: *const Descriptor,
    _plugin: *const c_char,
    _bundle: *const c_char,
    _write: Write,
    _controller: *mut c_void,
    widget: *mut *mut c_void,
    _features: *const *const Feature,
) -> *mut c_void {
    let label = gtk_label();
    if label.is_null() {
        return std::ptr::null_mut();
    }
    *widget = label;
    Box::into_raw(Box::new(label)).cast()
}

unsafe extern "C" fn cleanup_gtk(ui: *mut c_void) {
    drop(Box::from_raw(ui as *mut *mut c_void));
}

static GTK_IDLE: Idle = Idle { idle: gtk_idle };

unsafe extern "C" fn gtk_extension_data(uri: *const c_char) -> *const c_void {
    if CStr::from_ptr(uri) == c"http://lv2plug.in/ns/extensions/ui#idleInterface" {
        (&GTK_IDLE as *const Idle).cast()
    } else {
        std::ptr::null()
    }
}

unsafe extern "C" fn gtk_idle(ui: *mut c_void) -> i32 {
    let label = *(ui as *mut *mut c_void);
    if let Some(path) = std::env::var_os("NOVA_LV2_FIXTURE_FOCUS") {
        let focused = gtk_has_focus(label);
        let _ = std::fs::write(path, if focused { "1" } else { "0" });
    }
    0
}

/// Whether the label's window (the host's plug) has the keyboard focus.
#[cfg(target_os = "linux")]
unsafe fn gtk_has_focus(label: *mut c_void) -> bool {
    const RTLD_NOW: i32 = 2;
    let gtk = dlopen(c"libgtk-3.so.0".as_ptr(), RTLD_NOW);
    if gtk.is_null() {
        return false;
    }
    let toplevel = dlsym(gtk, c"gtk_widget_get_toplevel".as_ptr());
    let focus = dlsym(gtk, c"gtk_window_has_toplevel_focus".as_ptr());
    if toplevel.is_null() || focus.is_null() {
        return false;
    }
    let toplevel: unsafe extern "C" fn(*mut c_void) -> *mut c_void = std::mem::transmute(toplevel);
    let focus: unsafe extern "C" fn(*mut c_void) -> i32 = std::mem::transmute(focus);
    focus(toplevel(label)) != 0
}

#[cfg(not(target_os = "linux"))]
unsafe fn gtk_has_focus(_: *mut c_void) -> bool {
    false
}

unsafe extern "C" fn no_port_event(_: *mut c_void, _: u32, _: u32, _: u32, _: *const c_void) {}

unsafe extern "C" fn no_extension_data(_: *const c_char) -> *const c_void {
    std::ptr::null()
}

#[no_mangle]
pub unsafe extern "C" fn lv2ui_descriptor(index: u32) -> *const Descriptor {
    DESCRIPTORS.get(index as usize).map_or(std::ptr::null(), |descriptor| descriptor as *const Descriptor)
}

/// Test hook: the parent the last UI was given, the last gain it was sent, and the size
/// the host last gave it (width in the high half).
#[no_mangle]
pub extern "C" fn nova_fixture_ui_seen(parent: *mut usize, gain: *mut f32, size: *mut u32) {
    unsafe {
        *parent = PARENT.load(Ordering::Relaxed);
        *gain = f32::from_bits(LAST_GAIN.load(Ordering::Relaxed));
        *size = SIZE.load(Ordering::Relaxed);
    }
}

/// Test hook: the gain port's index from the port map, whether the plugin's state
/// interface was reached, the scale factor given, and the string that came back on
/// `notify` (its length; the bytes into `echoed`, up to 16).
#[no_mangle]
pub extern "C" fn nova_fixture_ui_protocol(gain_port: *mut u32, state: *mut bool, scale: *mut f32, echoed: *mut u8) -> usize {
    let bytes = ECHOED.lock().unwrap_or_else(|poison| poison.into_inner());
    unsafe {
        *gain_port = GAIN_PORT.load(Ordering::Relaxed);
        *state = REACHED_STATE.load(Ordering::Relaxed);
        *scale = f32::from_bits(SCALE.load(Ordering::Relaxed));
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), echoed, bytes.len().min(16));
    }
    bytes.len()
}

/// Test hook: how many times the external UI was shown, run, hidden and ended.
#[no_mangle]
pub extern "C" fn nova_fixture_external_seen(counts: *mut [u32; 4]) {
    unsafe {
        for (at, count) in EXTERNAL.iter().enumerate() {
            (*counts)[at] = count.load(Ordering::Relaxed);
        }
    }
}
