//! What the plugin can ask of the host. Each backend implements these proxies over its
//! format; a request the format has no way to make answers false or does nothing.
//!
//! Method annotations describe how plugin code may call the same `Host*` object.
//!
//! - `[main-thread]`: avoid calls from any thread other than the main thread.
//! - `[non-realtime]`: avoid calls from realtime paths and avoid concurrent calls to the same
//!   object.
//! - `[realtime-safe]`: calls from realtime paths are allowed, but avoid concurrent calls to the
//!   same object.
//! - `[non-realtime & thread-safe]`: concurrent calls from non-realtime threads are allowed;
//!   avoid calls from realtime paths.
//! - `[realtime-safe & thread-safe]`: calls from realtime paths and concurrent calls are allowed.

use crate::types::flag_set;
use crate::{GuiSize, NoteDialects, PluginResult, PosixFdFlags};

flag_set! {
    /// What changed about the parameters, for [`HostParams::rescan`].
    ParamRescanFlags {
        /// Values changed (a state or preset load): VST3 `kParamValuesChanged`.
        VALUES = 1 << 0,
        /// Value-to-text conversions changed.
        TEXT = 1 << 1,
        /// Names, flags or ranges changed (the plugin must be inactive for ranges and
        /// flags): VST3 `kParamTitlesChanged`.
        INFO = 1 << 2,
        /// Parameters were added or removed (only while inactive).
        LIST = 1 << 3,
    }
}

flag_set! {
    /// What the host should forget about one parameter, for [`HostParams::clear`].
    ParamClearFlags {
        /// Every reference to the parameter: automation, modulation and mappings.
        ALL = 1 << 0,
        /// Its automation.
        AUTOMATIONS = 1 << 1,
        /// Its modulation.
        MODULATIONS = 1 << 2,
    }
}

flag_set! {
    /// What changed about the audio ports, for [`HostAudioPorts::rescan`].
    AudioPortsRescanFlags {
        /// Port names changed. The one change CLAP hosts take while the plugin is active.
        NAMES = 1 << 0,
        /// A port's [`AudioPortFlags`](crate::AudioPortFlags) changed.
        FLAGS = 1 << 1,
        /// A port's channel count changed.
        CHANNEL_COUNT = 1 << 2,
        /// A port's [`AudioPortType`](crate::AudioPortType) changed.
        PORT_TYPE = 1 << 3,
        /// Which ports pair up for in-place processing changed.
        IN_PLACE_PAIR = 1 << 4,
        /// Ports were added or removed (VST3 `kIoChanged`).
        LIST = 1 << 5,
    }
}

flag_set! {
    /// What changed about the note ports, for [`HostNotePorts::rescan`].
    NotePortsRescanFlags {
        /// Ports, dialects or anything else.
        ALL = 1 << 0,
        /// Only port names changed.
        NAMES = 1 << 1,
    }
}

/// Requests host-side parameter synchronization and invalidation.
///
/// `request_flush` carries no parameter values; plugins emit those as output events from
/// `process` or `flush_params`.
pub trait HostParams: Send + Sync {
    /// Asks for a `flush_params` (or `process`) call soon, to deliver output parameter
    /// events. `[non-realtime & thread-safe]`
    fn request_flush(&self);

    /// The host must re-read what `flags` names. `[main-thread]`
    fn rescan(&self, _flags: ParamRescanFlags) {}

    /// The host must forget automation or modulation of `param_id`. `[main-thread]`
    fn clear(&self, _param_id: u32, _flags: ParamClearFlags) {}

    /// The plugin's MIDI controller mapping ([`PluginMidiMappingExtension`]) changed: a host
    /// that asked for it asks again (VST3 `kMidiCCAssignmentChanged`). `[main-thread]`
    ///
    /// [`PluginMidiMappingExtension`]: crate::PluginMidiMappingExtension
    fn midi_mappings_changed(&self) {}

