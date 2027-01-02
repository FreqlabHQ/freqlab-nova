//! A CLAP library of plugins that misbehave on purpose, one way each, for the host's
//! robustness tests (`tests/misbehaving.rs`, `tests/remote.rs`). Built as a cdylib by the
//! tests (`cargo build -p nova_plugin_host --example misbehaving_plugin`).
//!
//! Every plugin is a stereo gain (parameter 0, 0..2) with state, latency and a note
//! input. Its ID, `com.nova.test.misbehave.<behaviour>`, picks how it misbehaves; see
//! [`Behaviour`]. `good` doesn't.

#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "test-only FFI calls, not documented one by one"
)]

use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_VALUE, clap_event_header, clap_event_param_value,
};
use clap_sys::ext::audio_ports::{
    CLAP_AUDIO_PORT_IS_MAIN, CLAP_EXT_AUDIO_PORTS, CLAP_PORT_STEREO, clap_audio_port_info,
    clap_plugin_audio_ports,
};
use clap_sys::ext::gui::{CLAP_EXT_GUI, clap_plugin_gui, clap_window};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_host_latency, clap_plugin_latency};
use clap_sys::ext::params::{
    CLAP_EXT_PARAMS, CLAP_PARAM_IS_AUTOMATABLE, clap_host_params, clap_param_info,
    clap_plugin_params,
};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_host_state, clap_plugin_state};
use clap_sys::ext::thread_pool::{
    CLAP_EXT_THREAD_POOL, clap_host_thread_pool, clap_plugin_thread_pool,
};
use clap_sys::ext::timer_support::{CLAP_EXT_TIMER_SUPPORT, clap_host_timer_support};
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{
    CLAP_PROCESS_CONTINUE, CLAP_PROCESS_CONTINUE_IF_NOT_QUIET, clap_process, clap_process_status,
};
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::CLAP_VERSION;

/// How a plugin misbehaves, from the end of its ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Behaviour {
    Good,
    /// Aborts in `init`.
    CrashInit,
    /// Writes through a null pointer in `activate` (SIGSEGV).
    CrashActivate,
    /// Panics in `process`, which aborts at the `extern "C"` boundary.
    PanicProcess,
    /// Aborts in `state.load`.
    CrashStateLoad,
    /// Aborts in `gui.create`.
    CrashGui,
    /// Never returns from `process`.
    HangProcess,
    /// Never returns from `state.load` (a main-thread call). Once inside, it creates the
    /// file [`HANG_MARKER`] names, if set, for a test waiting for the hang to start.
    HangMain,
    /// Takes [`SLOW_SAVE`] in `state.save`.
    SlowSave,
    /// Takes [`SLOW_MAIN`] in every `on_main_thread` and asks for the next one at once, as
    /// a plugin whose editor draws heavily on the main thread keeps it busy.
    SlowMain,
    /// Takes [`SLOW_SAVE`] in `state.save`, then aborts.
    CrashSlowSave,
    /// From `process`, calls host functions that belong to the main thread.
    WrongThread,
    /// Counts 100 000 output ports.
    TooManyPorts,
    /// Counts two input ports but can't describe the second.
    PortInfoFails,
    /// An output port of 2^20 channels.
    WidePort,
    /// Every function and extension function null.
    NullVtable,
    /// Outputs NaN and infinity.
    NonFinite,
    /// Reports a latency of u32::MAX samples.
    HugeLatency,
    /// Thread-pool tasks that ask for more tasks; `on_main_thread` asking for another
    /// callback each time; `params.flush` asking for another flush.
    Reentrant,
    /// Changes its latency inside `process` and says so from the audio thread.
    LatencyInProcess,
    /// Its latency is 100 samples per unit of gain, and it never says so when the gain
    /// changes: the host knows what it read at the last activation.
    QuietLatency,
    /// Leaks memory every block and a timer it never unregisters.
    Leak,
    /// Writes four samples past the end of its output buffers.
    Overrun,
    /// Has no audio ports and answers `CLAP_PROCESS_CONTINUE_IF_NOT_QUIET`, as a note
    /// effect may: there is no output whose quiet could end its processing.
    NoAudio,
}

