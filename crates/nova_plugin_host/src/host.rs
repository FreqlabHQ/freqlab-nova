//! The `clap_host` a hosted plugin talks to, and the host extensions it offers: log,
//! thread-check, latency, tail, params, state, audio-ports, note-ports, gui and
//! timer-support.
//!
//! Callbacks only set atomic flags (they can come from any thread, the audio thread
//! included); [`ClapInstance::poll`](crate::ClapInstance::poll) turns them into
//! [`HostRequest`]s on the main thread. The log extension is in [`crate::plugin_log`].

use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use clap_sys::ext::audio_ports::{CLAP_EXT_AUDIO_PORTS, clap_host_audio_ports};
use clap_sys::ext::gui::{CLAP_EXT_GUI, clap_host_gui};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_host_latency};
use clap_sys::ext::log::CLAP_EXT_LOG;
use clap_sys::ext::note_ports::{
    CLAP_EXT_NOTE_PORTS, CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, CLAP_NOTE_DIALECT_MIDI2,
    clap_host_note_ports,
};
use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_host_params};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_host_state};
use clap_sys::ext::tail::{CLAP_EXT_TAIL, clap_host_tail};
use clap_sys::ext::thread_check::{CLAP_EXT_THREAD_CHECK, clap_host_thread_check};
use clap_sys::ext::timer_support::{CLAP_EXT_TIMER_SUPPORT, clap_host_timer_support};
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::version::CLAP_VERSION;

use crate::plugin_log::{AudioLog, LOG};
use crate::strings::c_string;
use crate::threads::{Callback, Violations, check};

/// How the host introduces itself to plugins (`clap_host` name, vendor, URL, version).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HostInfo {
    /// The host's name (`"Nova Host"` by default).
    pub name: String,
    /// The host's vendor.
    pub vendor: String,
    /// The host's website; may be empty.
    pub url: String,
    /// The host's version string.
    pub version: String,
}

