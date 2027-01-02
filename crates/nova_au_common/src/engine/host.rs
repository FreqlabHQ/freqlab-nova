//! The host as the plugin core sees it: one proxy per unit implementing every `Host*` trait
//! over the unit's front end.
//!
//! An Audio Unit's hosts hear of changes on the thread that announces them (property
//! listeners in AU v2, key-value observing in AUv3), so what the plugin may raise from any
//! thread is recorded as a request and announced from the main thread's tick.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use nova_plugin_api::{
    AudioPortsRescanFlags, CallbackGate, GuiSize, HostAudioPorts, HostGui, HostLifecycle,
    HostNotePorts, HostParams, HostRunLoop, HostState, HostTail, NoteDialects,
    NotePortsRescanFlags, ParamClearFlags, ParamRescanFlags, PluginError, PluginResult, TrackInfo,
};

use super::{Announce, Engine, Requests, TICK_MS};

/// A front end as the plugin's host: what each API version does with a request the engine
/// can't serve alone. Called on whichever thread the plugin calls its host from.
pub trait UnitHost: Announce + Send + Sync + Sized + 'static {
    /// The front end's render state, under the engine's processor lock.
    type Render: Send;

    /// The engine the front end runs.
    fn engine(&self) -> &Engine<Self::Render>;

    /// Activates the plugin for the formats the front end has now. `[host lock]`
    ///
    /// # Errors
    ///
    /// Why the plugin did not activate (see [`Engine::activate`]), or
    /// [`ActivationError::Formats`](super::ActivationError::Formats) when the front end's
    /// formats can't be rendered.
    fn activate(self: &Arc<Self>) -> Result<(), super::ActivationError>;

    /// Runs `call` holding the front end's host lock, if no other thread holds it; never
    /// waits for it.
    fn with_host_lock_if_free<T>(&self, call: impl FnOnce() -> T) -> Option<T>;

    /// The plugin rescanned its parameters.
    fn params_rescanned(self: &Arc<Self>, flags: ParamRescanFlags);

    /// The plugin's MIDI map changed (a learn).
    fn midi_mappings_changed(&self) {}

    /// The plugin loaded the preset `load_key` names itself.
    fn preset_loaded(&self, load_key: &str);

    /// Whether the unit can follow this kind of port change.
    fn port_rescan_supported(&self, _flag: AudioPortsRescanFlags) -> bool {
        false
    }

    /// The plugin's audio ports changed.
    fn ports_rescanned(self: &Arc<Self>, flags: AudioPortsRescanFlags) {
        log::info!(
            "{}: audio_ports.rescan({flags:?}) has no equivalent",
            self.engine().label()
        );
    }

    /// The plugin's editor wants `size`.
    ///
    /// # Errors
    ///
    /// The front end's refusal: a size no view takes, or no editor open to resize.
    fn resize_requested(self: &Arc<Self>, size: GuiSize) -> PluginResult<()>;

    /// The track's name, which is all an Audio Unit learns about its track.
    fn track_name(&self) -> Option<String>;
}

/// The plugin's host, as the engine and its front end answer it.
///
/// The lifecycle requests and the two flag-only ones beside them (`request_flush`,
/// `mark_dirty`) are realtime-safe, as `HostLifecycle` promises: they set flags the
/// main thread's tick reads ([`Requests`], shared with the engine) and never reach for
/// the unit. Taking a reference to the unit there could make the audio thread the one
/// that drops the last one, and with it the plugin.
pub struct HostProxy<U> {
    requests: Arc<Requests>,
    unit: OnceLock<Weak<U>>,
    /// Inert until the unit's capabilities are frozen.
    live: AtomicBool,
    /// A main-thread callback the plugin asked for while the proxy was inert (its worker
    /// starts as the plugin is created): served once the unit stands.
    early_callback: CallbackGate,
}

impl<U> std::fmt::Debug for HostProxy<U> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostProxy")
            .field("requests", &self.requests)
            .field("bound", &self.unit.get().is_some())
            .field("live", &self.live)
            .finish_non_exhaustive()
    }
}