    /// The plugin's remote-control pages
    /// ([`PluginRemoteControlsExtension::current_pages`](crate::PluginRemoteControlsExtension::current_pages))
    /// changed: the host reads them again (CLAP remote-controls `changed`). Formats without
    /// remote-control pages ignore it. `[main-thread]`
    fn remote_controls_changed(&self) {}
}

/// What a long operation is, for hosts that show its progress ([`HostState::progress`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressKind {
    /// A state or preset load that finishes in the background, while the plugin's data is
    /// prepared (VST3 `AsyncStateRestoration`).
    StateLoad,
    /// Work the user started from the editor (VST3 `UIBackgroundTask`).
    Task,
}

/// Requests host-side project state notifications.
///
/// `mark_dirty` is for plugin-owned document state, not for parameter automation gestures.
pub trait HostState: Send + Sync {
    /// The plugin's state changed in a way the host can't see (CLAP `state.mark_dirty`,
    /// VST3 `IComponentHandler2::setDirty`). `[main-thread]`
    fn mark_dirty(&self);

    /// The plugin loaded one of its own presets (its own preset browser), so the host's
    /// preset display follows (CLAP preset-load `loaded`, VST3 program list selection, AU
    /// `PresentPreset`). `[main-thread]`
    fn preset_loaded(&self, _load_key: &str) {}

    /// The plugin's own presets changed (a user preset saved or deleted): hosts that list
    /// them re-read [`PluginPresetLoadExtension::user_presets`]. `[main-thread]`
    ///
    /// [`PluginPresetLoadExtension::user_presets`]: crate::PluginPresetLoadExtension::user_presets
    fn presets_changed(&self) {}

    /// A long operation of `kind` is `fraction` (0..=1) done, or over (`None`): hosts that
    /// show progress (VST3 `IProgress`) show it. The first value starts it; one of each
    /// kind runs at a time. Formats without progress ignore it. `[thread-safe]`: the
    /// backend makes the host's calls on its main thread.
    fn progress(&self, _kind: ProgressKind, _fraction: Option<f64>) {}
}

/// Requests host-side audio port metadata invalidation.
pub trait HostAudioPorts: Send + Sync {
    /// Whether the host takes a rescan for `flag` while the plugin is active. `[main-thread]`
    fn is_rescan_flag_supported(&self, _flag: AudioPortsRescanFlags) -> bool {
        false
    }

    /// The host must re-read what `flags` names. `[main-thread]`
    fn rescan(&self, _flags: AudioPortsRescanFlags) {}

    /// Asks the host to switch audio port `index` of the inputs or outputs on or off, as
    /// the user would on the track: a side-chain input the plugin needs now (VST3
    /// `requestBusActivation`). True when the host took the request; what it switched
    /// arrives as the port's activation, as always. Formats with no such request answer
    /// false. `[main-thread]`
    fn request_bus_active(&self, _is_input: bool, _index: u32, _active: bool) -> bool {
        false
    }
}

/// Requests host-side note port metadata invalidation.
pub trait HostNotePorts: Send + Sync {
    /// The dialects the host can send and take. `[main-thread]`
    fn supported_dialects(&self) -> NoteDialects {
        NoteDialects::default()
    }

    /// The host must re-read what `flags` names. `[main-thread]`
    fn rescan(&self, _flags: NotePortsRescanFlags) {}

    /// The plugin's note names
    /// ([`PluginNoteNameExtension::current_names`](crate::PluginNoteNameExtension::current_names))
    /// changed: the host reads them again (CLAP note-name `changed`). Formats without note
    /// names ignore it. `[main-thread]`
    fn note_names_changed(&self) {}
}

