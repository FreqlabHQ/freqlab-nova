//! Asking a plugin without CLAP configurable-audio-ports for another channel count must
//! leave it active and processing: a host that deactivates before it finds the extension
//! missing hands the next process call a stopped plugin.
//!
//! Every Nova plugin offers configurable-audio-ports, so no example can stand in: the
//! fixture is the smallest CLAP plugin that doesn't (stereo in and out, audio-ports only),
//! which passes audio through and refuses to process while inactive or stopped.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]
#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "test-only FFI calls, not documented one by one"
)]

use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};

use clap_sys::ext::audio_ports::{
    CLAP_AUDIO_PORT_IS_MAIN, CLAP_EXT_AUDIO_PORTS, CLAP_PORT_STEREO, clap_audio_port_info,
    clap_plugin_audio_ports,
};
use clap_sys::{
    entry::clap_plugin_entry,
    factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory},
    host::clap_host,
    id::CLAP_INVALID_ID,
    plugin::{clap_plugin, clap_plugin_descriptor},
    process::{CLAP_PROCESS_CONTINUE, CLAP_PROCESS_ERROR, clap_process, clap_process_status},
    version::CLAP_VERSION,
};
use nova_clap_host::ClapTestHost;

const ID: &CStr = c"com.freqlab.test.no-configurable-ports";

static ACTIVE: AtomicBool = AtomicBool::new(false);
static PROCESSING: AtomicBool = AtomicBool::new(false);
/// Process calls the plugin got while inactive or stopped (a host bug).
static STOPPED_PROCESS_CALLS: AtomicU32 = AtomicU32::new(0);
static DEACTIVATIONS: AtomicU32 = AtomicU32::new(0);

/// Lets the descriptor and plugin structs (raw pointers to 'static data) be statics.
struct Static<T>(T);
// SAFETY: only ever read, and every pointer inside points at 'static immutable data.
unsafe impl<T> Sync for Static<T> {}

static FEATURES: Static<[*const c_char; 2]> = Static([c"audio-effect".as_ptr(), ptr::null()]);

static DESCRIPTOR: Static<clap_plugin_descriptor> = Static(clap_plugin_descriptor {
    clap_version: CLAP_VERSION,
    id: ID.as_ptr(),
    name: c"No Configurable Ports".as_ptr(),
    vendor: c"".as_ptr(),
    url: c"".as_ptr(),
    manual_url: c"".as_ptr(),
    support_url: c"".as_ptr(),
    version: c"1".as_ptr(),
    description: c"".as_ptr(),
    features: &FEATURES.0 as *const [*const c_char; 2] as *const *const c_char,
});

static PLUGIN: Static<clap_plugin> = Static(clap_plugin {
    desc: &DESCRIPTOR.0,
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
});

static AUDIO_PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports {
    count: Some(port_count),
    get: Some(port_get),
};

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(plugin_count),
    get_plugin_descriptor: Some(plugin_descriptor),
    create_plugin: Some(create_plugin),
};

static ENTRY: clap_plugin_entry = clap_plugin_entry {
    clap_version: CLAP_VERSION,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(get_factory),
};

unsafe extern "C" fn entry_init(_path: *const c_char) -> bool {
    true
}

unsafe extern "C" fn entry_deinit() {}

unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
    if unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        &FACTORY as *const clap_plugin_factory as *const c_void
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn plugin_count(_factory: *const clap_plugin_factory) -> u32 {
    1
}