/// The environment variable naming the file `hang-main` creates once inside `state.load`.
const HANG_MARKER: &str = "NOVA_MISBEHAVE_HANG_MARKER";

const BEHAVIOURS: &[(Behaviour, &CStr, &CStr)] = &[
    (Behaviour::Good, c"com.nova.test.misbehave.good", c"Good"),
    (
        Behaviour::CrashInit,
        c"com.nova.test.misbehave.crash-init",
        c"Crash Init",
    ),
    (
        Behaviour::CrashActivate,
        c"com.nova.test.misbehave.crash-activate",
        c"Crash Activate",
    ),
    (
        Behaviour::PanicProcess,
        c"com.nova.test.misbehave.panic-process",
        c"Panic Process",
    ),
    (
        Behaviour::CrashStateLoad,
        c"com.nova.test.misbehave.crash-state-load",
        c"Crash State",
    ),
    (
        Behaviour::CrashGui,
        c"com.nova.test.misbehave.crash-gui",
        c"Crash GUI",
    ),
    (
        Behaviour::HangProcess,
        c"com.nova.test.misbehave.hang-process",
        c"Hang Process",
    ),
    (
        Behaviour::HangMain,
        c"com.nova.test.misbehave.hang-main",
        c"Hang Main",
    ),
    (
        Behaviour::SlowSave,
        c"com.nova.test.misbehave.slow-save",
        c"Slow Save",
    ),
    (
        Behaviour::CrashSlowSave,
        c"com.nova.test.misbehave.crash-slow-save",
        c"Crash Slow Save",
    ),
    (
        Behaviour::WrongThread,
        c"com.nova.test.misbehave.wrong-thread",
        c"Wrong Thread",
    ),
    (
        Behaviour::TooManyPorts,
        c"com.nova.test.misbehave.too-many-ports",
        c"Ports",
    ),
    (
        Behaviour::PortInfoFails,
        c"com.nova.test.misbehave.port-info-fails",
        c"Port Info",
    ),
    (
        Behaviour::WidePort,
        c"com.nova.test.misbehave.wide-port",
        c"Wide Port",
    ),
    (
        Behaviour::NullVtable,
        c"com.nova.test.misbehave.null-vtable",
        c"Null Vtable",
    ),
    (
        Behaviour::NonFinite,
        c"com.nova.test.misbehave.non-finite",
        c"Non Finite",
    ),
    (
        Behaviour::HugeLatency,
        c"com.nova.test.misbehave.huge-latency",
        c"Huge Latency",
    ),
    (
        Behaviour::Reentrant,
        c"com.nova.test.misbehave.reentrant",
        c"Reentrant",
    ),
    (
        Behaviour::LatencyInProcess,
        c"com.nova.test.misbehave.latency-in-process",
        c"Latency",
    ),
    (
        Behaviour::QuietLatency,
        c"com.nova.test.misbehave.quiet-latency",
        c"Quiet Latency",
    ),
    (Behaviour::Leak, c"com.nova.test.misbehave.leak", c"Leak"),
    (
        Behaviour::SlowMain,
        c"com.nova.test.misbehave.slow-main",
        c"Slow Main",
    ),
    (
        Behaviour::Overrun,
        c"com.nova.test.misbehave.overrun",
        c"Overrun",
    ),
    (
        Behaviour::NoAudio,
        c"com.nova.test.misbehave.no-audio",
        c"No Audio",
    ),
];

struct Descriptors([clap_plugin_descriptor; BEHAVIOURS.len()]);

// SAFETY: the descriptors point only at static strings.
unsafe impl Sync for Descriptors {}

static FEATURES: [usize; 2] = [0, 0];