/// Lifecycle requests. Every one may be made from any thread, the audio thread included
/// (as CLAP defines its `request_*` host calls).
///
/// An implementation's own side of a request never waits, locks, allocates, logs or makes
/// a system call. What the host then does depends on the backend:
///
/// - VST3, AU, AAX and the standalone set a flag their main thread reads, which is
///   real-time safe.
/// - CLAP calls the host's `request_*` there and then. CLAP marks those `[thread-safe]`
///   and promises nothing about their cost.
///
/// So on the audio thread, make a request when something changed, never every block. A
/// plugin that needs main-thread time at a steady rate asks from a thread of its own.
pub trait HostLifecycle: Send + Sync {
    /// Asks the host to deactivate and reactivate the plugin (CLAP `request_restart`; the
    /// other backends note it and tell the host from the main thread, as VST3's
    /// `restartComponent(kLatencyChanged)` requires). `[thread-safe]`
    fn request_restart(&self);

    /// Asks the host to start processing a sleeping plugin. `[thread-safe]`
    fn request_process(&self);

    /// Asks for a later [`PluginInstance::on_main_thread`](crate::PluginInstance::on_main_thread)
    /// call: CLAP `request_callback`, a flag the main run loop reads in the other backends.
    /// A request made before the host is ready (while the plugin is being created, before
    /// [`PluginInstance::host_extensions_ready`](crate::PluginInstance::host_extensions_ready))
    /// is kept and made once it is, never dropped. `[thread-safe]`
    fn request_callback(&self);
}

/// The main-thread callback a host proxy owes the plugin across its start.
///
/// A backend's proxy stays inert until the instance's capabilities are frozen, but the
/// plugin may ask for a callback before that (CLAP allows host calls from `plugin.init`,
/// and a plugin's worker thread can ask the moment it starts). A request made while inert
/// is recorded and handed over by [`open`](Self::open), with no window in which it can be
/// lost; otherwise a plugin that waits for its callback before asking again would stall
/// until its own retry.
#[derive(Debug, Default)]
pub struct CallbackGate(std::sync::atomic::AtomicU8);

impl CallbackGate {
    const INERT: u8 = 0;
    const ASKED: u8 = 1;
    const OPEN: u8 = 2;

    /// An inert gate with nothing asked.
    pub const fn new() -> Self {
        Self(std::sync::atomic::AtomicU8::new(Self::INERT))
    }

    /// A request: true when the gate is open and the caller should pass it to the host
    /// now; otherwise it is recorded for [`open`](Self::open).
    /// `[realtime-safe & thread-safe]`
    pub fn request(&self) -> bool {
        use std::sync::atomic::Ordering;
        match self.0.compare_exchange(
            Self::INERT,
            Self::ASKED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => false,
            Err(state) => state == Self::OPEN,
        }
    }

    /// Opens the gate: true when a request came while it was inert, which the caller now
    /// passes to the host. `[realtime-safe & thread-safe]`
    pub fn open(&self) -> bool {
        self.0.swap(Self::OPEN, std::sync::atomic::Ordering::AcqRel) == Self::ASKED
    }
}

#[cfg(test)]
mod callback_gate_tests {
    use super::CallbackGate;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_request_before_open_is_handed_over_once() {
        let gate = CallbackGate::new();
        assert!(!gate.request());
        assert!(!gate.request(), "recorded once");
        assert!(gate.open());
        assert!(gate.request(), "open: passed on at once");
    }

    #[test]
    fn opening_without_a_request_hands_nothing_over() {
        let gate = CallbackGate::new();
        assert!(!gate.open());
        assert!(gate.request());
    }

    #[test]
    fn a_request_racing_the_opening_is_passed_on_exactly_once() {
        for _ in 0..2_000 {
            let gate = Arc::new(CallbackGate::new());
            let passed = Arc::new(AtomicUsize::new(0));
            let requester = {
                let (gate, passed) = (gate.clone(), passed.clone());
                std::thread::spawn(move || {
                    if gate.request() {
                        passed.fetch_add(1, Ordering::Relaxed);
                    }
                })
            };
            if gate.open() {
                passed.fetch_add(1, Ordering::Relaxed);
            }
            requester.join().unwrap();
            assert_eq!(passed.load(Ordering::Relaxed), 1);
        }
    }
}

