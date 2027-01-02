//! A small LV2 plugin with CV ports for the host's tests, built by `rustc` alone.
//!
//! Ports, their indices mixing CV with audio: 0 CV in, 1 audio in, 2 CV out, 3 audio out.
//! The audio passes through; the CV output is the CV input doubled.

#![allow(clippy::missing_safety_doc)]

use std::ffi::{c_char, c_void};

#[repr(C)]
pub struct Descriptor {
    uri: *const c_char,
    instantiate: unsafe extern "C" fn(*const Descriptor, f64, *const c_char, *const *const c_void) -> *mut c_void,
    connect_port: unsafe extern "C" fn(*mut c_void, u32, *mut c_void),
    activate: unsafe extern "C" fn(*mut c_void),
    run: unsafe extern "C" fn(*mut c_void, u32),
    deactivate: unsafe extern "C" fn(*mut c_void),
    cleanup: unsafe extern "C" fn(*mut c_void),
    extension_data: unsafe extern "C" fn(*const c_char) -> *const c_void,
}

// SAFETY: the descriptor is immutable, static data.
unsafe impl Sync for Descriptor {}

static DESCRIPTOR: Descriptor = Descriptor {
    uri: c"urn:nova:test:lv2-cv".as_ptr(),
    instantiate,
    connect_port,
    activate,
    run,
    deactivate,
    cleanup,
    extension_data,
};

struct Cv {
    ports: [*mut f32; 4],
}

unsafe extern "C" fn instantiate(_: *const Descriptor, _: f64, _: *const c_char, _: *const *const c_void) -> *mut c_void {
    Box::into_raw(Box::new(Cv { ports: [std::ptr::null_mut(); 4] })).cast()
}

unsafe extern "C" fn connect_port(handle: *mut c_void, port: u32, data: *mut c_void) {
    let cv = unsafe { &mut *handle.cast::<Cv>() };
    if let Some(slot) = cv.ports.get_mut(port as usize) {
        *slot = data.cast();
    }
}

unsafe extern "C" fn activate(_: *mut c_void) {}

unsafe extern "C" fn run(handle: *mut c_void, frames: u32) {
    let cv = unsafe { &*handle.cast::<Cv>() };
    let frames = frames as usize;
    let [cv_in, audio_in, cv_out, audio_out] = cv.ports;
    if cv.ports.iter().any(|port| port.is_null()) {
        return;
    }
    for frame in 0..frames {
        unsafe {
            *cv_out.add(frame) = *cv_in.add(frame) * 2.0;
            *audio_out.add(frame) = *audio_in.add(frame);
        }
    }
}

unsafe extern "C" fn deactivate(_: *mut c_void) {}

unsafe extern "C" fn cleanup(handle: *mut c_void) {
    drop(unsafe { Box::from_raw(handle.cast::<Cv>()) });
}

unsafe extern "C" fn extension_data(_: *const c_char) -> *const c_void {
    std::ptr::null()
}

#[no_mangle]
pub unsafe extern "C" fn lv2_descriptor(index: u32) -> *const Descriptor {
    if index == 0 { &DESCRIPTOR } else { std::ptr::null() }
}
