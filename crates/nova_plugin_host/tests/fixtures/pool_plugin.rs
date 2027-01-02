//! A tiny CLAP plugin that splits its processing across the host's thread pool
//! (`clap.thread-pool`), in one of several ways chosen by its ID:
//!
//! - `com.nova.test.pool`: 16 tasks of arithmetic, each result checked after the request.
//! - `.bench`: the same tasks, unchecked; `.serial`: the same, run by the plugin itself.
//! - `.nested`: 4 tasks, each asking for 2 more, each of those asking again.
//! - `.stall`: 4 tasks, the last of which waits until the test releases it (in process) or
//!   for good (out of process).
//! - `.overhead`: times requests of tasks that do nothing.
//!
//! It reports through its one mono output, so the host reads the same in process and out
//! of process: sample 0 is 1 when the request was accepted, the rest depend on the variant
//! (see `process`). Compiled by the tests with plain rustc, so it declares the CLAP structs
//! it needs.

#![allow(
    non_upper_case_globals,
    non_camel_case_types,
    dead_code,
    reason = "the CLAP structs keep their C names, and the plugin fills in only the fields it uses"
)]

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_void};
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[repr(C)]
pub struct clap_version {
    major: u32,
    minor: u32,
    revision: u32,
}

const VERSION: clap_version = clap_version {
    major: 1,
    minor: 2,
    revision: 2,
};

#[repr(C)]
pub struct clap_host {
    clap_version: clap_version,
    host_data: *mut c_void,
    name: *const c_char,
    vendor: *const c_char,
    url: *const c_char,
    version: *const c_char,
    get_extension: Option<unsafe extern "C" fn(*const clap_host, *const c_char) -> *const c_void>,
    request_restart: Option<unsafe extern "C" fn(*const clap_host)>,
    request_process: Option<unsafe extern "C" fn(*const clap_host)>,
    request_callback: Option<unsafe extern "C" fn(*const clap_host)>,
}

#[repr(C)]
pub struct clap_plugin_descriptor {
    clap_version: clap_version,
    id: *const c_char,
    name: *const c_char,
    vendor: *const c_char,
    url: *const c_char,
    manual_url: *const c_char,
    support_url: *const c_char,
    version: *const c_char,
    description: *const c_char,
    features: *const *const c_char,
}

unsafe impl Sync for clap_plugin_descriptor {}

#[repr(C)]
pub struct clap_plugin {
    desc: *const clap_plugin_descriptor,
    plugin_data: *mut c_void,
    init: unsafe extern "C" fn(*const clap_plugin) -> bool,
    destroy: unsafe extern "C" fn(*const clap_plugin),
    activate: unsafe extern "C" fn(*const clap_plugin, f64, u32, u32) -> bool,
    deactivate: unsafe extern "C" fn(*const clap_plugin),
    start_processing: unsafe extern "C" fn(*const clap_plugin) -> bool,
    stop_processing: unsafe extern "C" fn(*const clap_plugin),
    reset: unsafe extern "C" fn(*const clap_plugin),
    process: unsafe extern "C" fn(*const clap_plugin, *const clap_process) -> i32,
    get_extension: unsafe extern "C" fn(*const clap_plugin, *const c_char) -> *const c_void,
    on_main_thread: unsafe extern "C" fn(*const clap_plugin),
}

unsafe impl Sync for clap_plugin {}

#[repr(C)]
pub struct clap_plugin_factory {
    get_plugin_count: unsafe extern "C" fn(*const clap_plugin_factory) -> u32,
    get_plugin_descriptor:
        unsafe extern "C" fn(*const clap_plugin_factory, u32) -> *const clap_plugin_descriptor,
    create_plugin: unsafe extern "C" fn(
        *const clap_plugin_factory,
        *const clap_host,
        *const c_char,
    ) -> *const clap_plugin,
}

#[repr(C)]
pub struct clap_plugin_entry {
    clap_version: clap_version,
    init: unsafe extern "C" fn(*const c_char) -> bool,
    deinit: unsafe extern "C" fn(),
    get_factory: unsafe extern "C" fn(*const c_char) -> *const c_void,
}

#[repr(C)]
pub struct clap_audio_buffer {
    data32: *mut *mut f32,
    data64: *mut *mut f64,
    channel_count: u32,
    latency: u32,
    constant_mask: u64,
}

#[repr(C)]
pub struct clap_process {
    steady_time: i64,
    frames_count: u32,
    transport: *const c_void,
    audio_inputs: *const clap_audio_buffer,
    audio_outputs: *mut clap_audio_buffer,
    audio_inputs_count: u32,
    audio_outputs_count: u32,
    in_events: *const c_void,
    out_events: *const c_void,
}

