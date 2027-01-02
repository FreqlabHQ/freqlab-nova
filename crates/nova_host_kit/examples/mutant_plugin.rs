//! A CLAP effect that changes everything but its type from one build to the next, for the
//! host kit's hot-reload tests: `com.freqlab.test.mutant`, "Nova Mutant".
//!
//! Its build number comes from its bundle's name (`Mutant 2.clap` is build 2; anything
//! else is build 1), so a test makes builds by copying the one library under new names:
//!
//! | | Build 1 | Build 2 | Build 3 |
//! | --- | --- | --- | --- |
//! | Parameters | 0 Gain, 1 Cutoff (20–20000), 2 Mode (4 choices), 3 Mix | 10 Drive added, Cutoff narrowed to 20–10000, Mode renamed Character, ID 3 reused for Width (8 steps) | Mix back as ID 30 |
//! | Audio | stereo in, stereo out | + stereo sidechain in, + mono aux out | mono in, mono out |
//! | Notes | in: CLAP | in: MIDI, out: MIDI | in: CLAP and MIDI 2.0 |
//! | Latency, tail | 0, 0 | 64, 1000 | 128, 0 |
//! | State | `M1` | `M2` (refuses `M1`) | `M3` (reads `M2` too) |
//!
//! Audio: the main output is the main input (its first channel for extra outputs) times
//! Gain; other outputs are silent. Every note and MIDI event in is echoed out, so a test
//! sees what reached it in which dialect.
//!
//! The state `MN` (which no build saves) swaps the note ports of the running instance, its
//! inputs for its outputs' dialects and the other way round, and asks the host to rescan
//! them.

#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "test-only FFI calls, not documented one by one"
)]
#![allow(
    clippy::missing_safety_doc,
    reason = "the unsafe functions are CLAP's callbacks, whose contract is the CLAP ABI"
)]

use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, CLAP_EVENT_MIDI_SYSEX, CLAP_EVENT_MIDI2,
    CLAP_EVENT_NOTE_CHOKE, CLAP_EVENT_NOTE_EXPRESSION, CLAP_EVENT_NOTE_OFF, CLAP_EVENT_NOTE_ON,
    CLAP_EVENT_PARAM_VALUE, clap_event_param_value, clap_input_events, clap_output_events,
};
use clap_sys::ext::audio_ports::{
    CLAP_AUDIO_PORT_IS_MAIN, CLAP_EXT_AUDIO_PORTS, CLAP_PORT_MONO, CLAP_PORT_STEREO,
    clap_audio_port_info, clap_plugin_audio_ports,
};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_plugin_latency};
use clap_sys::ext::note_ports::{
    CLAP_EXT_NOTE_PORTS, CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, CLAP_NOTE_DIALECT_MIDI2,
    CLAP_NOTE_PORTS_RESCAN_ALL, clap_host_note_ports, clap_note_port_info, clap_plugin_note_ports,
};
use clap_sys::ext::params::{
    CLAP_EXT_PARAMS, CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_ENUM, CLAP_PARAM_IS_STEPPED,
    clap_param_info, clap_plugin_params,
};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_plugin_state};
use clap_sys::ext::tail::{CLAP_EXT_TAIL, clap_plugin_tail};
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::host::clap_host;
use clap_sys::id::{CLAP_INVALID_ID, clap_id};
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{CLAP_PROCESS_CONTINUE, clap_process, clap_process_status};
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::CLAP_VERSION;

struct Param {
    id: u32,
    name: &'static str,
    min: f64,
    max: f64,
    default: f64,
    flags: u32,
    unit: &'static str,
}

const fn param(id: u32, name: &'static str, min: f64, max: f64, default: f64) -> Param {
    Param {
        id,
        name,
        min,
        max,
        default,
        flags: CLAP_PARAM_IS_AUTOMATABLE,
        unit: "",
    }
}

const CHOICE: u32 = CLAP_PARAM_IS_AUTOMATABLE | CLAP_PARAM_IS_STEPPED | CLAP_PARAM_IS_ENUM;
const STEPS: u32 = CLAP_PARAM_IS_AUTOMATABLE | CLAP_PARAM_IS_STEPPED;

