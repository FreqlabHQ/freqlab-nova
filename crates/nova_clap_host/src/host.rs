//! A minimal in-process CLAP host for a plugin's integration tests and benchmarks.
//!
//! It drives a plugin through its real `clap_entry`, so tests cover Nova's processor (block
//! splitting, events, bypass, state loads, tail) and not just the DSP.
//!
//! It is single-threaded and opens no window: the GUI extension is only queried, through
//! [`ClapTestHost::with_gui`]. It offers the tail, latency, audio-ports, note-ports (on
//! request), track-info (once set), transport-control, timer-support and, on Unix,
//! posix-fd-support host extensions, clap-wrapper's host information for
//! [`ClapTestHost::wrapped`], and f32 or f64 buffers. Every audio port is
//! connected. Main-thread callbacks run on [`ClapTestHost::run_main_thread`], and timers and
//! fds too on [`ClapTestHost::run_main_loop_once`].
//!
//! ```no_run
//! use nova_clap_host::{ClapTestHost, TestEvent};
//!
//! // The plugin crate's entry (`nova::test_host!` declares it the same way).
//! unsafe extern "C" { fn get_clap_entry() -> usize; }
//! // SAFETY: get_clap_entry returns the plugin's static entry.
//! let mut host = unsafe { ClapTestHost::new(get_clap_entry(), "com.example.plugin") };
//! host.activate(48_000.0, 1, 512);
//! let input = [vec![0.0; 256], vec![0.0; 256]];
//! let out = host.process(256, &input, &[TestEvent::note_on(0, 60, 1.0, -1)], None);
//! ```

use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, CLAP_EVENT_MIDI_SYSEX, CLAP_EVENT_NOTE_END,
    CLAP_EVENT_NOTE_OFF, CLAP_EVENT_NOTE_ON, CLAP_EVENT_PARAM_VALUE,
    CLAP_TRANSPORT_HAS_BEATS_TIMELINE, CLAP_TRANSPORT_HAS_TEMPO, CLAP_TRANSPORT_IS_PLAYING,
    clap_event_header, clap_event_midi, clap_event_midi_sysex, clap_event_note,
    clap_event_param_value, clap_event_transport, clap_input_events, clap_output_events,
};
use clap_sys::ext::audio_ports::{
    CLAP_EXT_AUDIO_PORTS, clap_audio_port_info, clap_plugin_audio_ports,
};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_plugin_state};
use clap_sys::ext::tail::{CLAP_EXT_TAIL, clap_plugin_tail};
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::fixedpoint::CLAP_BEATTIME_FACTOR;
use clap_sys::host::clap_host;
use clap_sys::plugin::clap_plugin;
use clap_sys::process::clap_process;
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::CLAP_VERSION;

mod callbacks;
mod discovery;
mod events;
mod gui_probe;
mod main_loop;
mod port_configs;
mod ports;
mod process;
mod queries;
mod state;
mod test_event;

use callbacks::{
    ReadCursor, host_data, host_get_extension, host_request, host_request_process,
    host_request_restart, istream_read, ostream_write,
};
use events::{RawEvent, events_get, events_push, events_size, header, raw_event};
pub use gui_probe::GuiProbe;
pub use main_loop::MainLoopCalls;
pub use port_configs::PortsConfig;
pub use queries::ParamInfo;
pub use test_event::TestEvent;

/// The name this host gives plugins: `clap_host.name`, the host under clap-wrapper and the
/// preset indexer's.
const HOST_NAME: &CStr = c"nova-test-host";
/// What `clap_entry.init` is given as the bundle path when the plugin wasn't loaded from
/// disk.
const NO_BUNDLE_PATH: &str = "/nova-test";

/// Output events kept per process call.
const OUTPUT_CAPACITY: usize = 4096;
/// Output SysEx messages kept per process call.
const SYSEX_CAPACITY: usize = 64;
/// The longest output SysEx message kept; a longer one is refused.
const SYSEX_MAX_BYTES: usize = 4096;