#[repr(C)]
pub struct clap_audio_port_info {
    id: u32,
    name: [c_char; 256],
    flags: u32,
    channel_count: u32,
    port_type: *const c_char,
    in_place_pair: u32,
}

#[repr(C)]
pub struct clap_plugin_audio_ports {
    count: unsafe extern "C" fn(*const clap_plugin, bool) -> u32,
    get: unsafe extern "C" fn(*const clap_plugin, u32, bool, *mut clap_audio_port_info) -> bool,
}

#[repr(C)]
pub struct clap_plugin_thread_pool {
    exec: unsafe extern "C" fn(*const clap_plugin, u32),
}

#[repr(C)]
pub struct clap_host_thread_pool {
    request_exec: unsafe extern "C" fn(*const clap_host, u32) -> bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Variant {
    Checked,
    Bench,
    Serial,
    Nested,
    Stall,
    Overhead,
}

const VARIANTS: [(&CStr, &CStr, Variant); 6] = [
    (c"com.nova.test.pool", c"Pool Checked", Variant::Checked),
    (c"com.nova.test.pool.bench", c"Pool Bench", Variant::Bench),
    (
        c"com.nova.test.pool.serial",
        c"Pool Serial",
        Variant::Serial,
    ),
    (
        c"com.nova.test.pool.nested",
        c"Pool Nested",
        Variant::Nested,
    ),
    (c"com.nova.test.pool.stall", c"Pool Stall", Variant::Stall),
    (
        c"com.nova.test.pool.overhead",
        c"Pool Overhead",
        Variant::Overhead,
    ),
];

struct Features([*const c_char; 2]);
unsafe impl Sync for Features {}
static FEATURE_LIST: Features = Features([c"instrument".as_ptr(), std::ptr::null()]);

struct Descriptors([clap_plugin_descriptor; 6]);
unsafe impl Sync for Descriptors {}

const fn descriptor(id: &'static CStr, name: &'static CStr) -> clap_plugin_descriptor {
    clap_plugin_descriptor {
        clap_version: VERSION,
        id: id.as_ptr(),
        name: name.as_ptr(),
        vendor: c"Nova Tests".as_ptr(),
        url: c"".as_ptr(),
        manual_url: c"".as_ptr(),
        support_url: c"".as_ptr(),
        version: c"1.0".as_ptr(),
        description: c"Thread-pool tasks".as_ptr(),
        features: FEATURE_LIST.0.as_ptr(),
    }
}

static DESCRIPTORS: Descriptors = Descriptors([
    descriptor(VARIANTS[0].0, VARIANTS[0].1),
    descriptor(VARIANTS[1].0, VARIANTS[1].1),
    descriptor(VARIANTS[2].0, VARIANTS[2].1),
    descriptor(VARIANTS[3].0, VARIANTS[3].1),
    descriptor(VARIANTS[4].0, VARIANTS[4].1),
    descriptor(VARIANTS[5].0, VARIANTS[5].1),
]);

/// Tasks per request (most variants).
const TASKS: usize = 16;
/// Arithmetic per task: some hundreds of microseconds.
const WORK: u32 = 60_000;

struct Plugin {
    host: *const clap_host,
    variant: Variant,
}

/// What the tasks of the current request record.
static RAN: [AtomicU32; TASKS] = [const { AtomicU32::new(0) }; TASKS];
static RESULTS: [AtomicU64; TASKS] = [const { AtomicU64::new(0) }; TASKS];
static THREADS: [AtomicUsize; TASKS] = [const { AtomicUsize::new(0) }; TASKS];
static RUNNING: AtomicU32 = AtomicU32::new(0);
static MOST_RUNNING: AtomicU32 = AtomicU32::new(0);
static NESTED_RAN: AtomicU32 = AtomicU32::new(0);
static NESTED_REFUSED: AtomicU32 = AtomicU32::new(0);
static DEEPER_RAN: AtomicU32 = AtomicU32::new(0);
/// Set by the test to let a stalled task return (in process).
static RELEASE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static MARK: u8 = const { 0 };
    /// How deep in this plugin's tasks this thread is.
    static LEVEL: Cell<u32> = const { Cell::new(0) };
}

fn thread_mark() -> usize {
    MARK.with(|mark| mark as *const u8 as usize)
}

/// A task's arithmetic: a xorshift chain from its index.
fn work(task: u32) -> u64 {
    let mut x = u64::from(task) + 0x9E37_79B9_7F4A_7C15;
    for _ in 0..WORK {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x = black_box(x);
    }
    x
}