impl Default for HostInfo {
    fn default() -> Self {
        Self {
            name: "Nova Host".into(),
            vendor: "Freqlab".into(),
            url: String::new(),
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

/// Something the plugin asked of the host since the last poll.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum HostRequest {
    /// Deactivate and reactivate the plugin (`host.request_restart`).
    Restart,
    /// The plugin's latency changed; it is reported at the next activation, so restart.
    LatencyChanged,
    /// The plugin's tail changed (read it again with
    /// [`ClapInstance::tail`](crate::ClapInstance::tail)).
    TailChanged,
    /// Parameter info, values or text changed (`CLAP_PARAM_RESCAN_*` flags).
    ParamsRescan(u32),
    /// The plugin's state changed and the project should be saved (`state.mark_dirty`).
    StateDirty,
    /// Audio ports changed (`CLAP_AUDIO_PORTS_RESCAN_*` flags).
    AudioPortsRescan(u32),
    /// Note ports changed (`CLAP_NOTE_PORTS_RESCAN_*` flags).
    NotePortsRescan(u32),
    /// A parameter changed on the plugin's side (its own editor): `(id, value)`.
    ParamChanged {
        /// The parameter's ID.
        id: u32,
        /// Its new value, in the plugin's own units.
        value: f64,
    },
    /// The plugin's editor started or ended a gesture on a parameter.
    ParamGesture {
        /// The parameter's ID.
        id: u32,
        /// True when the gesture starts, false when it ends.
        begin: bool,
    },
    /// The editor asks for a new size.
    GuiResize {
        /// The width asked for, in the editor's pixels.
        width: u32,
        /// The height asked for, in the editor's pixels.
        height: u32,
    },
    /// The editor's resize constraints changed.
    GuiResizeHintsChanged,
    /// The plugin asks the host to show its editor.
    GuiShow,
    /// The plugin asks the host to hide its editor.
    GuiHide,
    /// A floating editor window was closed by the user, or the editor is gone (it failed
    /// to open, say). `destroyed`: the GUI is gone and the host has destroyed it, as CLAP
    /// asks; otherwise only the window closed, and `destroy_gui` ends the GUI.
    GuiClosed {
        /// Whether the GUI is gone and was destroyed.
        destroyed: bool,
    },
    /// The plugin's set of audio-port configurations changed (`audio-ports-config.rescan`).
    AudioPortsConfigRescan,
    /// A surround channel map changed (read it again with
    /// [`ClapInstance::channel_map`](crate::ClapInstance::channel_map)).
    SurroundChanged,
    /// An ambisonic configuration changed.
    AmbisonicChanged,
    /// The plugin loaded a preset, through preset-load or on its own (its editor).
    PresetLoaded {
        /// Where the preset came from.
        location: crate::presets::PresetLocation,
        /// The preset's key within its location (empty for a single-preset file).
        load_key: String,
    },
    /// Loading a preset failed.
    PresetError {
        /// Where the preset was to come from.
        location: crate::presets::PresetLocation,
        /// The preset's key within its location.
        load_key: String,
        /// The operating-system error code the plugin reported; 0 when none.
        os_error: i32,
        /// The plugin's description of the failure.
        message: String,
    },
    /// The remote-control pages changed.
    RemoteControlsChanged,
    /// The plugin suggests showing this remote-control page.
    RemoteControlsSuggestPage(u32),
    /// The note names changed (read them again with
    /// [`ClapInstance::note_names`](crate::ClapInstance::note_names), or a VST3's with
    /// `Vst3Instance::note_names`, which a program list change announces too).
    NoteNamesChanged,
    /// The voice count or capacity changed (read it again with
    /// [`ClapInstance::voice_info`](crate::ClapInstance::voice_info)).
    VoiceInfoChanged,
    /// The plugin asks the host's transport to do something (`transport-control`).
    Transport(TransportRequest),
    /// The plugin asks the host to show its context menu for a target at `(x, y)` in the
    /// editor (`context-menu.popup`).
    ContextMenu {
        /// What the menu is for.
        target: ContextMenuTarget,
        /// The screen index, for a floating editor.
        screen: i32,
        /// Horizontal position: relative to an embedded editor's window, in screen
        /// coordinates for a floating one.
        x: i32,
        /// Vertical position, as `x`.
        y: i32,
    },
    /// The user chose one of the host's own items (set with
    /// `set_context_menu_items`) from a menu the plugin showed: its action.
    ContextMenuAction {
        /// The menu's target.
        target: ContextMenuTarget,
        /// The chosen item's action ID.
        action: u32,
    },
    /// The host caught the plugin doing something wrong while processing.
    Fault(crate::PluginFault),
    /// The plugin's process died (out-of-process hosting). Its processor outputs silence
    /// until it is restarted.
    Crashed(crate::CrashInfo),
    /// The plugin's process was restarted after a crash, with its last state and
    /// activation; audio flows again.
    Restarted,
}

/// A transport request from a plugin (CLAP `transport-control`). Positions in quarter
/// notes.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum TransportRequest {
    /// Start playing.
    Start,
    /// Stop playing.
    Stop,
    /// Resume playing from where it paused.
    Continue,
    /// Pause, keeping the position.
    Pause,
    /// Toggle between playing and stopped.
    TogglePlay,
    /// Move the play position here, in quarter notes.
    Jump(f64),
    /// Set the loop region.
    LoopRegion {
        /// The loop's start, in quarter notes.
        start: f64,
        /// The loop's length, in quarter notes.
        duration: f64,
    },
    /// Toggle looping.
    ToggleLoop,
    /// Turn looping on (true) or off.
    EnableLoop(bool),
    /// Arm (true) or disarm recording.
    Record(bool),
    /// Toggle recording.
    ToggleRecord,
}

/// What a context menu is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum ContextMenuTarget {
    /// The plugin as a whole.
    Global,
    /// The parameter with this ID.
    Param(u32),
}

/// What the host tells a plugin about the track it sits on (CLAP `track-info`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct TrackInfo {
    /// The track's name, if it has one.
    pub name: Option<String>,
    /// RGBA.
    pub color: Option<[u8; 4]>,
    /// The track's channel count and port type (`"mono"`, `"stereo"`, `"surround"`,
    /// `"ambisonic"`).
    pub channels: Option<(i32, String)>,
    /// Whether the track is a return (aux, FX) track.
    pub is_return: bool,
    /// Whether the track is a bus (group) track.
    pub is_bus: bool,
    /// Whether the track is the master track.
    pub is_master: bool,
}