const GAIN: Param = param(0, "Gain", 0.0, 1.0, 1.0);
const CUTOFF: Param = Param {
    unit: " Hz",
    ..param(1, "Cutoff", 20.0, 20_000.0, 1000.0)
};
const NARROW_CUTOFF: Param = Param {
    max: 10_000.0,
    ..CUTOFF
};
const DRIVE: Param = param(10, "Drive", 0.0, 1.0, 0.0);
const CHARACTER: Param = Param {
    flags: CHOICE,
    ..param(2, "Character", 0.0, 3.0, 0.0)
};
const WIDTH: Param = Param {
    flags: STEPS,
    ..param(3, "Width", 0.0, 7.0, 0.0)
};

/// One build's shape.
struct Build {
    params: &'static [Param],
    inputs: &'static [u32],
    outputs: &'static [u32],
    notes_in: u32,
    notes_out: u32,
    latency: u32,
    tail: u32,
    state: &'static [u8; 2],
    /// The state tags it reads.
    reads: &'static [&'static [u8; 2]],
}

static BUILDS: [Build; 3] = [
    Build {
        params: &[
            GAIN,
            CUTOFF,
            Param {
                flags: CHOICE,
                ..param(2, "Mode", 0.0, 3.0, 0.0)
            },
            param(3, "Mix", 0.0, 1.0, 1.0),
        ],
        inputs: &[2],
        outputs: &[2],
        notes_in: CLAP_NOTE_DIALECT_CLAP,
        notes_out: 0,
        latency: 0,
        tail: 0,
        state: b"M1",
        reads: &[b"M1"],
    },
    Build {
        params: &[DRIVE, GAIN, NARROW_CUTOFF, CHARACTER, WIDTH],
        inputs: &[2, 2],
        outputs: &[2, 1],
        notes_in: CLAP_NOTE_DIALECT_MIDI,
        notes_out: CLAP_NOTE_DIALECT_MIDI,
        latency: 64,
        tail: 1000,
        state: b"M2",
        reads: &[b"M2"],
    },
    Build {
        params: &[
            DRIVE,
            GAIN,
            NARROW_CUTOFF,
            CHARACTER,
            WIDTH,
            param(30, "Mix", 0.0, 1.0, 1.0),
        ],
        inputs: &[1],
        outputs: &[1],
        notes_in: CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI2,
        notes_out: 0,
        latency: 128,
        tail: 0,
        state: b"M3",
        reads: &[b"M2", b"M3"],
    },
];

/// The build this library is, from its bundle's name (set by `clap_entry.init`).
static BUILD: AtomicU32 = AtomicU32::new(1);

fn build() -> &'static Build {
    let index = BUILD.load(Ordering::Relaxed).clamp(1, BUILDS.len() as u32) as usize - 1;
    &BUILDS[index]
}

struct Descriptor(clap_plugin_descriptor);
// SAFETY: static strings only.
unsafe impl Sync for Descriptor {}
struct Features([*const c_char; 2]);
// SAFETY: static strings only.
unsafe impl Sync for Features {}
static FEATURES: Features = Features([c"audio-effect".as_ptr(), ptr::null()]);

static DESCRIPTOR: Descriptor = Descriptor(clap_plugin_descriptor {
    clap_version: CLAP_VERSION,
    id: c"com.freqlab.test.mutant".as_ptr(),
    name: c"Nova Mutant".as_ptr(),
    vendor: c"Freqlab".as_ptr(),
    url: c"".as_ptr(),
    manual_url: c"".as_ptr(),
    support_url: c"".as_ptr(),
    version: c"1.0.0".as_ptr(),
    description: c"".as_ptr(),
    features: FEATURES.0.as_ptr(),
});

struct Plugin {
    plugin: clap_plugin,
    host: *const clap_host,
    build: &'static Build,
    /// The note ports are swapped (state `MN`).
    notes_swapped: std::sync::atomic::AtomicBool,
    /// Each parameter's value (`f64` bits), in the build's order.
    values: Vec<AtomicU64>,
}

