//! A small LV2 plugin for the host's tests, built by `rustc` alone: a mono gain with a
//! latency it reports (and delays by), which requires URID mapping and reads its sample
//! rate from the host's options.
//!
//! Ports: 0 audio in, 1 audio out, 2 control `gain` (a factor), 3 control `delay`
//! (frames), 4 control out `latency`, 5 atom in `control`, 6 atom out `notify` (every
//! event in `control` comes back out of `notify`). A patch parameter, `#trim`, scales the
//! output; a `patch:Set` of it on `control` sets it. Its state interface stores how many blocks it ran,
//! and its first block schedules work whose answer a test hook reports. It takes the
//! host's transport on `control` (`time:Position`), and a test hook reports what it heard.
//! Test hooks make its next block announce a state change (`state:StateChanged` on
//! `notify`) or output NaN.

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
    ports: [*mut f32; 7],
    sequence: u32,
    trim: f32,
    /// `atom:Object`, `patch:Set`, `patch:property`, `patch:value`, `atom:Float`, `#trim`.
    patch: [u32; 6],
    /// `time:Position`, `time:beatsPerMinute`, `time:speed`.
    time: [u32; 3],
    /// `state:StateChanged`.
    state_changed: u32,
    line: Vec<f32>,
    write: usize,
    runs: i32,
    map: *const UridMap,
    schedule: *const Schedule,
}

#[repr(C)]
struct Schedule {
    handle: *mut c_void,
    schedule_work: unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32,
}

type Respond = unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32;

#[repr(C)]
pub struct WorkerInterface {
    work: unsafe extern "C" fn(*mut c_void, Respond, *mut c_void, u32, *const c_void) -> u32,
    work_response: unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32,
    end_run: unsafe extern "C" fn(*mut c_void) -> u32,
}

static WORKER: WorkerInterface = WorkerInterface { work, work_response, end_run };
static ANSWERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe extern "C" fn work(_: *mut c_void, respond: Respond, handle: *mut c_void, size: u32, data: *const c_void) -> u32 {
    if size == 4 && std::slice::from_raw_parts(data as *const u8, 4) == b"ping" {
        return respond(handle, 4, b"pong".as_ptr().cast());
    }
    1
}