pub(crate) mod flag {
    pub(crate) const CALLBACK: u32 = 1 << 0;
    pub(crate) const RESTART: u32 = 1 << 1;
    pub(crate) const PROCESS: u32 = 1 << 2;
    pub(crate) const LATENCY: u32 = 1 << 3;
    pub(crate) const TAIL: u32 = 1 << 4;
    pub(crate) const FLUSH: u32 = 1 << 5;
    pub(crate) const DIRTY: u32 = 1 << 6;
    pub(crate) const GUI_HINTS: u32 = 1 << 7;
    pub(crate) const GUI_SHOW: u32 = 1 << 8;
    pub(crate) const GUI_HIDE: u32 = 1 << 9;
    pub(crate) const GUI_CLOSED: u32 = 1 << 10;
    pub(crate) const GUI_DESTROYED: u32 = 1 << 11;
    pub(crate) const GUI_RESIZE: u32 = 1 << 12;
    pub(crate) const PORTS_CONFIG: u32 = 1 << 13;
    pub(crate) const SURROUND: u32 = 1 << 14;
    pub(crate) const AMBISONIC: u32 = 1 << 15;
    pub(crate) const REMOTE_CONTROLS: u32 = 1 << 16;
    pub(crate) const NOTE_NAMES: u32 = 1 << 17;
    pub(crate) const VOICE_INFO: u32 = 1 << 18;
}

struct Timer {
    id: clap_id,
    period: Duration,
    due: Instant,
}

/// State the callbacks write and the instance reads.
pub(crate) struct HostShared {
    main_thread: usize,
    pub(crate) flags: AtomicU32,
    pub(crate) params_rescan: AtomicU32,
    pub(crate) audio_ports_rescan: AtomicU32,
    pub(crate) note_ports_rescan: AtomicU32,
    pub(crate) gui_size: AtomicU64,
    timers: Mutex<Vec<Timer>>,
    next_timer: AtomicU32,
    /// Note dialects offered through `clap_host_note_ports`.
    pub(crate) dialects: AtomicU32,
    /// Requests carrying data (presets, transport, menus), made on the main thread.
    pub(crate) requests: Mutex<Vec<HostRequest>>,
    /// What `track-info.get` answers.
    pub(crate) track: Mutex<Option<TrackInfo>>,
    /// The host's own context-menu items, which `context-menu.populate` adds to the
    /// plugin's builder.
    pub(crate) menu: Mutex<Vec<crate::MenuItem>>,
    /// File descriptors the plugin asked the host to watch (posix-fd-support): `(fd,
    /// CLAP_POSIX_FD_* flags)`.
    pub(crate) fds: Mutex<Vec<(i32, u32)>>,
    /// The plugin, for thread-pool execution (set once it exists).
    pub(crate) plugin: std::sync::atomic::AtomicPtr<clap_sys::plugin::clap_plugin>,
    /// Set while the plugin's thread-pool tasks run: a task asking for more is refused
    /// rather than recursing.
    pub(crate) in_exec: std::sync::atomic::AtomicBool,
    /// Callbacks made from the wrong thread (counted in debug builds).
    pub(crate) violations: Violations,
    /// What the processor found wrong with the plugin's audio, for `poll` to report.
    pub(crate) faults: crate::fault::FaultState,
    /// Lines the plugin logged on the audio thread, for `poll` to log.
    pub(crate) audio_log: AudioLog,
}