unsafe extern "C" fn plugin_descriptor(
    _factory: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    if index == 0 {
        &DESCRIPTOR.0
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn create_plugin(
    _factory: *const clap_plugin_factory,
    _host: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    if unsafe { CStr::from_ptr(id) } == ID {
        &PLUGIN.0
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn init(_plugin: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn destroy(_plugin: *const clap_plugin) {}

unsafe extern "C" fn activate(
    _plugin: *const clap_plugin,
    _rate: f64,
    _min: u32,
    _max: u32,
) -> bool {
    ACTIVE.store(true, SeqCst);
    true
}

unsafe extern "C" fn deactivate(_plugin: *const clap_plugin) {
    ACTIVE.store(false, SeqCst);
    DEACTIVATIONS.fetch_add(1, SeqCst);
}

unsafe extern "C" fn start_processing(_plugin: *const clap_plugin) -> bool {
    PROCESSING.store(true, SeqCst);
    true
}

unsafe extern "C" fn stop_processing(_plugin: *const clap_plugin) {
    PROCESSING.store(false, SeqCst);
}

unsafe extern "C" fn reset(_plugin: *const clap_plugin) {}

unsafe extern "C" fn on_main_thread(_plugin: *const clap_plugin) {}

/// Copies the stereo input to the output; an error while inactive or stopped.
unsafe extern "C" fn process(
    _plugin: *const clap_plugin,
    process: *const clap_process,
) -> clap_process_status {
    if !(ACTIVE.load(SeqCst) && PROCESSING.load(SeqCst)) {
        STOPPED_PROCESS_CALLS.fetch_add(1, SeqCst);
        return CLAP_PROCESS_ERROR;
    }
    // SAFETY: the host passes one stereo 32-bit buffer each way, `frames_count` long.
    unsafe {
        let process = &*process;
        let frames = process.frames_count as usize;
        let input = &*process.audio_inputs;
        let output = &*process.audio_outputs;
        for channel in 0..2 {
            let from = *input.data32.add(channel);
            let to = *output.data32.add(channel);
            ptr::copy_nonoverlapping(from, to, frames);
        }
    }
    CLAP_PROCESS_CONTINUE
}

/// Only audio-ports: in particular no configurable-audio-ports.
unsafe extern "C" fn get_extension(
    _plugin: *const clap_plugin,
    id: *const c_char,
) -> *const c_void {
    if unsafe { CStr::from_ptr(id) } == CLAP_EXT_AUDIO_PORTS {
        &AUDIO_PORTS as *const clap_plugin_audio_ports as *const c_void
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn port_count(_plugin: *const clap_plugin, _is_input: bool) -> u32 {
    1
}

unsafe extern "C" fn port_get(
    _plugin: *const clap_plugin,
    index: u32,
    is_input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    if index != 0 {
        return false;
    }
    // SAFETY: the host passes a writable info struct.
    let info = unsafe { &mut *info };
    info.id = if is_input { 0 } else { 1 };
    info.name = [0; clap_sys::string_sizes::CLAP_NAME_SIZE];
    info.flags = CLAP_AUDIO_PORT_IS_MAIN;
    info.channel_count = 2;
    info.port_type = CLAP_PORT_STEREO.as_ptr();
    info.in_place_pair = CLAP_INVALID_ID;
    true
}

fn host() -> ClapTestHost {
    // SAFETY: ENTRY is a valid 'static clap_plugin_entry.
    let mut host = unsafe {
        ClapTestHost::new(
            &ENTRY as *const clap_plugin_entry as usize,
            ID.to_str().unwrap(),
        )
    };
    host.activate(48_000.0, 1, 256);
    host
}

/// Processes one block of a ramp and checks it came back unchanged.
fn assert_processes(host: &mut ClapTestHost, after: &str) {
    let ramp: Vec<f32> = (0..64).map(|i| i as f32 / 64.0).collect();
    let out = host.process(64, &[ramp.clone(), ramp.clone()], &[], None);
    assert_eq!(
        STOPPED_PROCESS_CALLS.load(SeqCst),
        0,
        "after {after}: process reached a stopped plugin"
    );
    assert_eq!(out.status, CLAP_PROCESS_CONTINUE, "after {after}");
    assert_eq!(out.audio, [ramp.clone(), ramp], "after {after}");
}

// One test function: the fixture's state is process-wide.
#[test]
fn a_refused_configuration_without_the_extension_leaves_the_plugin_running() {
    let mut host = host();
    assert_processes(&mut host, "activation");

    assert!(!host.configure_main_ports(1, None), "nothing to configure");
    assert_processes(&mut host, "configure_main_ports");
    assert!(!host.configure_main_ports_split(1, 2));
    assert_processes(&mut host, "configure_main_ports_split");
    assert!(!host.configure_main_ambisonic(1));
    assert_processes(&mut host, "configure_main_ambisonic");

    assert_eq!(
        DEACTIVATIONS.load(SeqCst),
        0,
        "nothing to reconfigure, so no restart either"
    );
    assert_eq!(host.input_ports(), [2]);
    assert_eq!(host.output_ports(), [2]);
    drop(host);
    assert!(!ACTIVE.load(SeqCst) && !PROCESSING.load(SeqCst));
}