/// The host's run loop on Linux: timers and file descriptors.
///
/// A plugin on Linux has no run loop of its own; it registers timers and fds with the host,
/// which calls back on the main thread through
/// [`PluginTimerSupportExtension`](crate::PluginTimerSupportExtension) and
/// [`PluginPosixFdSupportExtension`](crate::PluginPosixFdSupportExtension). CLAP has
/// timer-support and posix-fd-support for this, VST3 the `IRunLoop` its `IPlugFrame`
/// offers, and the standalone its own loop.
///
/// The backend unregisters whatever is still registered when the plugin is destroyed, after
/// `PluginInstance::destroy`.
pub trait HostRunLoop: Send + Sync {
    /// Whether the host offers timers. `[main-thread]`
    fn has_timer_support(&self) -> bool {
        false
    }

    /// Registers a timer: its id, or `None` when the host has no timers or refused.
    /// `[main-thread]`
    fn register_timer(&self, _period_ms: u32) -> Option<u32> {
        None
    }

    /// Unregisters a timer this instance registered. `[main-thread]`
    fn unregister_timer(&self, _timer_id: u32) -> bool {
        false
    }

    /// Whether the host watches file descriptors. `[main-thread]`
    fn has_posix_fd_support(&self) -> bool {
        false
    }

    /// Watches `fd` for `flags`. `[main-thread]`
    fn register_fd(&self, _fd: i32, _flags: PosixFdFlags) -> bool {
        false
    }

    /// Changes what an fd this instance registered is watched for. `[main-thread]`
    fn modify_fd(&self, _fd: i32, _flags: PosixFdFlags) -> bool {
        false
    }

    /// Stops watching an fd this instance registered. `[main-thread]`
    fn unregister_fd(&self, _fd: i32) -> bool {
        false
    }
}

/// Tail-change notification, owned by an active processor.
///
/// Moved into the active processor at activation; it need not be `Sync`. Backends whose
/// format must not hear of it from the audio thread (VST3, AU) record the change and report
/// it from the main thread, or not at all: VST3 reads the tail again at the next activation.
pub trait HostTail: Send + 'static {
    /// `[realtime-safe]`
    fn changed(&mut self);
}

/// The editor's requests to the host window, and what the host tells the editor.
pub trait HostGui: Send + Sync {
    /// The units of every [`GuiSize`] crossing this backend. The default is the platform's:
    /// points on macOS (Cocoa geometry, in every format), physical pixels elsewhere.
    /// `[non-realtime & thread-safe]`
    fn size_unit(&self) -> GuiSizeUnit {
        GuiSizeUnit::PLATFORM
    }

    /// The resize hints changed (aspect ratio, resizability). `[main-thread]`
    fn resize_hints_changed(&self) {}

    /// Asks the host to resize the editor's window (VST3 `IPlugFrame::resizeView`).
    /// `[main-thread]`
    ///
    /// # Errors
    ///
    /// When the host has no way to resize the window, no editor is open, or the host
    /// refuses the size: the editor keeps its size. A request made off the main thread
    /// that the backend passes on later (VST3, AU) is `Ok` before the host has answered.
    fn request_resize(&self, size: GuiSize) -> PluginResult<()>;

    /// Shows the host's own menu for a parameter (automation, MIDI learn...) at `(x, y)`
    /// in the editor (CLAP context-menu, VST3 `IComponentHandler3::createContextMenu`).
    /// False when the host can't. `[main-thread]`
    fn popup_param_menu(&self, _param_id: u32, _x: i32, _y: i32) -> bool {
        false
    }

    /// Whether the host takes clicks on a parameter's control for itself (Pro Tools).
    /// `[main-thread]`
    fn takes_param_control_clicks(&self) -> bool {
        false
    }