const fn descriptor(index: usize) -> clap_plugin_descriptor {
    clap_plugin_descriptor {
        clap_version: CLAP_VERSION,
        id: BEHAVIOURS[index].1.as_ptr(),
        name: BEHAVIOURS[index].2.as_ptr(),
        vendor: c"Nova tests".as_ptr(),
        url: c"".as_ptr(),
        manual_url: c"".as_ptr(),
        support_url: c"".as_ptr(),
        version: c"1.0.0".as_ptr(),
        description: c"Misbehaves on purpose".as_ptr(),
        features: &FEATURES as *const [usize; 2] as *const *const c_char,
    }
}

static DESCRIPTORS: Descriptors = Descriptors({
    let mut descriptors = [descriptor(0); BEHAVIOURS.len()];
    let mut index = 1;
    while index < descriptors.len() {
        descriptors[index] = descriptor(index);
        index += 1;
    }
    descriptors
});

/// What the reentrant plugin saw, for the tests (exported below).
static NESTED_EXEC_REFUSED: AtomicU32 = AtomicU32::new(0);
static TASKS_RUN: AtomicU32 = AtomicU32::new(0);
static MAIN_THREAD_CALLBACKS: AtomicU32 = AtomicU32::new(0);
static TIMER_FROM_AUDIO_REFUSED: AtomicU32 = AtomicU32::new(0);
/// Parameter events that came without the cookie `param_info` gave (some older plugins
/// dereference it).
static MISSING_COOKIES: AtomicU32 = AtomicU32::new(0);
/// `stop_processing` calls the host's thread check placed off the audio thread.
static STOPS_OFF_AUDIO: AtomicU32 = AtomicU32::new(0);
/// What every parameter's cookie points at.
static COOKIE: u8 = 0;

struct Plugin {
    clap: clap_plugin,
    host: *const clap_host,
    behaviour: Behaviour,
    gain: f64,
    latency: u32,
    max_frames: u32,
    blocks: u64,
}

fn this<'a>(plugin: *const clap_plugin) -> &'a mut Plugin {
    // SAFETY: plugin_data is the Box<Plugin> `create` leaked; the host calls one function
    // at a time per thread rule, and these fixtures don't care about the rest.
    unsafe { &mut *((*plugin).plugin_data as *mut Plugin) }
}

fn host_extension<T>(host: *const clap_host, id: &CStr) -> Option<&'static T> {
    // SAFETY: the host outlives the plugin; get_extension returns a static struct.
    unsafe {
        let get = (*host).get_extension?;
        (get(host, id.as_ptr()) as *const T).as_ref()
    }
}

unsafe extern "C" fn init(plugin: *const clap_plugin) -> bool {
    let this = this(plugin);
    match this.behaviour {
        Behaviour::CrashInit => std::process::abort(),
        Behaviour::Reentrant | Behaviour::SlowMain => {
            if let Some(request) = unsafe { (*this.host).request_callback } {
                // SAFETY: thread-safe host call.
                unsafe { request(this.host) };
            }
        }
        Behaviour::Leak => {
            if let Some(timers) =
                host_extension::<clap_host_timer_support>(this.host, CLAP_EXT_TIMER_SUPPORT)
                && let Some(register) = timers.register_timer
            {
                let mut id: clap_id = 0;
                // SAFETY: main thread (init); the timer is never unregistered on purpose.
                unsafe { register(this.host, 10, &mut id) };
            }
        }
        _ => {}
    }
    true
}

unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    let data = this(plugin) as *mut Plugin;
    if this(plugin).behaviour == Behaviour::Leak {
        return;
    }
    // SAFETY: the Box `create` leaked; destroy is the last call.
    drop(unsafe { Box::from_raw(data) });
}

unsafe extern "C" fn activate(
    plugin: *const clap_plugin,
    _sample_rate: f64,
    _min: u32,
    max: u32,
) -> bool {
    let this = this(plugin);
    if this.behaviour == Behaviour::CrashActivate {
        // SAFETY: none; this is the crash.
        unsafe { ptr::write_volatile(std::hint::black_box(ptr::null_mut::<u32>()), 1) };
    }
    this.max_frames = max;
    true
}