impl Plugin {
    /// The dialects of the note input (`input`) or output, 0 for none.
    fn notes(&self, input: bool) -> u32 {
        let swapped = self.notes_swapped.load(Ordering::Relaxed);
        if input != swapped {
            self.build.notes_in
        } else {
            self.build.notes_out
        }
    }

    /// Swaps the note ports and asks the host to rescan them.
    fn swap_notes(&self) {
        self.notes_swapped.fetch_xor(true, Ordering::Relaxed);
        // SAFETY: the host this instance was made for, alive while it is.
        let host = unsafe { &*self.host };
        let Some(get_extension) = host.get_extension else {
            return;
        };
        let ports = unsafe { get_extension(self.host, CLAP_EXT_NOTE_PORTS.as_ptr()) }
            .cast::<clap_host_note_ports>();
        if let Some(rescan) = unsafe { ports.as_ref() }.and_then(|ports| ports.rescan) {
            unsafe { rescan(self.host, CLAP_NOTE_PORTS_RESCAN_ALL) };
        }
    }

    fn index(&self, id: clap_id) -> Option<usize> {
        self.build.params.iter().position(|p| p.id == id)
    }

    fn value(&self, index: usize) -> f64 {
        f64::from_bits(self.values[index].load(Ordering::Relaxed))
    }

    fn set(&self, id: clap_id, value: f64) {
        if let Some(index) = self.index(id) {
            let param = &self.build.params[index];
            let value = value.clamp(param.min, param.max);
            self.values[index].store(value.to_bits(), Ordering::Relaxed);
        }
    }
}

unsafe fn this<'a>(plugin: *const clap_plugin) -> &'a Plugin {
    // SAFETY: `plugin_data` is the `Plugin` that `create_plugin` boxed.
    unsafe { &*((*plugin).plugin_data as *const Plugin) }
}