unsafe extern "C" fn work_response(_: *mut c_void, size: u32, data: *const c_void) -> u32 {
    if size == 4 && std::slice::from_raw_parts(data as *const u8, 4) == b"pong" {
        ANSWERED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    0
}

unsafe extern "C" fn end_run(_: *mut c_void) -> u32 {
    0
}

type Store = unsafe extern "C" fn(*mut c_void, u32, *const c_void, usize, u32, u32) -> u32;
type Retrieve = unsafe extern "C" fn(*mut c_void, u32, *mut usize, *mut u32, *mut u32) -> *const c_void;

#[repr(C)]
pub struct StateInterface {
    save: unsafe extern "C" fn(*mut c_void, Store, *mut c_void, u32, *const *const Feature) -> u32,
    restore: unsafe extern "C" fn(*mut c_void, Retrieve, *mut c_void, u32, *const *const Feature) -> u32,
}

static STATE: StateInterface = StateInterface { save, restore };
static LAST_RESTORED: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

unsafe fn runs_key(gain: &Gain) -> (u32, u32) {
    let map = &*gain.map;
    (
        (map.map)(map.handle, c"urn:nova:test:lv2-gain#runs".as_ptr()),
        (map.map)(map.handle, c"http://lv2plug.in/ns/ext/atom#Int".as_ptr()),
    )
}

unsafe extern "C" fn save(handle: *mut c_void, store: Store, state: *mut c_void, _: u32, _: *const *const Feature) -> u32 {
    let gain = &*(handle as *mut Gain);
    let (key, kind) = runs_key(gain);
    store(state, key, (&gain.runs as *const i32).cast(), 4, kind, 1 | 2)
}

unsafe extern "C" fn restore(handle: *mut c_void, retrieve: Retrieve, state: *mut c_void, _: u32, _: *const *const Feature) -> u32 {
    let gain = &mut *(handle as *mut Gain);
    let (key, kind) = runs_key(gain);
    let (mut size, mut found_kind, mut flags) = (0, 0, 0);
    let value = retrieve(state, key, &mut size, &mut found_kind, &mut flags);
    if value.is_null() || size != 4 || found_kind != kind {
        return 1;
    }
    gain.runs = *(value as *const i32);
    LAST_RESTORED.store(gain.runs, std::sync::atomic::Ordering::Relaxed);
    0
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
        ports: [std::ptr::null_mut(); 7],
        sequence: ((*map).map)((*map).handle, c"http://lv2plug.in/ns/ext/atom#Sequence".as_ptr()),
        trim: 1.0,
        patch: [
            c"http://lv2plug.in/ns/ext/atom#Object",
            c"http://lv2plug.in/ns/ext/patch#Set",
            c"http://lv2plug.in/ns/ext/patch#property",
            c"http://lv2plug.in/ns/ext/patch#value",
            c"http://lv2plug.in/ns/ext/atom#Float",
            c"urn:nova:test:lv2-gain#trim",
        ]
        .map(|uri| ((*map).map)((*map).handle, uri.as_ptr())),
        time: [
            c"http://lv2plug.in/ns/ext/time#Position",
            c"http://lv2plug.in/ns/ext/time#beatsPerMinute",
            c"http://lv2plug.in/ns/ext/time#speed",
        ]
        .map(|uri| ((*map).map)((*map).handle, uri.as_ptr())),
        state_changed: ((*map).map)((*map).handle, c"http://lv2plug.in/ns/ext/state#StateChanged".as_ptr()),
        line: vec![0.0; MAX_DELAY],
        write: 0,
        runs: 0,
        map,
        schedule: feature(features, c"http://lv2plug.in/ns/ext/worker#schedule") as *const Schedule,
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
    let [input, output, factor, delay, latency, control, notify] = gain.ports;
    if input.is_null() || output.is_null() || factor.is_null() || delay.is_null() {
        return;
    }
    if !control.is_null() && !notify.is_null() {
        if let Some(trim) = set_trim(&gain.patch, control.cast()) {
            gain.trim = trim;
        }
        hear_positions(gain.patch[0], &gain.time, control.cast());
        echo(gain.sequence, control.cast(), notify.cast());
        if TOUCH_STATE.swap(false, std::sync::atomic::Ordering::Relaxed) {
            let mut body = [0_u32; 2];
            body[1] = gain.state_changed;
            append(notify.cast(), gain.patch[0], &body);
        }
    }
    gain.runs += 1;
    if gain.runs == 1 && !gain.schedule.is_null() {
        let schedule = &*gain.schedule;
        (schedule.schedule_work)(schedule.handle, 4, b"ping".as_ptr().cast());
    }
    let delay = (*delay).clamp(0.0, (MAX_DELAY - 1) as f32) as usize;
    if !latency.is_null() {
        *latency = delay as f32;
    }
    for frame in 0..frames as usize {
        gain.line[gain.write] = *input.add(frame);
        let read = (gain.write + MAX_DELAY - delay) % MAX_DELAY;
        *output.add(frame) = gain.line[read] * *factor * gain.trim;
        gain.write = (gain.write + 1) % MAX_DELAY;
    }
    if SPEW_NAN.load(std::sync::atomic::Ordering::Relaxed) {
        *output = f32::NAN;
    }
}

static TOUCH_STATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SPEW_NAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Test hook: the next block sends `state:StateChanged` on `notify`.
#[no_mangle]
pub extern "C" fn nova_fixture_touch_state() {
    TOUCH_STATE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Test hook: every block's first output sample is NaN while `on`.
#[no_mangle]
pub extern "C" fn nova_fixture_spew_nan(on: bool) {
    SPEW_NAN.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Appends an object (`body`: subject and type words) at frame 0 to the sequence the
/// plugin wrote at `output`, if it fits.
unsafe fn append(output: *mut u8, object: u32, body: &[u32; 2]) {
    let word = |at: *const u8| (at as *const u32).read_unaligned();
    let end = 8 + word(output) as usize;
    let at = end;
    (output.add(at) as *mut u64).write_unaligned(0);
    (output.add(at + 8) as *mut u32).write_unaligned(8);
    (output.add(at + 12) as *mut u32).write_unaligned(object);
    (output.add(at + 16) as *mut u32).write_unaligned(body[0]);
    (output.add(at + 20) as *mut u32).write_unaligned(body[1]);
    (output as *mut u32).write_unaligned((at + 24 - 8) as u32);
}

/// The last `#trim` a `patch:Set` in the sequence at `input` sets.
unsafe fn set_trim(urids: &[u32; 6], input: *const u8) -> Option<f32> {
    let [object, set, property, value, float, trim] = *urids;
    let word = |at: *const u8| (at as *const u32).read_unaligned();
    let end = 8 + word(input) as usize;
    let mut at = 16;
    let mut found = None;
    while at + 16 <= end {
        let size = word(input.add(at + 8)) as usize;
        let event = input.add(at + 16);
        if word(input.add(at + 12)) == object && size >= 8 && word(event.add(4)) == set {
            let (mut key, mut number) = (0, None);
            let mut property_at = 8;
            while property_at + 16 <= size {
                let name = word(event.add(property_at));
                let length = word(event.add(property_at + 8)) as usize;
                let kind = word(event.add(property_at + 12));
                let bytes = event.add(property_at + 16);
                if name == property {
                    key = word(bytes);
                } else if name == value && kind == float {
                    number = Some((bytes as *const f32).read_unaligned());
                }
                property_at = (property_at + 16 + length + 7) & !7;
            }
            if key == trim {
                found = number.or(found);
            }
        }
        at = (at + 16 + size + 7) & !7;
    }
    found
}

/// Counts the `time:Position` objects in the sequence at `input`, keeping the last one's
/// tempo and speed.
unsafe fn hear_positions(object: u32, urids: &[u32; 3], input: *const u8) {
    let [position, tempo, speed] = *urids;
    let word = |at: *const u8| (at as *const u32).read_unaligned();
    let end = 8 + word(input) as usize;
    let mut at = 16;
    while at + 16 <= end {
        let size = word(input.add(at + 8)) as usize;
        let event = input.add(at + 16);
        if word(input.add(at + 12)) == object && size >= 8 && word(event.add(4)) == position {
            POSITIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut property_at = 8;
            while property_at + 16 <= size {
                let name = word(event.add(property_at));
                let length = word(event.add(property_at + 8)) as usize;
                let value = word(event.add(property_at + 16));
                if name == tempo {
                    LAST_TEMPO.store(value, std::sync::atomic::Ordering::Relaxed);
                } else if name == speed {
                    LAST_SPEED.store(value, std::sync::atomic::Ordering::Relaxed);
                }
                property_at = (property_at + 16 + length + 7) & !7;
            }
        }
        at = (at + 16 + size + 7) & !7;
    }
}

static POSITIONS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LAST_TEMPO: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LAST_SPEED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Test hook: how many positions the host sent, and the last one's tempo and speed.
#[no_mangle]
pub extern "C" fn nova_fixture_positions(tempo: *mut f32, speed: *mut f32) -> u32 {
    // SAFETY: the test's own out-values.
    unsafe {
        *tempo = f32::from_bits(LAST_TEMPO.load(std::sync::atomic::Ordering::Relaxed));
        *speed = f32::from_bits(LAST_SPEED.load(std::sync::atomic::Ordering::Relaxed));
    }
    POSITIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Copies the events of the sequence at `input` into the one at `output`, as they fit.
unsafe fn echo(sequence: u32, input: *const u8, output: *mut u8) {
    let word = |at: *const u8| (at as *const u32).read_unaligned();
    let capacity = 8 + word(output) as usize;
    let end = 8 + word(input) as usize;
    let (mut from, mut to) = (16, 16);
    while from + 16 <= end {
        let total = (16 + word(input.add(from + 8)) as usize + 7) & !7;
        if to + total > capacity || from + total > end {
            break;
        }
        std::ptr::copy_nonoverlapping(input.add(from), output.add(to), total);
        from += total;
        to += total;
    }
    (output as *mut u32).write_unaligned((to - 8) as u32);
    (output.add(4) as *mut u32).write_unaligned(sequence);
    (output.add(8) as *mut u64).write_unaligned(0);
}

unsafe extern "C" fn deactivate(_: *mut c_void) {}

unsafe extern "C" fn cleanup(handle: *mut c_void) {
    drop(Box::from_raw(handle as *mut Gain));
}

unsafe extern "C" fn extension_data(uri: *const c_char) -> *const c_void {
    if CStr::from_ptr(uri) == c"http://lv2plug.in/ns/ext/state#interface" {
        (&STATE as *const StateInterface).cast()
    } else if CStr::from_ptr(uri) == c"http://lv2plug.in/ns/ext/worker#interface" {
        (&WORKER as *const WorkerInterface).cast()
    } else {
        std::ptr::null()
    }
}

#[no_mangle]
pub unsafe extern "C" fn lv2_descriptor(index: u32) -> *const Descriptor {
    if index == 0 { &DESCRIPTOR } else { std::ptr::null() }
}

/// Test hook: whether the answer to the first block's work came back.
#[no_mangle]
pub extern "C" fn nova_fixture_work_answered() -> bool {
    ANSWERED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Test hook: the block count the last restored state gave an instance (-1: none yet).
#[no_mangle]
pub extern "C" fn nova_fixture_restored_runs() -> i32 {
    LAST_RESTORED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Test hook: the sample rate the last instance read from the host's options.
#[no_mangle]
pub extern "C" fn nova_fixture_option_rate() -> f32 {
    f32::from_bits(LAST_RATE.load(std::sync::atomic::Ordering::Relaxed))
}
