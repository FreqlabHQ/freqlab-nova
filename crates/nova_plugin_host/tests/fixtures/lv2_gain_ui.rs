//! The LV2 gain fixture's user interface, built by `rustc` alone. It makes no window: it
//! keeps the parent it was given, asks the host for 320 × 200 while it is made, records
//! the gain values it is sent, and on its first idle sets the gain to 1.5.

#![allow(clippy::missing_safety_doc)]

use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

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

struct Ui {
    write: Write,
    controller: *mut c_void,
    idles: u32,
}

static DESCRIPTOR: Descriptor = Descriptor {
    uri: c"urn:nova:test:lv2-gain#ui".as_ptr(),
    instantiate,
    cleanup,
    port_event,
    extension_data,
};
static IDLE: Idle = Idle { idle };
static RESIZE: Resize = Resize { handle: std::ptr::null_mut(), ui_resize };
static PARENT: AtomicUsize = AtomicUsize::new(0);
static LAST_GAIN: AtomicU32 = AtomicU32::new(0);
static SIZE: AtomicU32 = AtomicU32::new(0);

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
    Box::into_raw(Box::new(Ui { write, controller, idles: 0 })).cast()
}

unsafe extern "C" fn cleanup(ui: *mut c_void) {
    drop(Box::from_raw(ui as *mut Ui));
}

unsafe extern "C" fn port_event(_: *mut c_void, port: u32, size: u32, protocol: u32, buffer: *const c_void) {
    if port == 2 && size == 4 && protocol == 0 {
        LAST_GAIN.store((*(buffer as *const f32)).to_bits(), Ordering::Relaxed);
    }
}

unsafe extern "C" fn idle(ui: *mut c_void) -> i32 {
    let ui = &mut *(ui as *mut Ui);
    ui.idles += 1;
    if ui.idles == 1 {
        let gain = 1.5_f32;
        (ui.write)(ui.controller, 2, 4, 0, (&gain as *const f32).cast());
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

#[no_mangle]
pub unsafe extern "C" fn lv2ui_descriptor(index: u32) -> *const Descriptor {
    if index == 0 { &DESCRIPTOR } else { std::ptr::null() }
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