    /// Hands a click on the control of `param_id` to the host; the host reads the
    /// modifier keys itself. True when it handled the click (an automation menu or lane),
    /// so the editor must ignore it. `[main-thread]`
    fn param_control_click(&self, _param_id: u32, _secondary: bool) -> bool {
        false
    }

    /// The track the plugin is on, as far as the host says. `[main-thread]`
    fn track_info(&self) -> Option<crate::TrackInfo> {
        None
    }

    /// Asks the host to start, stop, move or loop its transport (CLAP's draft
    /// transport-control; VST3 and AU have none). False when the host can't; it may still
    /// ignore a request it took. `[main-thread]`
    fn request_transport(&self, _request: TransportRequest) -> bool {
        false
    }

    /// Asks the host to show a floating editor window. `[main-thread]`
    fn request_show(&self) -> bool {
        false
    }

    /// Asks the host to hide a floating editor window. `[main-thread]`
    fn request_hide(&self) -> bool {
        false
    }

    /// The plugin closed its floating editor window itself, or its editor is gone
    /// (`was_destroyed`: an editor that failed to open; the host should destroy the GUI).
    /// CLAP `gui.closed`; other formats have no such call. `[main-thread]`
    fn closed(&self, _was_destroyed: bool) {}
}

/// A transport request to the host. Beat positions are in quarter notes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransportRequest {
    /// Jump back to the start point and play.
    Start,
    /// Stop and jump back to the start point.
    Stop,
    /// Play from the current position.
    Continue,
    /// Stop at the current position.
    Pause,
    /// What the space bar does in most hosts.
    TogglePlay,
    /// Move to a position without starting.
    Jump(f64),
    /// Set the loop region: start and length.
    LoopRegion(f64, f64),
    /// Turn looping on if it is off, off if it is on.
    ToggleLoop,
    /// Turn looping on or off.
    EnableLoop(bool),
    /// Turn recording on or off.
    Record(bool),
    /// Turn recording on if it is off, off if it is on.
    ToggleRecord,
}

/// The units of editor sizes between a backend and the plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GuiSizeUnit {
    /// Device pixels (Windows, Linux).
    PhysicalPixels,
    /// Logical points (macOS).
    LogicalPoints,
}

impl GuiSizeUnit {
    /// What hosts use on this platform: points on macOS, pixels elsewhere.
    pub const PLATFORM: Self = if cfg!(target_os = "macos") {
        Self::LogicalPoints
    } else {
        Self::PhysicalPixels
    };
}

#[cfg(test)]
mod tests {
    use super::{GuiSizeUnit, HostGui, ParamRescanFlags};
    use crate::{GuiSize, PluginResult};

    struct Window;

    impl HostGui for Window {
        fn request_resize(&self, _size: GuiSize) -> PluginResult<()> {
            Ok(())
        }
    }

    #[test]
    fn sizes_are_points_on_macos_and_pixels_elsewhere_unless_a_backend_says() {
        let expected = if cfg!(target_os = "macos") {
            GuiSizeUnit::LogicalPoints
        } else {
            GuiSizeUnit::PhysicalPixels
        };
        assert_eq!(Window.size_unit(), expected);
    }

    #[test]
    fn flag_sets_combine_and_test() {
        let flags = ParamRescanFlags::VALUES | ParamRescanFlags::INFO;
        assert!(flags.contains(ParamRescanFlags::INFO));
        assert!(!flags.contains(ParamRescanFlags::VALUES | ParamRescanFlags::TEXT));
        assert!(flags.intersects(ParamRescanFlags::VALUES | ParamRescanFlags::TEXT));
        assert_eq!(
            ParamRescanFlags::from_bits_truncate(u32::MAX),
            ParamRescanFlags::all()
        );
        assert!(ParamRescanFlags::empty().is_empty());
    }
}
