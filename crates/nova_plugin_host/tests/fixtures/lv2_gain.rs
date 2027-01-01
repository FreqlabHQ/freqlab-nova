//! A small LV2 plugin for the host's tests, built by `rustc` alone: a mono gain with a
//! latency it reports (and delays by), which requires URID mapping and reads its sample
//! rate from the host's options.
//!
//! Ports: 0 audio in, 1 audio out, 2 control `gain` (a factor), 3 control `delay`
//! (frames), 4 control out `latency`.

#![allow(clippy::missing_safety_doc)]

use std::ffi::{CStr, c_char, c_void};

#[repr(C)]
pub struct Descriptor {
    uri: *const c_char,
    instantiate: unsafe extern "C" fn(*const Descriptor, f64, *const c_char, *const *const Feature) -> *mut c_void,
    connect_port: unsafe extern "C" fn(*mut c_void, u32, *mut c_void),
    activate: unsafe extern "C" fn(*mut c_void),
    run: unsafe extern "C" fn(*mut c_void, u32),
    deactivate: unsafe extern "C" fn(*mut c_void),
    cleanup: unsafe extern "C" fn(*mut c_void),
    extension_data: unsafe extern "C" fn(*const c_char) -> *const c_void,
}

// SAFETY: the descriptor is immutable, static data.
unsafe impl Sync for Descriptor {}

#[repr(C)]
pub struct Feature {
    uri: *const c_char,
    data: *mut c_void,
}

#[repr(C)]
struct UridMap {
    handle: *mut c_void,
    map: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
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

const MAX_DELAY: usize = 4096;

struct Gain {
    ports: [*mut f32; 5],
    line: Vec<f32>,
    write: usize,
}

static DESCRIPTOR: Descriptor = Descriptor {
    uri: c"urn:nova:test:lv2-gain".as_ptr(),
    instantiate,
    connect_port,
    activate,
    run,
    deactivate,
    cleanup,
    extension_data,
};

static LAST_RATE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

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
    _rate: f64,
    _bundle: *const c_char,
    features: *const *const Feature,
) -> *mut c_void {
    let map = feature(features, c"http://lv2plug.in/ns/ext/urid#map") as *const UridMap;
    if map.is_null() {
        // A required feature is missing: no instance.
        return std::ptr::null_mut();
    }
    let sample_rate_key = ((*map).map)((*map).handle, c"http://lv2plug.in/ns/ext/parameters#sampleRate".as_ptr());
    let mut option_rate = 0.0;
    let mut option = feature(features, c"http://lv2plug.in/ns/ext/options#options") as *const OptionsOption;
    while !option.is_null() && (*option).key != 0 {
        if (*option).key == sample_rate_key {
            option_rate = *((*option).value as *const f32);
        }
        option = option.add(1);
    }
    LAST_RATE.store(option_rate.to_bits(), std::sync::atomic::Ordering::Relaxed);
    Box::into_raw(Box::new(Gain {
        ports: [std::ptr::null_mut(); 5],
        line: vec![0.0; MAX_DELAY],
        write: 0,
    }))
    .cast()
}

unsafe extern "C" fn connect_port(handle: *mut c_void, port: u32, data: *mut c_void) {
    let gain = &mut *(handle as *mut Gain);
    if let Some(slot) = gain.ports.get_mut(port as usize) {
        *slot = data.cast();
    }
}

unsafe extern "C" fn activate(handle: *mut c_void) {
    let gain = &mut *(handle as *mut Gain);
    gain.line.fill(0.0);
}

unsafe extern "C" fn run(handle: *mut c_void, frames: u32) {
    let gain = &mut *(handle as *mut Gain);
    let [input, output, factor, delay, latency] = gain.ports;
    if input.is_null() || output.is_null() || factor.is_null() || delay.is_null() {
        return;
    }
    let delay = (*delay).clamp(0.0, (MAX_DELAY - 1) as f32) as usize;
    if !latency.is_null() {
        *latency = delay as f32;
    }
    for frame in 0..frames as usize {
        gain.line[gain.write] = *input.add(frame);
        let read = (gain.write + MAX_DELAY - delay) % MAX_DELAY;
        *output.add(frame) = gain.line[read] * *factor;
        gain.write = (gain.write + 1) % MAX_DELAY;
    }
}

unsafe extern "C" fn deactivate(_: *mut c_void) {}

unsafe extern "C" fn cleanup(handle: *mut c_void) {
    drop(Box::from_raw(handle as *mut Gain));
}

unsafe extern "C" fn extension_data(_: *const c_char) -> *const c_void {
    std::ptr::null()
}

#[no_mangle]
pub unsafe extern "C" fn lv2_descriptor(index: u32) -> *const Descriptor {
    if index == 0 { &DESCRIPTOR } else { std::ptr::null() }
}

/// Test hook: the sample rate the last instance read from the host's options.
#[no_mangle]
pub extern "C" fn nova_fixture_option_rate() -> f32 {
    f32::from_bits(LAST_RATE.load(std::sync::atomic::Ordering::Relaxed))
}