unsafe extern "C" fn init(_: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    // SAFETY: made by `create_plugin`, destroyed once.
    drop(unsafe { Box::from_raw((*plugin).plugin_data as *mut Plugin) });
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
unsafe extern "C" fn on_main_thread(_: *const clap_plugin) {}

/// Takes parameter values, and echoes notes and MIDI to `out`.
unsafe fn read_events(
    plugin: &Plugin,
    events: *const clap_input_events,
    out: *const clap_output_events,
) {
    // SAFETY (whole function): the host's event lists, for the call.
    let events = unsafe { &*events };
    let (Some(size), Some(get)) = (events.size, events.get) else {
        return;
    };
    for index in 0..unsafe { size(events) } {
        let header = unsafe { get(events, index) };
        if header.is_null() || unsafe { (*header).space_id } != CLAP_CORE_EVENT_SPACE_ID {
            continue;
        }
        match unsafe { (*header).type_ } {
            CLAP_EVENT_PARAM_VALUE => {
                let event = unsafe { &*(header as *const clap_event_param_value) };
                plugin.set(event.param_id, event.value);
            }
            CLAP_EVENT_NOTE_ON
            | CLAP_EVENT_NOTE_OFF
            | CLAP_EVENT_NOTE_CHOKE
            | CLAP_EVENT_NOTE_EXPRESSION
            | CLAP_EVENT_MIDI
            | CLAP_EVENT_MIDI2
            | CLAP_EVENT_MIDI_SYSEX => {
                if let Some(out) = unsafe { out.as_ref() }
                    && let Some(push) = out.try_push
                {
                    unsafe { push(out, header) };
                }
            }
            _ => {}
        }
    }
}

unsafe extern "C" fn process(
    plugin: *const clap_plugin,
    process: *const clap_process,
) -> clap_process_status {
    // SAFETY (whole function): the host's process data and buffers, for the call.
    let (plugin, process) = unsafe { (this(plugin), &*process) };
    unsafe { read_events(plugin, process.in_events, process.out_events) };
    let gain = plugin.index(GAIN.id).map_or(1.0, |i| plugin.value(i)) as f32;
    let frames = process.frames_count as usize;
    let input = (process.audio_inputs_count > 0)
        .then(|| unsafe { &*process.audio_inputs })
        .filter(|bus| bus.channel_count > 0 && !bus.data32.is_null());
    for bus in 0..process.audio_outputs_count as usize {
        let output = unsafe { &*process.audio_outputs.add(bus) };
        if output.data32.is_null() {
            continue;
        }
        for channel in 0..output.channel_count as usize {
            let out =
                unsafe { std::slice::from_raw_parts_mut(*output.data32.add(channel), frames) };
            match input.filter(|_| bus == 0) {
                Some(input) => {
                    let from = channel.min(input.channel_count as usize - 1);
                    let samples =
                        unsafe { std::slice::from_raw_parts(*input.data32.add(from), frames) };
                    for (y, x) in out.iter_mut().zip(samples) {
                        *y = x * gain;
                    }
                }
                None => out.fill(0.0),
            }
        }
    }
    CLAP_PROCESS_CONTINUE
}

fn write_text(to: &mut [c_char], text: &str) {
    for (to, from) in to.iter_mut().zip(text.bytes().chain([0])) {
        *to = from as c_char;
    }
    if let Some(last) = to.last_mut() {
        *last = 0;
    }
}

unsafe extern "C" fn params_count(plugin: *const clap_plugin) -> u32 {
    unsafe { this(plugin) }.build.params.len() as u32
}

unsafe extern "C" fn params_info(
    plugin: *const clap_plugin,
    index: u32,
    info: *mut clap_param_info,
) -> bool {
    let Some(param) = unsafe { this(plugin) }.build.params.get(index as usize) else {
        return false;
    };
    let mut name = [0; 256];
    write_text(&mut name, param.name);
    // SAFETY: the host's info struct.
    unsafe {
        *info = clap_param_info {
            id: param.id,
            flags: param.flags,
            cookie: ptr::null_mut(),
            name,
            module: [0; 1024],
            min_value: param.min,
            max_value: param.max,
            default_value: param.default,
        };
    }
    true
}

unsafe extern "C" fn params_value(
    plugin: *const clap_plugin,
    id: clap_id,
    value: *mut f64,
) -> bool {
    let plugin = unsafe { this(plugin) };
    let Some(index) = plugin.index(id) else {
        return false;
    };
    // SAFETY: the host's out-pointer.
    unsafe { *value = plugin.value(index) };
    true
}

unsafe extern "C" fn params_text(
    plugin: *const clap_plugin,
    id: clap_id,
    value: f64,
    text: *mut c_char,
    capacity: u32,
) -> bool {
    let plugin = unsafe { this(plugin) };
    let Some(param) = plugin.index(id).map(|i| &plugin.build.params[i]) else {
        return false;
    };
    let shown = if param.flags & CLAP_PARAM_IS_STEPPED != 0 {
        format!("{}{}", value.round(), param.unit)
    } else if param.unit.is_empty() {
        format!("{value:.2}")
    } else {
        format!("{value:.0}{}", param.unit)
    };
    // SAFETY: the host's buffer of `capacity` characters.
    let buffer = unsafe { std::slice::from_raw_parts_mut(text, capacity as usize) };
    write_text(buffer, &shown);
    true
}

unsafe extern "C" fn params_parse(
    plugin: *const clap_plugin,
    id: clap_id,
    text: *const c_char,
    value: *mut f64,
) -> bool {
    let plugin = unsafe { this(plugin) };
    let Some(param) = plugin.index(id).map(|i| &plugin.build.params[i]) else {
        return false;
    };
    // SAFETY: a NUL-terminated string from the host.
    let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    let number = text.trim().trim_end_matches(param.unit.trim()).trim();
    match number.parse::<f64>() {
        Ok(parsed) => {
            // SAFETY: the host's out-pointer.
            unsafe { *value = parsed };
            true
        }
        Err(_) => false,
    }
}

unsafe extern "C" fn params_flush(
    plugin: *const clap_plugin,
    events: *const clap_input_events,
    out: *const clap_output_events,
) {
    unsafe { read_events(this(plugin), events, out) };
}

static PARAMS: clap_plugin_params = clap_plugin_params {
    count: Some(params_count),
    get_info: Some(params_info),
    get_value: Some(params_value),
    value_to_text: Some(params_text),
    text_to_value: Some(params_parse),
    flush: Some(params_flush),
};

unsafe extern "C" fn audio_ports_count(plugin: *const clap_plugin, input: bool) -> u32 {
    let build = unsafe { this(plugin) }.build;
    (if input { build.inputs } else { build.outputs }).len() as u32
}

unsafe extern "C" fn audio_ports_get(
    plugin: *const clap_plugin,
    index: u32,
    input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    let build = unsafe { this(plugin) }.build;
    let ports = if input { build.inputs } else { build.outputs };
    let Some(&channels) = ports.get(index as usize) else {
        return false;
    };
    let mut name = [0; 256];
    write_text(&mut name, if index == 0 { "Main" } else { "Aux" });
    // SAFETY: the host's info struct.
    unsafe {
        *info = clap_audio_port_info {
            id: index,
            name,
            flags: if index == 0 {
                CLAP_AUDIO_PORT_IS_MAIN
            } else {
                0
            },
            channel_count: channels,
            port_type: if channels == 1 {
                CLAP_PORT_MONO.as_ptr()
            } else {
                CLAP_PORT_STEREO.as_ptr()
            },
            in_place_pair: CLAP_INVALID_ID,
        };
    }
    true
}

static AUDIO_PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports {
    count: Some(audio_ports_count),
    get: Some(audio_ports_get),
};

unsafe extern "C" fn note_ports_count(plugin: *const clap_plugin, input: bool) -> u32 {
    u32::from(unsafe { this(plugin) }.notes(input) != 0)
}

unsafe extern "C" fn note_ports_get(
    plugin: *const clap_plugin,
    index: u32,
    input: bool,
    info: *mut clap_note_port_info,
) -> bool {
    let dialects = unsafe { this(plugin) }.notes(input);
    if index != 0 || dialects == 0 {
        return false;
    }
    let mut name = [0; 256];
    write_text(&mut name, "Notes");
    // SAFETY: the host's info struct.
    unsafe {
        *info = clap_note_port_info {
            id: 0,
            supported_dialects: dialects,
            preferred_dialect: 1 << dialects.trailing_zeros(),
            name,
        };
    }
    true
}

static NOTE_PORTS: clap_plugin_note_ports = clap_plugin_note_ports {
    count: Some(note_ports_count),
    get: Some(note_ports_get),
};

unsafe extern "C" fn latency_get(plugin: *const clap_plugin) -> u32 {
    unsafe { this(plugin) }.build.latency
}

static LATENCY: clap_plugin_latency = clap_plugin_latency {
    get: Some(latency_get),
};

unsafe extern "C" fn tail_get(plugin: *const clap_plugin) -> u32 {
    unsafe { this(plugin) }.build.tail
}

static TAIL: clap_plugin_tail = clap_plugin_tail {
    get: Some(tail_get),
};

/// The state: the build's tag, then `(id: u32 LE, value: f64 LE)` per parameter.
unsafe extern "C" fn state_save(plugin: *const clap_plugin, stream: *const clap_ostream) -> bool {
    let plugin = unsafe { this(plugin) };
    let mut bytes = plugin.build.state.to_vec();
    for (index, param) in plugin.build.params.iter().enumerate() {
        bytes.extend_from_slice(&param.id.to_le_bytes());
        bytes.extend_from_slice(&plugin.value(index).to_le_bytes());
    }
    // SAFETY: the host's stream, for the call.
    let stream = unsafe { &*stream };
    let Some(write) = stream.write else {
        return false;
    };
    let mut at = 0;
    while at < bytes.len() {
        let written = unsafe {
            write(
                stream,
                bytes[at..].as_ptr().cast(),
                (bytes.len() - at) as u64,
            )
        };
        if written <= 0 {
            return false;
        }
        at += written as usize;
    }
    true
}

unsafe extern "C" fn state_load(plugin: *const clap_plugin, stream: *const clap_istream) -> bool {
    let plugin = unsafe { this(plugin) };
    // SAFETY: the host's stream, for the call.
    let stream = unsafe { &*stream };
    let Some(read) = stream.read else {
        return false;
    };
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 256];
    loop {
        let got = unsafe { read(stream, chunk.as_mut_ptr().cast(), chunk.len() as u64) };
        if got <= 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..got as usize]);
    }
    if bytes == b"MN" {
        plugin.swap_notes();
        return true;
    }
    let Some((tag, values)) = bytes.split_first_chunk::<2>() else {
        return false;
    };
    if !plugin.build.reads.contains(&tag) || values.len() % 12 != 0 {
        return false;
    }
    for &[a, b, c, d, value @ ..] in values.as_chunks::<12>().0 {
        plugin.set(u32::from_le_bytes([a, b, c, d]), f64::from_le_bytes(value));
    }
    true
}