impl<U: UnitHost> HostProxy<U> {
    #[expect(
        clippy::new_without_default,
        reason = "a proxy is made for one unit and bound to it: nothing takes a default one"
    )]
    /// An inert proxy with no unit; [`bind`](Self::bind) makes it live.
    pub fn new() -> Self {
        Self {
            requests: Arc::default(),
            unit: OnceLock::new(),
            live: AtomicBool::new(false),
            early_callback: CallbackGate::new(),
        }
    }

    /// The unit stands: the proxy goes live and a callback asked for early is requested.
    pub fn bind(&self, unit: Weak<U>) {
        let _ = self.unit.set(unit);
        self.live.store(true, Ordering::Release);
        if self.early_callback.open() {
            self.requests.callback.store(true, Ordering::Release);
        }
    }

    /// The flags the plugin's requests raise, for the engine to read.
    pub(super) fn requests(&self) -> Arc<Requests> {
        self.requests.clone()
    }

    /// Raises `flag` once the unit stands; a request made earlier is dropped.
    /// `[realtime-safe]`
    fn raise(&self, flag: &AtomicBool) {
        if self.live.load(Ordering::Acquire) {
            flag.store(true, Ordering::Release);
        }
    }

    fn with<T>(&self, fallback: T, call: impl FnOnce(&Arc<U>) -> T) -> T {
        if !self.live.load(Ordering::Acquire) {
            return fallback;
        }
        match self.unit.get().and_then(Weak::upgrade) {
            Some(unit) if !unit.engine().is_destroyed() => call(&unit),
            _ => fallback,
        }
    }
}

impl<U: UnitHost> HostParams for HostProxy<U> {
    fn request_flush(&self) {
        self.raise(&self.requests.flush);
    }

    fn rescan(&self, flags: ParamRescanFlags) {
        self.with((), |unit| unit.params_rescanned(flags));
    }

    fn clear(&self, param_id: u32, _flags: ParamClearFlags) {
        self.with((), |unit| {
            log::info!(
                "{}: params.clear({param_id}) has no equivalent",
                unit.engine().label()
            );
        });
    }

    fn midi_mappings_changed(&self) {
        self.with((), |unit| unit.midi_mappings_changed());
    }
}

impl<U: UnitHost> HostState for HostProxy<U> {
    fn mark_dirty(&self) {
        // Announced from the main thread: a host reading the state from inside the
        // notification would re-enter the plugin's save while it's still reporting.
        self.raise(&self.requests.mark_dirty);
    }

    fn preset_loaded(&self, load_key: &str) {
        self.with((), |unit| unit.preset_loaded(load_key));
    }

    fn presets_changed(&self) {
        self.raise(&self.requests.presets_changed);
    }
}

impl<U: UnitHost> HostAudioPorts for HostProxy<U> {
    fn is_rescan_flag_supported(&self, flag: AudioPortsRescanFlags) -> bool {
        self.with(false, |unit| unit.port_rescan_supported(flag))
    }

    fn rescan(&self, flags: AudioPortsRescanFlags) {
        self.with((), |unit| unit.ports_rescanned(flags));
    }
}

impl<U: UnitHost> HostNotePorts for HostProxy<U> {
    fn supported_dialects(&self) -> NoteDialects {
        // MIDI 2.0 only for a host that asked for it (`HostMIDIProtocol`): for the rest
        // the plugin's MIDI goes out as MIDI 1.0, which AudioToolbox converts to whatever
        // protocol a host takes.
        let midi1 = NoteDialects::NOTE | NoteDialects::MIDI;
        self.with(midi1, |unit| {
            if unit.engine().sends_midi2() {
                midi1 | NoteDialects::MIDI2
            } else {
                midi1
            }
        })
    }

    fn rescan(&self, _flags: NotePortsRescanFlags) {
        self.with((), |unit| {
            log::info!(
                "{}: note_ports.rescan has no equivalent",
                unit.engine().label()
            );
        });
    }
}

impl<U: UnitHost> HostLifecycle for HostProxy<U> {
    fn request_restart(&self) {
        self.raise(&self.requests.restart);
    }

    fn request_process(&self) {
        self.raise(&self.requests.process);
    }

    fn request_callback(&self) {
        if self.early_callback.request() {
            self.requests.callback.store(true, Ordering::Release);
        }
    }
}

impl<U: UnitHost> HostGui for HostProxy<U> {
    fn request_resize(&self, size: GuiSize) -> PluginResult<()> {
        self.with(Err(PluginError::InvalidState), |unit| {
            unit.resize_requested(size)
        })
    }

    fn track_info(&self) -> Option<TrackInfo> {
        self.with(None, |unit| {
            Some(TrackInfo {
                name: Some(unit.track_name()?),
                ..TrackInfo::default()
            })
        })
    }
}

impl<U: UnitHost> HostRunLoop for HostProxy<U> {
    fn has_timer_support(&self) -> bool {
        true
    }

    fn register_timer(&self, period_ms: u32) -> Option<u32> {
        self.with(None, |unit| {
            Some(unit.engine().timers.register(period_ms, TICK_MS))
        })
    }

    fn unregister_timer(&self, timer_id: u32) -> bool {
        self.with(false, |unit| unit.engine().timers.unregister(timer_id))
    }
}

/// The active processor's tail notifications: the main thread's tick announces the tail
/// (never from the audio thread).
#[derive(Debug)]
pub struct TailFlag(pub Arc<AtomicBool>);

impl HostTail for TailFlag {
    fn changed(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}