/// What the plugin sent back from one process call.
#[derive(Debug, Clone, Default)]
pub struct TestOutput {
    /// The first output port, one Vec per channel.
    pub audio: Vec<Vec<f32>>,
    /// Every output port, main first.
    pub ports: Vec<Vec<Vec<f32>>>,
    /// `(time, key, note_id, velocity)` of each NOTE_ON the plugin sent.
    pub notes_on: Vec<(u32, i16, i32, f64)>,
    /// `(time, key, note_id)` of each NOTE_OFF.
    pub notes_off: Vec<(u32, i16, i32)>,
    /// `(time, bytes)` of each MIDI 1.0 message.
    pub midi: Vec<(u32, [u8; 3])>,
    /// `(time, words)` of each MIDI 2.0 packet (only when the host offers MIDI 2.0, see
    /// [`ClapTestHost::set_note_dialects`]).
    pub midi2: Vec<(u32, [u32; 4])>,
    /// `(time, bytes)` of each SysEx message. The host refuses (`try_push` answers false)
    /// a message longer than 4096 bytes, and any past the 64th of a call.
    pub sysex: Vec<(u32, Vec<u8>)>,
    /// `(time, key, note_id)` of each `NOTE_END`.
    pub note_ends: Vec<(u32, i16, i32)>,
    /// `(param_id, value)` of each parameter value the plugin sent (editor edits).
    pub params: Vec<(u32, f64)>,
    /// `(param_id, true for begin)` of each gesture event the plugin sent.
    pub gestures: Vec<(u32, bool)>,
    /// The CLAP event type (`CLAP_EVENT_*`) of every output event, in order: for checking
    /// order across kinds.
    pub order: Vec<u16>,
    /// What `process` returned (`CLAP_PROCESS_*`).
    pub status: i32,
    sysex_scratch: Vec<Vec<u8>>,
}

/// A preset the plugin reported through CLAP preset discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPreset {
    /// Display name.
    pub name: String,
    /// The key that loads it from its location (empty for a file holding one preset).
    pub load_key: String,
    /// The IDs of the plugins it is for.
    pub plugin_ids: Vec<String>,
    /// `CLAP_PRESET_DISCOVERY_IS_*` flags; 0 when the provider set none.
    pub flags: u32,
    /// Its feature strings (`CLAP_PLUGIN_FEATURE_*`), in the order given.
    pub features: Vec<String>,
    /// Its description; empty when the provider gave none.
    pub description: String,
    /// Its creators, in the order given.
    pub creators: Vec<String>,
}

/// A location from CLAP preset discovery: `(kind, flags, path)`.
pub type DiscoveredLocation = (u32, u32, Option<String>);

#[derive(Default)]
struct Discovery {
    locations: Vec<DiscoveredLocation>,
    presets: Vec<DiscoveredPreset>,
    /// What the provider reported through `on_error` during the running `get_metadata`.
    error: Option<String>,
}

/// Transport for one block.
#[derive(Debug, Clone, Copy)]
pub struct TestTransport {
    /// The transport is playing.
    pub playing: bool,
    /// Tempo in beats per minute.
    pub tempo: f64,
    /// The song position at the block's start, in beats (quarter notes).
    pub beats: f64,
}

/// What `clap_host.host_data` points at: counts of the plugin's calls to the host (see
/// [`ClapTestHost::host_calls`]) and what the host answers with.
#[derive(Default)]
struct HostData {
    tail_changed: std::sync::atomic::AtomicU32,
    latency_changed: std::sync::atomic::AtomicU32,
    restart: std::sync::atomic::AtomicU32,
    process: std::sync::atomic::AtomicU32,
    /// Note dialects the host reports supporting (`clap_host_note_ports`); 0 hides the
    /// extension.
    dialects: std::sync::atomic::AtomicU32,
    /// `host.request_callback` calls, and whether one is waiting for
    /// [`ClapTestHost::run_main_thread`].
    callback: std::sync::atomic::AtomicU32,
    callback_pending: std::sync::atomic::AtomicBool,
    /// Timers and fds the plugin registered.
    main_loop: main_loop::MainLoop,
    /// The clap-wrapper flavor this host claims to be (`clap-wrapper.host-information`),
    /// NUL-terminated; empty for a plain CLAP host.
    wrapper_flavor: Vec<u8>,
    /// Requests the plugin made through `clap.transport-control/1`, as text.
    transport: std::sync::Mutex<Vec<String>>,
    /// The track `clap.track-info/1` reports: name and RGBA colour (none: no extension).
    track: std::sync::Mutex<Option<(String, [u8; 4])>>,
    /// `clap_host_audio_ports.rescan` calls, and the flags of them all ORed.
    audio_ports_rescans: std::sync::atomic::AtomicU32,
    audio_ports_rescan_flags: std::sync::atomic::AtomicU32,
}