static STATE: clap_plugin_state = clap_plugin_state {
    save: Some(state_save),
    load: Some(state_load),
};

unsafe extern "C" fn get_extension(_: *const clap_plugin, id: *const c_char) -> *const c_void {
    // SAFETY: a NUL-terminated extension ID.
    let id = unsafe { CStr::from_ptr(id) };
    let extension: *const c_void = if id == CLAP_EXT_PARAMS {
        (&PARAMS as *const clap_plugin_params).cast()
    } else if id == CLAP_EXT_AUDIO_PORTS {
        (&AUDIO_PORTS as *const clap_plugin_audio_ports).cast()
    } else if id == CLAP_EXT_NOTE_PORTS {
        (&NOTE_PORTS as *const clap_plugin_note_ports).cast()
    } else if id == CLAP_EXT_LATENCY {
        (&LATENCY as *const clap_plugin_latency).cast()
    } else if id == CLAP_EXT_TAIL {
        (&TAIL as *const clap_plugin_tail).cast()
    } else if id == CLAP_EXT_STATE {
        (&STATE as *const clap_plugin_state).cast()
    } else {
        ptr::null()
    };
    extension
}

unsafe extern "C" fn factory_count(_: *const clap_plugin_factory) -> u32 {
    1
}

unsafe extern "C" fn factory_descriptor(
    _: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    if index == 0 {
        &DESCRIPTOR.0
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn create_plugin(
    _: *const clap_plugin_factory,
    host: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    // SAFETY: a NUL-terminated plugin ID.
    if unsafe { CStr::from_ptr(id) } != unsafe { CStr::from_ptr(DESCRIPTOR.0.id) } {
        return ptr::null();
    }
    let build = build();
    let plugin = Box::into_raw(Box::new(Plugin {
        plugin: clap_plugin {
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
        },
        host,
        build,
        notes_swapped: std::sync::atomic::AtomicBool::new(false),
        values: build
            .params
            .iter()
            .map(|p| AtomicU64::new(p.default.to_bits()))
            .collect(),
    }));
    // SAFETY: just made; `plugin_data` points back at the box.
    unsafe {
        (*plugin).plugin.plugin_data = plugin.cast();
        &(*plugin).plugin
    }
}

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(factory_count),
    get_plugin_descriptor: Some(factory_descriptor),
    create_plugin: Some(create_plugin),
};

/// The build number in a bundle path's name: `…/Mutant 3.clap` is 3.
fn build_of(path: &str) -> u32 {
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let digits: String = stem
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse().unwrap_or(1)
}

unsafe extern "C" fn entry_init(path: *const c_char) -> bool {
    if !path.is_null() {
        // SAFETY: a NUL-terminated path from the host.
        let path = unsafe { CStr::from_ptr(path) }.to_string_lossy();
        BUILD.store(build_of(&path), Ordering::Relaxed);
    }
    true
}
unsafe extern "C" fn entry_deinit() {}
unsafe extern "C" fn entry_factory(id: *const c_char) -> *const c_void {
    // SAFETY: a NUL-terminated factory ID.
    if unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        (&FACTORY as *const clap_plugin_factory).cast()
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