fn this<'a>(plugin: *const clap_plugin) -> &'a Plugin {
    unsafe { &*((*plugin).plugin_data as *const Plugin) }
}

fn request(plugin: &Plugin, tasks: u32) -> bool {
    let extension = unsafe {
        ((*plugin.host).get_extension.unwrap())(plugin.host, c"clap.thread-pool".as_ptr())
    } as *const clap_host_thread_pool;
    match unsafe { extension.as_ref() } {
        Some(pool) => unsafe { (pool.request_exec)(plugin.host, tasks) },
        None => false,
    }
}

unsafe extern "C" fn exec(plugin: *const clap_plugin, task: u32) {
    let this = this(plugin);
    match this.variant {
        Variant::Nested => {
            let level = LEVEL.with(|level| level.replace(level.get() + 1)) + 1;
            match level {
                1 => {
                    request(this, 2);
                }
                2 => {
                    NESTED_RAN.fetch_add(1, Ordering::SeqCst);
                    if !request(this, 2) {
                        NESTED_REFUSED.fetch_add(1, Ordering::SeqCst);
                    }
                }
                _ => {
                    DEEPER_RAN.fetch_add(1, Ordering::SeqCst);
                }
            }
            LEVEL.with(|cell| cell.set(level - 1));
        }
        Variant::Stall if task == 3 => {
            while !RELEASE.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        Variant::Overhead | Variant::Stall => {}
        Variant::Checked | Variant::Bench | Variant::Serial => {
            let running = RUNNING.fetch_add(1, Ordering::SeqCst) + 1;
            MOST_RUNNING.fetch_max(running, Ordering::SeqCst);
            let task = task as usize;
            RAN[task].fetch_add(1, Ordering::SeqCst);
            THREADS[task].store(thread_mark(), Ordering::SeqCst);
            RESULTS[task].store(work(task as u32), Ordering::SeqCst);
            RUNNING.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Mean nanoseconds per request of `tasks` empty tasks, over `rounds`, with `gap` between
/// requests (long enough for the workers to sleep, or none).
fn time_requests(plugin: &Plugin, tasks: u32, rounds: u32, gap: Duration) -> f32 {
    let mut total = Duration::ZERO;
    for _ in 0..rounds {
        if !gap.is_zero() {
            std::thread::sleep(gap);
        }
        let started = Instant::now();
        request(plugin, tasks);
        total += started.elapsed();
    }
    total.as_nanos() as f32 / rounds as f32
}

unsafe extern "C" fn process(plugin: *const clap_plugin, process: *const clap_process) -> i32 {
    let this = this(plugin);
    let process = unsafe { &*process };
    let mut report = [0.0_f32; 8];
    for ran in &RAN {
        ran.store(0, Ordering::SeqCst);
    }
    MOST_RUNNING.store(0, Ordering::SeqCst);
    NESTED_RAN.store(0, Ordering::SeqCst);
    NESTED_REFUSED.store(0, Ordering::SeqCst);
    DEEPER_RAN.store(0, Ordering::SeqCst);
    match this.variant {
        // 0: accepted; 1: every task ran once with the right result; 2: distinct
        // threads; 3: most tasks running at once.
        Variant::Checked | Variant::Bench => {
            report[0] = f32::from(u8::from(request(this, TASKS as u32)));
            if this.variant == Variant::Checked {
                let right = (0..TASKS).all(|task| {
                    RAN[task].load(Ordering::SeqCst) == 1
                        && RESULTS[task].load(Ordering::SeqCst) == work(task as u32)
                });
                report[1] = f32::from(u8::from(right));
                let marks = THREADS.each_ref().map(|mark| mark.load(Ordering::SeqCst));
                let distinct = (0..TASKS)
                    .filter(|&task| !marks[..task].contains(&marks[task]))
                    .count();
                report[2] = distinct as f32;
                report[3] = MOST_RUNNING.load(Ordering::SeqCst) as f32;
            }
        }
        Variant::Serial => {
            for task in 0..TASKS as u32 {
                unsafe { exec(plugin, task) };
            }
            report[0] = 1.0;
        }
        // 1: second-level tasks run; 2: their requests refused; 3: third-level tasks run.
        Variant::Nested => {
            report[0] = f32::from(u8::from(request(this, 4)));
            report[1] = NESTED_RAN.load(Ordering::SeqCst) as f32;
            report[2] = NESTED_REFUSED.load(Ordering::SeqCst) as f32;
            report[3] = DEEPER_RAN.load(Ordering::SeqCst) as f32;
        }
        Variant::Stall => {
            report[0] = f32::from(u8::from(request(this, 4)));
        }
        // Mean nanoseconds per request: 1: one task (run in place); 2: 4 tasks back to
        // back; 3: 16 tasks back to back; 4: 4 tasks, the workers asleep.
        Variant::Overhead => {
            report[0] = 1.0;
            report[1] = time_requests(this, 1, 2000, Duration::ZERO);
            report[2] = time_requests(this, 4, 2000, Duration::ZERO);
            report[3] = time_requests(this, 16, 2000, Duration::ZERO);
            report[4] = time_requests(this, 4, 50, Duration::from_millis(2));
        }
    }
    if process.audio_outputs_count > 0 {
        let output = unsafe { &*process.audio_outputs };
        let channel = unsafe { *output.data32 };
        let frames = process.frames_count as usize;
        let samples = unsafe { std::slice::from_raw_parts_mut(channel, frames) };
        samples.fill(0.0);
        for (sample, value) in samples.iter_mut().zip(report) {
            *sample = value;
        }
    }
    1 // CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn port_count(_: *const clap_plugin, input: bool) -> u32 {
    u32::from(!input)
}

unsafe extern "C" fn port_get(
    _: *const clap_plugin,
    index: u32,
    input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    if input || index != 0 {
        return false;
    }
    let info = unsafe { &mut *info };
    info.id = 0;
    info.name = [0; 256];
    for (to, from) in info.name.iter_mut().zip(b"Report") {
        *to = *from as c_char;
    }
    info.flags = 1; // CLAP_AUDIO_PORT_IS_MAIN
    info.channel_count = 1;
    info.port_type = c"mono".as_ptr();
    info.in_place_pair = u32::MAX;
    true
}

static PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports {
    count: port_count,
    get: port_get,
};
static POOL: clap_plugin_thread_pool = clap_plugin_thread_pool { exec };

unsafe extern "C" fn get_extension(_: *const clap_plugin, id: *const c_char) -> *const c_void {
    let id = unsafe { CStr::from_ptr(id) };
    if id == c"clap.audio-ports" {
        &PORTS as *const _ as *const c_void
    } else if id == c"clap.thread-pool" {
        &POOL as *const _ as *const c_void
    } else {
        std::ptr::null()
    }
}

unsafe extern "C" fn yes(_: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn nothing(_: *const clap_plugin) {}
unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    let plugin = unsafe { Box::from_raw(plugin as *mut clap_plugin) };
    drop(unsafe { Box::from_raw(plugin.plugin_data as *mut Plugin) });
}
unsafe extern "C" fn activate(_: *const clap_plugin, _: f64, _: u32, _: u32) -> bool {
    true
}

unsafe extern "C" fn count(_: *const clap_plugin_factory) -> u32 {
    VARIANTS.len() as u32
}

unsafe extern "C" fn get_descriptor(
    _: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    DESCRIPTORS
        .0
        .get(index as usize)
        .map_or(std::ptr::null(), |descriptor| descriptor as *const _)
}

unsafe extern "C" fn create(
    _: *const clap_plugin_factory,
    host: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    let id = unsafe { CStr::from_ptr(id) };
    let Some(index) = VARIANTS.iter().position(|(known, _, _)| *known == id) else {
        return std::ptr::null();
    };
    let data = Box::into_raw(Box::new(Plugin {
        host,
        variant: VARIANTS[index].2,
    }));
    Box::into_raw(Box::new(clap_plugin {
        desc: &DESCRIPTORS.0[index],
        plugin_data: data as *mut c_void,
        init: yes,
        destroy,
        activate,
        deactivate: nothing,
        start_processing: yes,
        stop_processing: nothing,
        reset: nothing,
        process,
        get_extension,
        on_main_thread: nothing,
    }))
}

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: count,
    get_plugin_descriptor: get_descriptor,
    create_plugin: create,
};

unsafe extern "C" fn entry_init(_: *const c_char) -> bool {
    true
}
unsafe extern "C" fn entry_deinit() {}
unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
    if unsafe { CStr::from_ptr(id) } == c"clap.plugin-factory" {
        &FACTORY as *const _ as *const c_void
    } else {
        std::ptr::null()
    }
}

#[no_mangle]
pub static clap_entry: clap_plugin_entry = clap_plugin_entry {
    clap_version: VERSION,
    init: entry_init,
    deinit: entry_deinit,
    get_factory,
};

/// Test hook: lets a stalled task return (in process).
#[no_mangle]
pub extern "C" fn nova_pool_release() {
    RELEASE.store(true, Ordering::SeqCst);
}