/// Host notifications the plugin made since the host was created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HostCalls {
    /// `clap_host_tail.changed` calls.
    pub tail_changed: u32,
    /// `clap_host_latency.changed` calls.
    pub latency_changed: u32,
    /// `host.request_restart` calls.
    pub restart_requested: u32,
    /// `host.request_process` calls (wake a sleeping plugin).
    pub process_requested: u32,
    /// `host.request_callback` calls (the plugin wants `on_main_thread`).
    pub callback_requested: u32,
    /// `clap_host_audio_ports.rescan` calls (the plugin changed its ports).
    pub audio_ports_rescanned: u32,
    /// The flags of every audio-ports rescan, ORed (`CLAP_AUDIO_PORTS_RESCAN_*`).
    pub audio_ports_rescan_flags: u32,
}

/// A heap value the plugin holds a pointer to for as long as it lives. It is owned
/// through a raw pointer rather than a `Box`: moving a `Box` claims unique access to what
/// it points at, which would invalidate the pointer the plugin was given.
struct Shared<T>(ptr::NonNull<T>);

impl<T> Shared<T> {
    fn new(value: T) -> Self {
        Self(ptr::NonNull::from(Box::leak(Box::new(value))))
    }

    fn as_ptr(&self) -> *const T {
        self.0.as_ptr()
    }
}

impl<T> std::ops::Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: allocated in `new` and freed only in `drop`; everyone else, the plugin
        // included, reads it through shared references or pointers.
        unsafe { self.0.as_ref() }
    }
}

impl<T> Drop for Shared<T> {
    fn drop(&mut self) {
        // SAFETY: the allocation `new` leaked, freed once.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

/// The C strings `clap_host` and `clap_entry.init` point at, owned as raw pointers for
/// the reason [`Shared`] is.
struct HostStrings(Vec<*mut c_char>);

impl HostStrings {
    /// Keeps `text` alive and returns the pointer to hand out. Text with a NUL becomes
    /// the empty string.
    fn add(&mut self, text: &str) -> *const c_char {
        let raw = CString::new(text).unwrap_or_default().into_raw();
        self.0.push(raw);
        raw
    }
}

impl Drop for HostStrings {
    fn drop(&mut self) {
        for raw in self.0.drain(..) {
            // SAFETY: each pointer came from `CString::into_raw` in `add`.
            drop(unsafe { CString::from_raw(raw) });
        }
    }
}

/// A CLAP plugin under test, with the host a test needs around it.
///
/// # Panics
///
/// Every method panics when the plugin lacks a callback or an extension the method
/// drives, or refuses a call the test takes for granted, which fails the test. For plugins
/// a user chose, use `nova_plugin_host`, which returns errors.
// Fields drop in order: the plugin is destroyed in `Drop`, before the host data it points
// at goes.
pub struct ClapTestHost {
    entry: &'static clap_plugin_entry,
    plugin: *const clap_plugin,
    _host: Shared<clap_host>,
    host_data: Shared<HostData>,
    _strings: HostStrings,
    inputs: Vec<u32>,
    outputs: Vec<u32>,
    /// `(sample_rate, min_block, max_block)` of the last activation.
    activation: (f64, u32, u32),
    active: bool,
    steady_time: i64,
    /// Send 64-bit buffers (`data64`) instead of 32-bit ones.
    double: bool,
}

impl std::fmt::Debug for ClapTestHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClapTestHost")
            .field("plugin", &self.plugin)
            .field("inputs", &self.inputs)
            .field("outputs", &self.outputs)
            .field("activation", &self.activation)
            .field("active", &self.active)
            .field("steady_time", &self.steady_time)
            .field("double", &self.double)
            .finish_non_exhaustive()
    }
}

impl ClapTestHost {
    /// Loads `plugin_id` from a CLAP entry.
    ///
    /// # Panics
    ///
    /// On any setup failure, as a test wants: the entry lacks `init`, `deinit` or
    /// `get_factory`, `clap_entry.init` fails, there is no plugin factory or no plugin
    /// `plugin_id` in it, `plugin.init` fails, or the plugin's audio-ports extension lacks
    /// `count` or `get` or refuses `get` for one of its ports.
    ///
    /// # Safety
    ///
    /// `entry` must be the address of a valid, `'static` `clap_plugin_entry`: the value
    /// the plugin crate's exported `get_clap_entry()` returns.
    pub unsafe fn new(entry: usize, plugin_id: &str) -> Self {
        // SAFETY: guaranteed by the caller.
        unsafe { Self::with_path(entry, plugin_id, NO_BUNDLE_PATH) }
    }