unsafe extern "C" fn deactivate(_plugin: *const clap_plugin) {}

unsafe extern "C" fn start_processing(_plugin: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn stop_processing(plugin: *const clap_plugin) {
    let host = this(plugin).host;
    if let Some(check) =
        host_extension::<clap_sys::ext::thread_check::clap_host_thread_check>(
            host,
            clap_sys::ext::thread_check::CLAP_EXT_THREAD_CHECK,
        )
        && let Some(is_audio) = check.is_audio_thread
        // SAFETY: a thread-safe host call.
        && !unsafe { is_audio(host) }
    {
        STOPS_OFF_AUDIO.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn reset(_plugin: *const clap_plugin) {}

fn read_events(this: &mut Plugin, events: *const clap_sys::events::clap_input_events) {
    // SAFETY: the host's event list, valid during the call.
    let Some(events) = (unsafe { events.as_ref() }) else {
        return;
    };
    let (Some(size), Some(get)) = (events.size, events.get) else {
        return;
    };
    for index in 0..unsafe { size(events) } {
        let header = unsafe { get(events, index) };
        // SAFETY: a valid header; its type says what follows.
        let Some(header) = (unsafe { header.as_ref() }) else {
            continue;
        };
        if header.space_id == CLAP_CORE_EVENT_SPACE_ID && header.type_ == CLAP_EVENT_PARAM_VALUE {
            let event =
                unsafe { &*(header as *const clap_event_header as *const clap_event_param_value) };
            if !ptr::eq(event.cookie as *const u8, &COOKIE) {
                MISSING_COOKIES.fetch_add(1, Ordering::Relaxed);
            }
            if event.param_id == 0 {
                this.gain = event.value;
            }
        }
    }
}

unsafe extern "C" fn process(
    plugin: *const clap_plugin,
    process: *const clap_process,
) -> clap_process_status {
    let this = this(plugin);
    // SAFETY: the host's process struct, valid during the call.
    let process = unsafe { &*process };
    this.blocks += 1;
    read_events(this, process.in_events);
    match this.behaviour {
        Behaviour::PanicProcess => panic!("the fixture panics in process"),
        Behaviour::HangProcess => loop {
            std::hint::spin_loop();
        },
        Behaviour::WrongThread => wrong_thread_calls(this.host),
        Behaviour::Reentrant => {
            if let Some(pool) =
                host_extension::<clap_host_thread_pool>(this.host, CLAP_EXT_THREAD_POOL)
                && let Some(exec) = pool.request_exec
            {
                // SAFETY: audio thread, inside process.
                unsafe { exec(this.host, 2) };
            }
        }
        Behaviour::LatencyInProcess if this.blocks == 2 => {
            this.latency += 100;
            if let Some(latency) = host_extension::<clap_host_latency>(this.host, CLAP_EXT_LATENCY)
                && let Some(changed) = latency.changed
            {
                // SAFETY: none: latency.changed belongs to the main thread during activate.
                unsafe { changed(this.host) };
            }
        }
        Behaviour::Leak => std::mem::forget(vec![0_u8; 4096]),
        _ => {}
    }
    let frames = process.frames_count as usize;
    for port in 0..process.audio_outputs_count.min(process.audio_inputs_count) as usize {
        // SAFETY: the host's buffers, `frames` long (max_frames long, as allocated).
        let (input, output) = unsafe {
            (
                &*process.audio_inputs.add(port),
                &*process.audio_outputs.add(port),
            )
        };
        copy_port(this, input, output, frames);
    }
    if this.behaviour == Behaviour::NoAudio {
        CLAP_PROCESS_CONTINUE_IF_NOT_QUIET
    } else {
        CLAP_PROCESS_CONTINUE
    }
}

fn copy_port(this: &Plugin, input: &clap_audio_buffer, output: &clap_audio_buffer, frames: usize) {
    for channel in 0..output.channel_count.min(input.channel_count) as usize {
        // SAFETY: channel pointers the host gave, each `frames` samples long.
        let (from, to) = unsafe { (*input.data32.add(channel), *output.data32.add(channel)) };
        if from.is_null() || to.is_null() {
            continue;
        }
        let written = match this.behaviour {
            Behaviour::Overrun => this.max_frames as usize + 4,
            _ => frames,
        };
        for index in 0..written {
            let x = if index < frames {
                unsafe { *from.add(index) }
            } else {
                0.0
            };
            let y = match this.behaviour {
                Behaviour::NonFinite if index % 2 == 0 => f32::NAN,
                Behaviour::NonFinite => f32::INFINITY,
                _ => x * this.gain as f32,
            };
            // SAFETY: in bounds except for Overrun, which writes past on purpose (into
            // the host's guard samples).
            unsafe { *to.add(index) = y };
        }
    }
}

fn wrong_thread_calls(host: *const clap_host) {
    // SAFETY (all): host functions called from the audio thread on purpose.
    if let Some(params) = host_extension::<clap_host_params>(host, CLAP_EXT_PARAMS)
        && let Some(rescan) = params.rescan
    {
        unsafe { rescan(host, 0) };
    }
    if let Some(state) = host_extension::<clap_host_state>(host, CLAP_EXT_STATE)
        && let Some(dirty) = state.mark_dirty
    {
        unsafe { dirty(host) };
    }
    if let Some(timers) = host_extension::<clap_host_timer_support>(host, CLAP_EXT_TIMER_SUPPORT)
        && let Some(register) = timers.register_timer
    {
        let mut id = 0;
        if !unsafe { register(host, 100, &mut id) } {
            TIMER_FROM_AUDIO_REFUSED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

unsafe extern "C" fn get_extension(plugin: *const clap_plugin, id: *const c_char) -> *const c_void {
    let this = this(plugin);
    // SAFETY: a NUL-terminated ID from the host.
    let id = unsafe { CStr::from_ptr(id) };
    let null = this.behaviour == Behaviour::NullVtable;
    if id == CLAP_EXT_AUDIO_PORTS {
        if null {
            &NULL_PORTS as *const _ as _
        } else {
            &PORTS as *const _ as _
        }
    } else if id == CLAP_EXT_PARAMS {
        if null {
            &NULL_PARAMS as *const _ as _
        } else {
            &PARAMS as *const _ as _
        }
    } else if id == CLAP_EXT_STATE {
        if null {
            &NULL_STATE as *const _ as _
        } else {
            &STATE as *const _ as _
        }
    } else if id == CLAP_EXT_LATENCY {
        if null {
            &NULL_LATENCY as *const _ as _
        } else {
            &LATENCY as *const _ as _
        }
    } else if id == CLAP_EXT_GUI {
        if null {
            &NULL_GUI as *const _ as _
        } else {
            &GUI as *const _ as _
        }
    } else if id == CLAP_EXT_THREAD_POOL && this.behaviour == Behaviour::Reentrant {
        &POOL as *const _ as _
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn on_main_thread(plugin: *const clap_plugin) {
    let this = this(plugin);
    MAIN_THREAD_CALLBACKS.fetch_add(1, Ordering::Relaxed);
    if this.behaviour == Behaviour::SlowMain {
        std::thread::sleep(SLOW_MAIN);
    }
    if matches!(this.behaviour, Behaviour::Reentrant | Behaviour::SlowMain)
        && let Some(request) = unsafe { (*this.host).request_callback }
    {
        // SAFETY: thread-safe host call; asks again from inside the callback.
        unsafe { request(this.host) };
    }
}

static POOL: clap_plugin_thread_pool = clap_plugin_thread_pool { exec: Some(exec) };

unsafe extern "C" fn exec(plugin: *const clap_plugin, _task: u32) {
    let this = this(plugin);
    TASKS_RUN.fetch_add(1, Ordering::Relaxed);
    if let Some(pool) = host_extension::<clap_host_thread_pool>(this.host, CLAP_EXT_THREAD_POOL)
        && let Some(request) = pool.request_exec
        && !unsafe { request(this.host, 2) }
    {
        NESTED_EXEC_REFUSED.fetch_add(1, Ordering::Relaxed);
    }
}

static PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports {
    count: Some(port_count),
    get: Some(port_get),
};
static NULL_PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports {
    count: None,
    get: None,
};

unsafe extern "C" fn port_count(plugin: *const clap_plugin, input: bool) -> u32 {
    match this(plugin).behaviour {
        Behaviour::TooManyPorts if !input => 100_000,
        Behaviour::PortInfoFails if input => 2,
        Behaviour::NoAudio => 0,
        _ => 1,
    }
}

unsafe extern "C" fn port_get(
    plugin: *const clap_plugin,
    index: u32,
    input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    let behaviour = this(plugin).behaviour;
    if behaviour == Behaviour::PortInfoFails && index == 1 {
        return false;
    }
    // SAFETY: the host's struct to fill.
    let info = unsafe { &mut *info };
    info.id = index;
    info.name = [0; clap_sys::string_sizes::CLAP_NAME_SIZE];
    info.flags = if index == 0 {
        CLAP_AUDIO_PORT_IS_MAIN
    } else {
        0
    };
    info.channel_count = if behaviour == Behaviour::WidePort && !input {
        1 << 20
    } else {
        2
    };
    info.port_type = CLAP_PORT_STEREO.as_ptr();
    info.in_place_pair = clap_sys::id::CLAP_INVALID_ID;
    true
}

static PARAMS: clap_plugin_params = clap_plugin_params {
    count: Some(param_count),
    get_info: Some(param_info),
    get_value: Some(param_value),
    value_to_text: None,
    text_to_value: None,
    flush: Some(param_flush),
};
static NULL_PARAMS: clap_plugin_params = clap_plugin_params {
    count: None,
    get_info: None,
    get_value: None,
    value_to_text: None,
    text_to_value: None,
    flush: None,
};

unsafe extern "C" fn param_count(_plugin: *const clap_plugin) -> u32 {
    1
}

unsafe extern "C" fn param_info(
    _plugin: *const clap_plugin,
    index: u32,
    info: *mut clap_param_info,
) -> bool {
    if index != 0 {
        return false;
    }
    // SAFETY: the host's struct to fill.
    let info = unsafe { &mut *info };
    info.id = 0;
    info.flags = CLAP_PARAM_IS_AUTOMATABLE;
    info.cookie = &COOKIE as *const u8 as *mut c_void;
    info.name = [0; clap_sys::string_sizes::CLAP_NAME_SIZE];
    for (to, from) in info.name.iter_mut().zip(b"Gain") {
        *to = *from as c_char;
    }
    info.module = [0; clap_sys::string_sizes::CLAP_PATH_SIZE];
    info.min_value = 0.0;
    info.max_value = 2.0;
    info.default_value = 1.0;
    true
}

unsafe extern "C" fn param_value(plugin: *const clap_plugin, id: clap_id, value: *mut f64) -> bool {
    if id != 0 {
        return false;
    }
    // SAFETY: the host's out value.
    unsafe { *value = this(plugin).gain };
    true
}

unsafe extern "C" fn param_flush(
    plugin: *const clap_plugin,
    events: *const clap_sys::events::clap_input_events,
    _out: *const clap_sys::events::clap_output_events,
) {
    let this = this(plugin);
    read_events(this, events);
    if this.behaviour == Behaviour::Reentrant
        && let Some(params) = host_extension::<clap_host_params>(this.host, CLAP_EXT_PARAMS)
        && let Some(request) = params.request_flush
    {
        // SAFETY: allowed off the audio thread; asks for another flush from inside one.
        unsafe { request(this.host) };
    }
}

static STATE: clap_plugin_state = clap_plugin_state {
    save: Some(state_save),
    load: Some(state_load),
};
static NULL_STATE: clap_plugin_state = clap_plugin_state {
    save: None,
    load: None,
};

/// How long the slow-saving plugins take in `state.save`: several times what a host's
/// poll waits for a state it asked for in the background.
const SLOW_SAVE: std::time::Duration = std::time::Duration::from_millis(400);
/// What `slow-main` takes in each `on_main_thread`.
const SLOW_MAIN: std::time::Duration = std::time::Duration::from_millis(40);

unsafe extern "C" fn state_save(plugin: *const clap_plugin, stream: *const clap_ostream) -> bool {
    let this = this(plugin);
    match this.behaviour {
        Behaviour::SlowSave => std::thread::sleep(SLOW_SAVE),
        Behaviour::CrashSlowSave => {
            std::thread::sleep(SLOW_SAVE);
            std::process::abort();
        }
        _ => {}
    }
    let bytes = this.gain.to_le_bytes();
    // SAFETY: the host's stream, valid during the call.
    let stream = unsafe { &*stream };
    let Some(write) = stream.write else {
        return false;
    };
    unsafe { write(stream, bytes.as_ptr() as *const c_void, 8) == 8 }
}

unsafe extern "C" fn state_load(plugin: *const clap_plugin, stream: *const clap_istream) -> bool {
    let this = this(plugin);
    match this.behaviour {
        Behaviour::CrashStateLoad => std::process::abort(),
        Behaviour::HangMain => {
            if let Some(marker) = std::env::var_os(HANG_MARKER) {
                let _ = std::fs::write(marker, b"");
            }
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        _ => {}
    }
    // SAFETY: the host's stream, valid during the call.
    let stream = unsafe { &*stream };
    let Some(read) = stream.read else {
        return false;
    };
    let mut bytes = [0_u8; 8];
    if unsafe { read(stream, bytes.as_mut_ptr() as *mut c_void, 8) } != 8 {
        return false;
    }
    this.gain = f64::from_le_bytes(bytes);
    true
}

static LATENCY: clap_plugin_latency = clap_plugin_latency {
    get: Some(latency_get),
};
static NULL_LATENCY: clap_plugin_latency = clap_plugin_latency { get: None };

unsafe extern "C" fn latency_get(plugin: *const clap_plugin) -> u32 {
    let this = this(plugin);
    match this.behaviour {
        Behaviour::HugeLatency => u32::MAX,
        Behaviour::QuietLatency => (this.gain * 100.0).round() as u32,
        _ => this.latency,
    }
}

static GUI: clap_plugin_gui = clap_plugin_gui {
    is_api_supported: Some(gui_supported),
    get_preferred_api: None,
    create: Some(gui_create),
    destroy: Some(gui_destroy),
    set_scale: None,
    get_size: None,
    can_resize: None,
    get_resize_hints: None,
    adjust_size: None,
    set_size: None,
    set_parent: Some(gui_set_parent),
    set_transient: None,
    suggest_title: None,
    show: None,
    hide: None,
};
static NULL_GUI: clap_plugin_gui = clap_plugin_gui {
    is_api_supported: None,
    get_preferred_api: None,
    create: None,
    destroy: None,
    set_scale: None,
    get_size: None,
    can_resize: None,
    get_resize_hints: None,
    adjust_size: None,
    set_size: None,
    set_parent: None,
    set_transient: None,
    suggest_title: None,
    show: None,
    hide: None,
};

unsafe extern "C" fn gui_supported(_: *const clap_plugin, _: *const c_char, _: bool) -> bool {
    true
}

unsafe extern "C" fn gui_create(plugin: *const clap_plugin, _: *const c_char, _: bool) -> bool {
    if this(plugin).behaviour == Behaviour::CrashGui {
        std::process::abort();
    }
    true
}

unsafe extern "C" fn gui_destroy(_: *const clap_plugin) {}

unsafe extern "C" fn gui_set_parent(_: *const clap_plugin, _: *const clap_window) -> bool {
    true
}

unsafe extern "C" fn factory_count(_: *const clap_plugin_factory) -> u32 {
    BEHAVIOURS.len() as u32
}

unsafe extern "C" fn factory_descriptor(
    _: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    DESCRIPTORS
        .0
        .get(index as usize)
        .map_or(ptr::null(), |descriptor| descriptor as *const _)
}

unsafe extern "C" fn factory_create(
    _: *const clap_plugin_factory,
    host: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    // SAFETY: a NUL-terminated ID from the host.
    let id = unsafe { CStr::from_ptr(id) };
    let Some(index) = BEHAVIOURS.iter().position(|(_, known, _)| *known == id) else {
        return ptr::null();
    };
    let behaviour = BEHAVIOURS[index].0;
    let null = behaviour == Behaviour::NullVtable;
    let plugin = Box::into_raw(Box::new(Plugin {
        clap: clap_plugin {
            desc: &DESCRIPTORS.0[index],
            plugin_data: ptr::null_mut(),
            init: Some(init),
            destroy: Some(destroy),
            activate: if null { None } else { Some(activate) },
            deactivate: if null { None } else { Some(deactivate) },
            start_processing: if null { None } else { Some(start_processing) },
            stop_processing: if null { None } else { Some(stop_processing) },
            reset: if null { None } else { Some(reset) },
            process: if null { None } else { Some(process) },
            get_extension: Some(get_extension),
            on_main_thread: if null { None } else { Some(on_main_thread) },
        },
        host,
        behaviour,
        gain: 1.0,
        latency: if behaviour == Behaviour::LatencyInProcess {
            64
        } else {
            0
        },
        max_frames: 0,
        blocks: 0,
    }));
    // SAFETY: just allocated.
    unsafe {
        (*plugin).clap.plugin_data = plugin as *mut c_void;
        &(*plugin).clap
    }
}

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(factory_count),
    get_plugin_descriptor: Some(factory_descriptor),
    create_plugin: Some(factory_create),
};

unsafe extern "C" fn entry_init(_path: *const c_char) -> bool {
    // The crashes are on purpose: no core dump for them. Where cores go to a handler
    // (systemd-coredump), the process isn't gone until its core is written, which can
    // take seconds and outlast the host's call timeout, so a crash reads as a hang.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
    }
    true
}

unsafe extern "C" fn entry_deinit() {}

unsafe extern "C" fn entry_factory(id: *const c_char) -> *const c_void {
    // SAFETY: a NUL-terminated ID from the host.
    if unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        &FACTORY as *const _ as *const c_void
    } else {
        ptr::null()
    }
}

#[allow(non_upper_case_globals, reason = "CLAP names the symbol")]
#[unsafe(no_mangle)]
/// The CLAP entry point.
pub static clap_entry: clap_plugin_entry = clap_plugin_entry {
    clap_version: CLAP_VERSION,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(entry_factory),
};

/// Test hooks: `(nested thread-pool requests refused, tasks run, on_main_thread calls,
/// timers refused to the audio thread, parameter events without their cookie,
/// stop_processing calls off the audio thread)`.
///
/// # Safety
///
/// `out` is null or points at six writable `u32`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nova_misbehave_counters(out: *mut [u32; 6]) {
    // SAFETY: the caller's pointer, as documented.
    if let Some(out) = unsafe { out.as_mut() } {
        *out = [
            NESTED_EXEC_REFUSED.load(Ordering::Relaxed),
            TASKS_RUN.load(Ordering::Relaxed),
            MAIN_THREAD_CALLBACKS.load(Ordering::Relaxed),
            TIMER_FROM_AUDIO_REFUSED.load(Ordering::Relaxed),
            MISSING_COOKIES.load(Ordering::Relaxed),
            STOPS_OFF_AUDIO.load(Ordering::Relaxed),
        ];
    }
}