thread_local! {
    /// The address of this marks the thread (no allocation, unlike `thread::current`).
    static THREAD_MARK: u8 = const { 0 };
    /// Set while a processor runs `process` on this thread.
    pub(crate) static IN_AUDIO: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn thread_mark() -> usize {
    THREAD_MARK.with(|mark| mark as *const u8 as usize)
}

impl HostShared {
    pub(crate) fn new() -> Self {
        Self {
            main_thread: thread_mark(),
            flags: AtomicU32::new(0),
            params_rescan: AtomicU32::new(0),
            audio_ports_rescan: AtomicU32::new(0),
            note_ports_rescan: AtomicU32::new(0),
            gui_size: AtomicU64::new(0),
            timers: Mutex::new(Vec::new()),
            next_timer: AtomicU32::new(1),
            dialects: AtomicU32::new(
                CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI | CLAP_NOTE_DIALECT_MIDI2,
            ),
            requests: Mutex::new(Vec::new()),
            track: Mutex::new(None),
            menu: Mutex::new(Vec::new()),
            fds: Mutex::new(Vec::new()),
            plugin: std::sync::atomic::AtomicPtr::new(ptr::null_mut()),
            in_exec: std::sync::atomic::AtomicBool::new(false),
            violations: Violations::new(),
            faults: crate::fault::FaultState::new(),
            audio_log: AudioLog::new(),
        }
    }

    pub(crate) fn is_main_thread(&self) -> bool {
        thread_mark() == self.main_thread
    }

    fn raise(&self, flags: u32) {
        self.flags.fetch_or(flags, Ordering::AcqRel);
    }

    /// Queues a request for the next poll. A plugin that floods the host between two
    /// polls loses what is over [`MAX_PENDING_REQUESTS`] rather than growing the queue
    /// without end.
    pub(crate) fn request(&self, request: HostRequest) {
        let mut requests = self
            .requests
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if requests.len() < MAX_PENDING_REQUESTS {
            requests.push(request);
        }
    }

    /// Takes the given flags, returning which were set.
    pub(crate) fn take(&self, flags: u32) -> u32 {
        self.flags.fetch_and(!flags, Ordering::AcqRel) & flags
    }

    /// Timer IDs whose period has elapsed (rescheduling them).
    pub(crate) fn due_timers(&self, now: Instant, due: &mut Vec<clap_id>) {
        let mut timers = self
            .timers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for timer in timers.iter_mut() {
            if now >= timer.due {
                due.push(timer.id);
                timer.due = now + timer.period;
            }
        }
    }

    /// The soonest a timer is due, for a host loop deciding how long to sleep.
    pub(crate) fn next_timer_due(&self) -> Option<Instant> {
        let timers = self
            .timers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        timers.iter().map(|timer| timer.due).min()
    }

    #[cfg(test)]
    pub(crate) fn timer_count(&self) -> usize {
        self.timers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .len()
    }
}

/// The `clap_host` struct and the strings it points at, kept at a fixed address for the
/// plugin's life.
pub(crate) struct HostBox {
    pub(crate) clap: clap_host,
    _strings: [CString; 4],
}

impl HostBox {
    pub(crate) fn new(info: &HostInfo, shared: *const HostShared) -> Box<Self> {
        let strings = [
            c_string(&info.name),
            c_string(&info.vendor),
            c_string(&info.url),
            c_string(&info.version),
        ];
        Box::new(Self {
            clap: clap_host {
                clap_version: CLAP_VERSION,
                host_data: shared as *mut c_void,
                name: strings[0].as_ptr(),
                vendor: strings[1].as_ptr(),
                url: strings[2].as_ptr(),
                version: strings[3].as_ptr(),
                get_extension: Some(get_extension),
                request_restart: Some(request_restart),
                request_process: Some(request_process),
                request_callback: Some(request_callback),
            },
            _strings: strings,
        })
    }
}

pub(crate) fn shared<'a>(host: *const clap_host) -> Option<&'a HostShared> {
    // SAFETY: host_data points at the instance's HostShared, which outlives the plugin.
    unsafe {
        host.as_ref()
            .and_then(|host| (host.host_data as *const HostShared).as_ref())
    }
}

pub(crate) fn raise(host: *const clap_host, flags: u32) {
    if let Some(shared) = shared(host) {
        shared.raise(flags);
    }
}

unsafe extern "C" fn request_restart(host: *const clap_host) {
    raise(host, flag::RESTART);
}

unsafe extern "C" fn request_process(host: *const clap_host) {
    raise(host, flag::PROCESS);
}

unsafe extern "C" fn request_callback(host: *const clap_host) {
    raise(host, flag::CALLBACK);
}

unsafe extern "C" fn get_extension(host: *const clap_host, id: *const c_char) -> *const c_void {
    if id.is_null() {
        return ptr::null();
    }
    // SAFETY: the plugin passes a NUL-terminated extension ID.
    let id = unsafe { CStr::from_ptr(id) };
    let pointer: *const c_void = if id == CLAP_EXT_LOG {
        &LOG as *const _ as _
    } else if id == CLAP_EXT_THREAD_CHECK {
        &THREAD_CHECK as *const _ as _
    } else if id == CLAP_EXT_LATENCY {
        &LATENCY as *const _ as _
    } else if id == CLAP_EXT_TAIL {
        &TAIL as *const _ as _
    } else if id == CLAP_EXT_PARAMS {
        &PARAMS as *const _ as _
    } else if id == CLAP_EXT_STATE {
        &STATE as *const _ as _
    } else if id == CLAP_EXT_AUDIO_PORTS {
        &AUDIO_PORTS as *const _ as _
    } else if id == CLAP_EXT_NOTE_PORTS {
        &NOTE_PORTS as *const _ as _
    } else if id == CLAP_EXT_GUI {
        &GUI as *const _ as _
    } else if id == CLAP_EXT_TIMER_SUPPORT {
        &TIMER_SUPPORT as *const _ as _
    } else if id == crate::nesting::HOSTING_CHAIN_EXTENSION {
        crate::nesting::hosting_chain_extension(host)
    } else if let Some(pointer) = crate::host_ext::extension(id) {
        pointer
    } else {
        ptr::null()
    };
    pointer
}

static THREAD_CHECK: clap_host_thread_check = clap_host_thread_check {
    is_main_thread: Some(is_main_thread),
    is_audio_thread: Some(is_audio_thread),
};

unsafe extern "C" fn is_main_thread(host: *const clap_host) -> bool {
    shared(host).is_some_and(HostShared::is_main_thread)
}

unsafe extern "C" fn is_audio_thread(_host: *const clap_host) -> bool {
    IN_AUDIO.with(Cell::get)
}

static LATENCY: clap_host_latency = clap_host_latency {
    changed: Some(latency_changed),
};

unsafe extern "C" fn latency_changed(host: *const clap_host) {
    check(host, Callback::LatencyChanged);
    raise(host, flag::LATENCY);
}

static TAIL: clap_host_tail = clap_host_tail {
    changed: Some(tail_changed),
};

unsafe extern "C" fn tail_changed(host: *const clap_host) {
    check(host, Callback::TailChanged);
    raise(host, flag::TAIL);
}

static PARAMS: clap_host_params = clap_host_params {
    rescan: Some(params_rescan),
    clear: Some(params_clear),
    request_flush: Some(params_request_flush),
};

unsafe extern "C" fn params_rescan(host: *const clap_host, flags: u32) {
    check(host, Callback::ParamsRescan);
    if let Some(shared) = shared(host) {
        shared.params_rescan.fetch_or(flags, Ordering::AcqRel);
    }
}

unsafe extern "C" fn params_clear(host: *const clap_host, _param_id: clap_id, _flags: u32) {
    check(host, Callback::ParamsClear);
    // This host keeps no automation or modulation of its own to clear.
}

unsafe extern "C" fn params_request_flush(host: *const clap_host) {
    check(host, Callback::ParamsRequestFlush);
    raise(host, flag::FLUSH);
}

static STATE: clap_host_state = clap_host_state {
    mark_dirty: Some(mark_dirty),
};

unsafe extern "C" fn mark_dirty(host: *const clap_host) {
    check(host, Callback::StateMarkDirty);
    raise(host, flag::DIRTY);
}

static AUDIO_PORTS: clap_host_audio_ports = clap_host_audio_ports {
    is_rescan_flag_supported: Some(audio_ports_flag_supported),
    rescan: Some(audio_ports_rescan),
};

unsafe extern "C" fn audio_ports_flag_supported(host: *const clap_host, _flag: u32) -> bool {
    check(host, Callback::AudioPortsFlagSupported);
    // Every rescan is passed on to the application, which decides what to rebuild.
    true
}

unsafe extern "C" fn audio_ports_rescan(host: *const clap_host, flags: u32) {
    check(host, Callback::AudioPortsRescan);
    if let Some(shared) = shared(host) {
        shared.audio_ports_rescan.fetch_or(flags, Ordering::AcqRel);
    }
}

static NOTE_PORTS: clap_host_note_ports = clap_host_note_ports {
    supported_dialects: Some(note_dialects),
    rescan: Some(note_ports_rescan),
};

unsafe extern "C" fn note_dialects(host: *const clap_host) -> u32 {
    check(host, Callback::NotePortsDialects);
    shared(host).map_or(0, |shared| shared.dialects.load(Ordering::Relaxed))
}

unsafe extern "C" fn note_ports_rescan(host: *const clap_host, flags: u32) {
    check(host, Callback::NotePortsRescan);
    if let Some(shared) = shared(host) {
        shared.note_ports_rescan.fetch_or(flags, Ordering::AcqRel);
    }
}

/// Every `clap_host_gui` call is `[thread-safe]`, so none is checked against a thread.
static GUI: clap_host_gui = clap_host_gui {
    resize_hints_changed: Some(gui_hints_changed),
    request_resize: Some(gui_request_resize),
    request_show: Some(gui_request_show),
    request_hide: Some(gui_request_hide),
    closed: Some(gui_closed),
};

unsafe extern "C" fn gui_hints_changed(host: *const clap_host) {
    raise(host, flag::GUI_HINTS);
}

unsafe extern "C" fn gui_request_resize(host: *const clap_host, width: u32, height: u32) -> bool {
    match shared(host) {
        Some(shared) => {
            shared
                .gui_size
                .store(((width as u64) << 32) | height as u64, Ordering::Release);
            shared.raise(flag::GUI_RESIZE);
            true
        }
        None => false,
    }
}

unsafe extern "C" fn gui_request_show(host: *const clap_host) -> bool {
    raise(host, flag::GUI_SHOW);
    true
}

unsafe extern "C" fn gui_request_hide(host: *const clap_host) -> bool {
    raise(host, flag::GUI_HIDE);
    true
}

unsafe extern "C" fn gui_closed(host: *const clap_host, was_destroyed: bool) {
    raise(
        host,
        flag::GUI_CLOSED
            | if was_destroyed {
                flag::GUI_DESTROYED
            } else {
                0
            },
    );
}

static TIMER_SUPPORT: clap_host_timer_support = clap_host_timer_support {
    register_timer: Some(register_timer),
    unregister_timer: Some(unregister_timer),
};

/// Timers faster than this run at this rate (and no more often than `poll` is called).
const MIN_TIMER_PERIOD: Duration = Duration::from_millis(10);
/// Timers one plugin may hold at once; registering more is refused.
const MAX_TIMERS: usize = 256;
/// Requests kept for one plugin between two polls.
const MAX_PENDING_REQUESTS: usize = 4096;

unsafe extern "C" fn register_timer(
    host: *const clap_host,
    period_ms: u32,
    timer_id: *mut clap_id,
) -> bool {
    check(host, Callback::TimerRegister);
    let Some(shared) = shared(host) else {
        return false;
    };
    if timer_id.is_null() || !shared.is_main_thread() {
        return false;
    }
    let mut timers = shared
        .timers
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if timers.len() >= MAX_TIMERS {
        return false;
    }
    let id = shared.next_timer.fetch_add(1, Ordering::Relaxed);
    let period = Duration::from_millis(period_ms as u64).max(MIN_TIMER_PERIOD);
    timers.push(Timer {
        id,
        period,
        due: Instant::now() + period,
    });
    drop(timers);
    // SAFETY: checked non-null; the plugin owns the pointee.
    unsafe { *timer_id = id };
    true
}

unsafe extern "C" fn unregister_timer(host: *const clap_host, timer_id: clap_id) -> bool {
    check(host, Callback::TimerUnregister);
    let Some(shared) = shared(host) else {
        return false;
    };
    let mut timers = shared
        .timers
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let before = timers.len();
    timers.retain(|timer| timer.id != timer_id);
    timers.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> (Box<HostShared>, Box<HostBox>) {
        let shared = Box::new(HostShared::new());
        let host = HostBox::new(&HostInfo::default(), &*shared);
        (shared, host)
    }

    fn extension<T>(host: &HostBox, id: &CStr) -> &'static T {
        // SAFETY: the test's own `clap_host`, alive for the call.
        let pointer = unsafe { (host.clap.get_extension.unwrap())(&host.clap, id.as_ptr()) };
        // SAFETY: a non-null extension pointer is the host's static struct of the type its ID
        // names.
        unsafe { &*(pointer as *const T) }
    }

    #[test]
    fn callbacks_raise_flags_that_are_taken_once() {
        let (shared, host) = host();
        // SAFETY: the test's own `clap_host`, alive for the call.
        unsafe { (host.clap.request_callback.unwrap())(&host.clap) };
        // SAFETY: the test's own `clap_host`, alive for the call.
        unsafe { (host.clap.request_restart.unwrap())(&host.clap) };
        let gui = extension::<clap_host_gui>(&host, CLAP_EXT_GUI);
        // SAFETY: the test's own `clap_host`, alive for the call.
        assert!(unsafe { (gui.request_resize.unwrap())(&host.clap, 640, 480) });
        assert_eq!(shared.take(flag::CALLBACK), flag::CALLBACK);
        assert_eq!(shared.take(flag::CALLBACK), 0);
        assert_eq!(
            shared.take(flag::RESTART | flag::GUI_RESIZE),
            flag::RESTART | flag::GUI_RESIZE
        );
        assert_eq!(shared.gui_size.load(Ordering::Relaxed), (640 << 32) | 480);
    }

    #[test]
    fn thread_check_knows_the_main_thread_and_the_audio_thread() {
        let (_shared, host) = host();
        let check = extension::<clap_host_thread_check>(&host, CLAP_EXT_THREAD_CHECK);
        // SAFETY: the test's own `clap_host`, alive for the call.
        assert!(unsafe { (check.is_main_thread.unwrap())(&host.clap) });
        // SAFETY: the test's own `clap_host`, alive for the call.
        assert!(!unsafe { (check.is_audio_thread.unwrap())(&host.clap) });
        let address = &host.clap as *const clap_host as usize;
        let other = std::thread::spawn(move || {
            let host = address as *const clap_host;
            IN_AUDIO.with(|flag| flag.set(true));
            // SAFETY: the test's own `clap_host`, alive for the call.
            unsafe {
                (
                    (check.is_main_thread.unwrap())(host),
                    (check.is_audio_thread.unwrap())(host),
                )
            }
        })
        .join()
        .unwrap();
        assert_eq!(other, (false, true));
    }

    #[test]
    fn timers_register_on_the_main_thread_and_come_due() {
        let (shared, host) = host();
        let timers = extension::<clap_host_timer_support>(&host, CLAP_EXT_TIMER_SUPPORT);
        let mut id = 0;
        // SAFETY: the test's own `clap_host`, alive for the call.
        assert!(unsafe { (timers.register_timer.unwrap())(&host.clap, 1, &mut id) });
        assert_eq!(shared.timer_count(), 1);
        let mut due = Vec::new();
        shared.due_timers(Instant::now(), &mut due);
        assert!(due.is_empty(), "not due yet");
        shared.due_timers(Instant::now() + Duration::from_millis(20), &mut due);
        assert_eq!(due, [id]);
        // SAFETY: the test's own `clap_host`, alive for the call.
        assert!(unsafe { (timers.unregister_timer.unwrap())(&host.clap, id) });
        // SAFETY: the test's own `clap_host`, alive for the call.
        assert!(!unsafe { (timers.unregister_timer.unwrap())(&host.clap, id) });
        assert!(shared.next_timer_due().is_none());
    }

    #[test]
    fn unknown_extensions_are_null() {
        let (_shared, host) = host();
        let pointer =
            // SAFETY: the test's own `clap_host`, alive for the call.
            unsafe { (host.clap.get_extension.unwrap())(&host.clap, c"clap.nope".as_ptr()) };
        assert!(pointer.is_null());
        // SAFETY: the test's own `clap_host`, alive for the call.
        let pointer = unsafe { (host.clap.get_extension.unwrap())(&host.clap, ptr::null()) };
        assert!(pointer.is_null());
    }
}