    /// As [`ClapTestHost::new`], passing `bundle_path` to `clap_entry.init` (the plugin's
    /// own bundle, for a plugin loaded from disk).
    ///
    /// # Panics
    ///
    /// As [`ClapTestHost::new`].
    ///
    /// # Safety
    ///
    /// As [`ClapTestHost::new`]; for a loaded library, the library must stay loaded for
    /// the life of the host.
    pub unsafe fn with_path(entry: usize, plugin_id: &str, bundle_path: &str) -> Self {
        // SAFETY: guaranteed by the caller.
        unsafe { Self::create(entry, plugin_id, bundle_path, None) }
            .unwrap_or_else(|error| panic!("{error}"))
    }

    /// As [`ClapTestHost::new`], for a host that says it is clap-wrapper's `flavor`
    /// (`"vst3"`, `"auv2"`, `"aax"`, `"standalone"`...) through the
    /// `clap-wrapper.host-information` extension.
    ///
    /// # Panics
    ///
    /// As [`ClapTestHost::new`].
    ///
    /// # Safety
    ///
    /// As [`ClapTestHost::new`].
    pub unsafe fn wrapped(entry: usize, plugin_id: &str, flavor: &str) -> Self {
        // SAFETY: guaranteed by the caller.
        unsafe { Self::create(entry, plugin_id, NO_BUNDLE_PATH, Some(flavor)) }
            .unwrap_or_else(|error| panic!("{error}"))
    }

    unsafe fn create(
        entry: usize,
        plugin_id: &str,
        bundle_path: &str,
        flavor: Option<&str>,
    ) -> Result<Self, String> {
        // SAFETY: the caller passes the address of a valid `'static` entry.
        let entry = unsafe { &*(entry as *const clap_plugin_entry) };
        let (Some(init), Some(deinit), Some(get_factory)) =
            (entry.init, entry.deinit, entry.get_factory)
        else {
            return Err("the CLAP entry lacks init, deinit or get_factory".into());
        };
        let mut strings = HostStrings(Vec::new());
        let path = strings.add(bundle_path);
        // SAFETY: `path` is a NUL-terminated string that `strings` keeps alive.
        if !unsafe { init(path) } {
            return Err("clap_entry.init failed".into());
        }
        // From here a failure must balance `init`.
        let fail = |message: String| {
            // SAFETY: `init` succeeded and no plugin instance exists.
            unsafe { deinit() };
            Err(message)
        };
        // SAFETY: `init` succeeded; the ID is a static C string.
        let factory =
            unsafe { get_factory(CLAP_PLUGIN_FACTORY_ID.as_ptr()) } as *const clap_plugin_factory;
        // SAFETY: a non-null factory from `get_factory` is valid while the entry is.
        let Some(create_plugin) = unsafe { factory.as_ref() }.and_then(|f| f.create_plugin) else {
            return fail("the CLAP entry has no plugin factory".into());
        };
        let mut host_data = HostData::default();
        if let Some(flavor) = flavor {
            host_data.wrapper_flavor = CString::new(flavor)
                .unwrap_or_default()
                .into_bytes_with_nul();
        }
        let host_data = Shared::new(host_data);
        let empty = strings.add("");
        let host = Shared::new(clap_host {
            clap_version: CLAP_VERSION,
            host_data: host_data.as_ptr() as *mut c_void,
            name: HOST_NAME.as_ptr(),
            vendor: empty,
            url: empty,
            version: strings.add("1.0"),
            get_extension: Some(host_get_extension),
            request_restart: Some(host_request_restart),
            request_process: Some(host_request_process),
            request_callback: Some(host_request),
        });
        let id = strings.add(plugin_id);
        // SAFETY: the factory, the host and the ID are valid; the host and its strings
        // live in `Shared` and `HostStrings`, which the returned host owns for as long
        // as the plugin exists.
        let plugin = unsafe { create_plugin(factory, host.as_ptr(), id) };
        // SAFETY: a non-null plugin from `create_plugin` is valid until its `destroy`.
        let Some(plugin_init) = unsafe { plugin.as_ref() }.and_then(|plugin| plugin.init) else {
            return fail(format!("the plugin factory has no plugin {plugin_id}"));
        };
        // SAFETY: the plugin was just created; init is its first call.
        if !unsafe { plugin_init(plugin) } {
            // SAFETY: a plugin whose init failed is destroyed without further calls.
            if let Some(destroy) = unsafe { (*plugin).destroy } {
                // SAFETY: as above; `destroy` is the plugin's last call.
                unsafe { destroy(plugin) };
            }
            return fail(format!("{plugin_id}: plugin.init failed"));
        }
        let mut this = Self {
            entry,
            plugin,
            _host: host,
            host_data,
            _strings: strings,
            inputs: Vec::new(),
            outputs: Vec::new(),
            activation: (48_000.0, 1, 512),
            active: false,
            steady_time: 0,
            double: false,
        };
        this.inputs = this.port_channels(true);
        this.outputs = this.port_channels(false);
        Ok(this)
    }

    /// Process with 64-bit buffers (`data64`), as hosts do for ports that offer them
    /// (`Dsp::Sample = f64`). [`process`](Self::process) still takes and returns `f32`.
    pub fn set_double_precision(&mut self, double: bool) {
        self.double = double;
    }

    /// The note dialects this host says it supports (CLAP `host_note_ports`), e.g.
    /// `CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI | CLAP_NOTE_DIALECT_MIDI2`. The
    /// plugin asks at activation, so set it before `activate`. 0 (the default) offers no
    /// note-ports extension.
    pub fn set_note_dialects(&mut self, dialects: u32) {
        self.host_data
            .dialects
            .store(dialects, std::sync::atomic::Ordering::Relaxed);
    }

    /// Host notifications the plugin made (tail and latency changes, restart requests).
    pub fn host_calls(&self) -> HostCalls {
        use std::sync::atomic::Ordering::Relaxed;
        HostCalls {
            tail_changed: self.host_data.tail_changed.load(Relaxed),
            latency_changed: self.host_data.latency_changed.load(Relaxed),
            restart_requested: self.host_data.restart.load(Relaxed),
            process_requested: self.host_data.process.load(Relaxed),
            callback_requested: self.host_data.callback.load(Relaxed),
            audio_ports_rescanned: self.host_data.audio_ports_rescans.load(Relaxed),
            audio_ports_rescan_flags: self.host_data.audio_ports_rescan_flags.load(Relaxed),
        }
    }

    /// A parameter's `com.freqlab.nova.param-info/1` flags (1 meta, 2 inverted, 4 hidden
    /// from generic editors, 8 reversed); `None` without the extension or the parameter.
    pub fn param_info_flags(&self, param_id: u32) -> Option<u32> {
        #[repr(C)]
        struct ParamInfo {
            get_flags: Option<unsafe extern "C" fn(*const clap_plugin, u32, *mut u32) -> bool>,
        }
        let info = self.extension::<ParamInfo>(c"com.freqlab.nova.param-info/1")?;
        let mut flags = 0;
        // SAFETY: main thread; `flags` outlives the call.
        unsafe { (info.get_flags?)(self.plugin, param_id, &mut flags) }.then_some(flags)
    }

    /// The plugin's response curve of `kind` (0 EQ, 1 dynamics, 2 gain reduction) at
    /// `x`, through Nova's `com.freqlab.nova.response-curve/1` extension (what the AAX
    /// wrapper reads). `None` when the plugin lacks the extension or the curve.
    pub fn response_curve(&self, kind: u32, x: &[f32]) -> Option<Vec<f32>> {
        #[repr(C)]
        struct ResponseCurve {
            evaluate: Option<
                unsafe extern "C" fn(*const clap_plugin, u32, *const f32, *mut f32, u32) -> bool,
            >,
        }
        let curve = self.extension::<ResponseCurve>(c"com.freqlab.nova.response-curve/1")?;
        let mut y = vec![0.0; x.len()];
        // SAFETY: main thread; x and y hold x.len() values each.
        let answered = unsafe {
            (curve.evaluate?)(
                self.plugin,
                kind,
                x.as_ptr(),
                y.as_mut_ptr(),
                x.len() as u32,
            )
        };
        answered.then_some(y)
    }

    /// Makes the host report a track (CLAP track-info: name and RGBA colour) and tells the
    /// plugin it changed, as a host does when the user renames or recolours the track.
    pub fn set_track(&mut self, name: &str, color: [u8; 4]) {
        *self
            .host_data
            .track
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((name.to_string(), color));
        use clap_sys::ext::track_info::{CLAP_EXT_TRACK_INFO, clap_plugin_track_info};
        if let Some(info) = self.extension::<clap_plugin_track_info>(CLAP_EXT_TRACK_INFO)
            && let Some(changed) = info.changed
        {
            // SAFETY: main thread, the plugin's own extension.
            unsafe { changed(self.plugin) };
        }
    }

    /// Transport requests the plugin made (CLAP draft transport-control), oldest first, as
    /// text: `start`, `stop`, `continue`, `pause`, `toggle-play`, `jump <beats>`,
    /// `loop <start> <length>`, `toggle-loop`, `loop on|off`, `record on|off`,
    /// `toggle-record`. Taking them empties the list.
    pub fn take_transport_requests(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .host_data
                .transport
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Calls the plugin's `on_main_thread` if it asked for it (`host.request_callback`)
    /// since the last call, as a host's main loop does. Returns whether it ran.
    ///
    /// # Panics
    ///
    /// When a callback is pending and the plugin lacks `on_main_thread`, or when re-reading
    /// its ports afterwards fails (its audio-ports extension lacks `count` or `get`, or
    /// refuses `get` for one of its ports).
    pub fn run_main_thread(&mut self) -> bool {
        let pending = self
            .host_data
            .callback_pending
            .swap(false, std::sync::atomic::Ordering::AcqRel);
        if pending {
            // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
            unsafe { ((*self.plugin).on_main_thread.unwrap())(self.plugin) };
            self.reread_ports();
        }
        pending
    }

    /// Re-reads the port counts, as a host does after a rescan.
    fn reread_ports(&mut self) {
        self.inputs = self.port_channels(true);
        self.outputs = self.port_channels(false);
    }

    /// Runs `change` on the plugin deactivated, as CLAP requires of a port change, then
    /// re-reads the ports and reactivates it if it was active, whatever `change` returned.
    fn with_ports_changing<R>(&mut self, change: impl FnOnce(&Self) -> R) -> R {
        let was_active = self.active;
        self.deactivate();
        let result = change(self);
        self.reread_ports();
        if was_active {
            let (sample_rate, min_block, max_block) = self.activation;
            self.activate(sample_rate, min_block, max_block);
        }
        result
    }

    /// CLAP `plugin.reset` (active plugins only): what a host does on a transport jump,
    /// and what clap-wrapper does for a VST3 or AU reset.
    ///
    /// # Panics
    ///
    /// When the plugin isn't active, or lacks `reset`.
    pub fn reset(&mut self) {
        assert!(self.active, "reset needs an active plugin");
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        unsafe { ((*self.plugin).reset.unwrap())(self.plugin) };
    }

    fn extension<T>(&self, id: &CStr) -> Option<&T> {
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        let pointer = unsafe { ((*self.plugin).get_extension.unwrap())(self.plugin, id.as_ptr()) }
            as *const T;
        // SAFETY: the plugin returns a pointer to a 'static extension struct of type T.
        unsafe { pointer.as_ref() }
    }

    /// Activates the plugin and starts its processing.
    ///
    /// # Panics
    ///
    /// When the plugin refuses either.
    pub fn activate(&mut self, sample_rate: f64, min_block: u32, max_block: u32) {
        self.try_activate(sample_rate, min_block, max_block)
            .unwrap_or_else(|error| panic!("{error}"));
    }

    fn try_activate(
        &mut self,
        sample_rate: f64,
        min_block: u32,
        max_block: u32,
    ) -> Result<(), String> {
        self.activation = (sample_rate, min_block, max_block);
        // SAFETY: the plugin is valid until `drop` destroys it.
        let plugin = unsafe { &*self.plugin };
        let (Some(activate), Some(start_processing)) = (plugin.activate, plugin.start_processing)
        else {
            return Err("the plugin lacks activate or start_processing".into());
        };
        // SAFETY: main thread, plugin inactive.
        if !unsafe { activate(self.plugin, sample_rate, min_block, max_block) } {
            return Err(format!(
                "the plugin refused to activate at {sample_rate} Hz with blocks of {min_block} to {max_block} frames"
            ));
        }
        // SAFETY: the plugin is active; this single-threaded host is its audio thread too.
        if !unsafe { start_processing(self.plugin) } {
            if let Some(deactivate) = plugin.deactivate {
                // SAFETY: active and not processing.
                unsafe { deactivate(self.plugin) };
            }
            return Err("the plugin refused to start processing".into());
        }
        self.active = true;
        Ok(())
    }

    /// Whether the plugin offers an editor (CLAP gui extension).
    pub fn has_gui(&self) -> bool {
        self.extension::<std::ffi::c_void>(c"clap.gui").is_some()
    }

    /// The editor's size contract as a host sees it before showing the editor: `gui.create`
    /// for this platform's embedded window API, `f`, then `gui.destroy`, with no
    /// `set_parent`. `None` when the plugin has no GUI extension, lacks `gui.create` or
    /// refuses it.
    ///
    /// # Panics
    ///
    /// When `gui.create` succeeded but the extension lacks `gui.destroy`, or when `f`
    /// panics.
    pub fn with_gui<R>(&self, f: impl FnOnce(&GuiProbe<'_>) -> R) -> Option<R> {
        use clap_sys::ext::gui::{CLAP_EXT_GUI, clap_plugin_gui};
        let gui = self.extension::<clap_plugin_gui>(CLAP_EXT_GUI)?;
        let api = if cfg!(target_os = "macos") {
            clap_sys::ext::gui::CLAP_WINDOW_API_COCOA
        } else if cfg!(windows) {
            clap_sys::ext::gui::CLAP_WINDOW_API_WIN32
        } else {
            clap_sys::ext::gui::CLAP_WINDOW_API_X11
        };
        // SAFETY: the extension's functions take this plugin; `api` is a static C string.
        if !unsafe { (gui.create?)(self.plugin, api.as_ptr(), false) } {
            return None;
        }
        let result = f(&GuiProbe {
            gui,
            plugin: self.plugin,
        });
        // SAFETY: as above; create succeeded.
        unsafe { (gui.destroy.unwrap())(self.plugin) };
        Some(result)
    }

    /// CLAP `stop_processing` then `start_processing`, as a host does when it puts a
    /// quiet plugin to sleep and wakes it (the plugin stays active). Does nothing to an
    /// inactive plugin.
    ///
    /// # Panics
    ///
    /// When the plugin is active and lacks `stop_processing` or `start_processing`, or
    /// refuses to start processing again.
    pub fn sleep_and_wake(&mut self) {
        if self.active {
            // SAFETY: main thread and, in this single-threaded host, the audio thread; the
            // plugin is active and processing.
            unsafe {
                ((*self.plugin).stop_processing.unwrap())(self.plugin);
                assert!(((*self.plugin).start_processing.unwrap())(self.plugin));
            }
        }
    }

    /// The plugin's CLAP `render.has_hard_realtime_requirement`; `None` without the
    /// render extension.
    pub fn hard_realtime(&self) -> Option<bool> {
        use clap_sys::ext::render::{CLAP_EXT_RENDER, clap_plugin_render};
        let render = self.extension::<clap_plugin_render>(CLAP_EXT_RENDER)?;
        // SAFETY: main thread, the plugin's own extension.
        Some(unsafe { (render.has_hard_realtime_requirement?)(self.plugin) })
    }

    /// CLAP `stop_processing` then `deactivate`, and re-reads the port counts (a plugin
    /// may change its ports as it deactivates). Does nothing to an inactive plugin.
    ///
    /// # Panics
    ///
    /// When the plugin is active and lacks `stop_processing` or `deactivate`, or when
    /// re-reading its ports fails (its audio-ports extension lacks `count` or `get`, or
    /// refuses `get` for one of its ports).
    pub fn deactivate(&mut self) {
        if self.active {
            // SAFETY: the plugin is active and no `process` call is running: `&mut self`
            // is the only handle to it.
            unsafe {
                ((*self.plugin).stop_processing.unwrap())(self.plugin);
                ((*self.plugin).deactivate.unwrap())(self.plugin);
            }
            self.active = false;
            self.reread_ports();
        }
    }
}

impl Drop for ClapTestHost {
    fn drop(&mut self) {
        self.deactivate();
        // SAFETY: the plugin is inactive and gets no call after `destroy`; `deinit`
        // balances the `init` in `create`, after the last plugin of this entry is gone.
        unsafe {
            if let Some(destroy) = (*self.plugin).destroy {
                destroy(self.plugin);
            }
            if let Some(deinit) = self.entry.deinit {
                deinit();
            }
        }
    }
}
