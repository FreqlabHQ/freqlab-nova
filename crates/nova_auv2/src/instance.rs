//! One AU instance: the engine both AU backends run (`nova_au_common::engine`) behind the
//! `AUBase`-like state hosts read and write through properties, and what the main thread
//! still has to tell the host.
//!
//! Locks, in the order they may be taken:
//! - `host`, re-entrant: every non-realtime selector holds it for its whole call, as
//!   `AUBase` holds its mutex, so the core sees host calls one at a time (its main thread).
//!   Its `RefCell` is borrowed only for short sections that never call out.
//! - the engine's (`core`, `proc`, `pending`), as its module says. The input sources and
//!   the element buffers are render state under `proc`: a render and an `Uninitialize` or
//!   a new connection on another thread never see them together.
//! - `render_config`: a spin lock held to copy a few values; a render only tries it.
//!
//! Host listeners are called with `host` held (re-entry is allowed, as `AUBase` allows it)
//! but never with a `RefCell` borrow or another lock held.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};

use nova_au_common::engine::{
    Activation, ActivationError, Announce, Created, Engine, HostProxy, Kernel, UnitHost,
    activate_from_host, deactivate_from_host,
};
use nova_au_common::entry::AuEntry;
use nova_format_runtime::Marked;
use nova_host_context::AuHostIdentifierWriter;
use nova_plugin_api::{
    AudioPortsRescanFlags, GuiSize, LoadedFormat, ParamRescanFlags, PluginResult,
};
use objc2_core_foundation::{CFRetained, CFString};
use parking_lot::{Mutex, ReentrantMutex};

use crate::cf::cf_string;
use crate::elements::Buses;
use crate::render::{InputSource, RenderState};
use crate::render_config::SharedRenderConfig;
use crate::sys::*;
use crate::view::ViewLink;

mod host_input;
mod ports;

#[derive(Clone, Copy)]
pub(crate) struct Listener {
    pub(crate) property: AudioUnitPropertyID,
    pub(crate) proc: Option<PropertyListener>,
    pub(crate) user_data: *mut c_void,
}

/// The `AUBase` side: what hosts set and read through properties. Borrowed under `host`.
pub(crate) struct HostSide {
    pub(crate) buses: Buses,
    pub(crate) max_frames: u32,
    pub(crate) initialized: bool,
    /// From the start of `Initialize` to the end of `Uninitialize`: element counts are
    /// settled.
    pub(crate) begun_initializing: bool,
    pub(crate) listeners: Vec<Listener>,
    /// `PresentPreset`: a factory preset's number, or -1 with a name.
    pub(crate) preset_number: i32,
    pub(crate) preset_name: CFRetained<CFString>,
    pub(crate) context_name: Option<CFRetained<CFString>>,
    pub(crate) nick_name: Option<CFRetained<CFString>>,
    pub(crate) offline: bool,
    /// Inside `Uninitialize`'s deactivation: a port rescan the plugin asks for then waits
    /// until it's done.
    pub(crate) cleaning_up: bool,
    pub(crate) pending_port_rescan: bool,
    /// Inside a port probe or a bus set change the backend makes: the plugin's rescans
    /// are what the backend reads anyway.
    pub(crate) scanning_ports: bool,
}

/// Requests only AU v2 has, raised from any thread and served by the main thread's tick,
/// beside the engine's.
#[derive(Default)]
pub(crate) struct Requests {
    pub(crate) bypass_changed: AtomicBool,
    /// The plugin's MIDI map changed (a learn): `AllParameterMIDIMappings` listeners hear.
    pub(crate) midi_mappings_changed: AtomicBool,
    pub(crate) port_rescan: AtomicU32,
}

pub(crate) struct Instance {
    pub(crate) engine: Engine<RenderState>,
    pub(crate) description: AudioComponentDescription,
    /// The `AudioComponentInstance` (`AudioUnit`) hosts know the instance by.
    unit: AudioComponentInstance,
    pub(crate) plugin_id: &'static str,
    pub(crate) plugin_name: &'static str,
    pub(crate) plugin_vendor: &'static str,
    pub(crate) plugin_version: &'static str,
    /// The factory presets' names, and the `AUPreset`s `FactoryPresets` points into.
    pub(crate) preset_names: Vec<CFRetained<CFString>>,
    pub(crate) preset_structs: Vec<AUPreset>,
    /// The block hosts call with their audio workgroup (`RenderContextObserver`).
    pub(crate) render_context_observer: Option<crate::workgroup::Observer>,
    pub(crate) host: ReentrantMutex<RefCell<HostSide>>,
    pub(crate) render_config: SharedRenderConfig,
    /// MIDI output event list blocks the host replaced, released when nothing renders.
    pub(crate) retired_midi_blocks: Mutex<Vec<*const c_void>>,
    pub(crate) requests: Requests,
    /// The unit is initialized: renders may run.
    pub(crate) initialized: AtomicBool,
    pub(crate) max_frames: AtomicU32,
    /// Bytes per sample of the formats the unit was initialized with.
    pub(crate) sample_bytes: AtomicU32,
    /// Output elements the unit was initialized with.
    pub(crate) output_count: AtomicU32,
    pub(crate) last_render_error: AtomicI32,
    /// The plugin reported its values during a state load (a value rescan).
    pub(crate) values_synced: AtomicBool,
    pub(crate) host_identifier: AuHostIdentifierWriter,
    /// The view that holds the editor, while one does.
    pub(crate) view: Mutex<Option<Arc<ViewLink>>>,
    /// The editor exists (it outlives a view detached from its window).
    pub(crate) editor_open: AtomicBool,
    pub(crate) tick: Mutex<crate::idle::TickState>,
    /// The sample time of the last render, for `LastRenderSampleTime`.
    pub(crate) last_render_time: AtomicU64,
}

// SAFETY: what isn't `Sync` by itself is the host's opaque handles (the unit, listener and
// callback contexts, the MIDI blocks it replaced, CoreFoundation strings, the preset
// structs' name pointers into `preset_names`). The handles are only passed back to the
// host; the strings are immutable CoreFoundation objects, whose retain counts are atomic;
// and everything mutable is behind `host`, the engine's locks, `render_config` or an atomic.
unsafe impl Sync for Instance {}
// SAFETY: as above: nothing in the instance is bound to the thread that made it.
unsafe impl Send for Instance {}

impl Announce for Instance {
    /// Under the host lock, off the render thread: announced at once.
    fn latency_changed(&self) {
        self.property_changed(kAudioUnitProperty_Latency, kAudioUnitScope_Global, 0);
    }

    /// The host's bypass button follows the property, which is announced from the main
    /// thread.
    fn bypass_changed(&self) {
        self.requests.bypass_changed.store(true, Ordering::Release);
    }
}

impl UnitHost for Instance {
    type Render = RenderState;

    fn engine(&self) -> &Engine<RenderState> {
        &self.engine
    }

    fn activate(self: &Arc<Self>) -> Result<(), ActivationError> {
        Instance::activate(self)
    }

    fn with_host_lock_if_free<T>(&self, call: impl FnOnce() -> T) -> Option<T> {
        let _host = self.host.try_lock()?;
        Some(call())
    }

    fn params_rescanned(self: &Arc<Self>, flags: ParamRescanFlags) {
        self.rescan_params(flags);
    }

    fn midi_mappings_changed(&self) {
        self.requests
            .midi_mappings_changed
            .store(true, Ordering::Release);
    }

    fn preset_loaded(&self, load_key: &str) {
        self.plugin_loaded_preset(load_key);
    }

    fn port_rescan_supported(&self, flag: AudioPortsRescanFlags) -> bool {
        Instance::port_rescan_supported(self, flag)
    }

    fn ports_rescanned(self: &Arc<Self>, flags: AudioPortsRescanFlags) {
        if crate::main_thread::is_main_thread() {
            self.plugin_rescanned_ports(flags);
        } else {
            self.requests
                .port_rescan
                .fetch_or(flags.bits(), Ordering::AcqRel);
        }
    }

    fn resize_requested(self: &Arc<Self>, size: GuiSize) -> PluginResult<()> {
        crate::view::request_resize(self, size)
    }

    fn track_name(&self) -> Option<String> {
        // `ContextName` is all AU v2 says about the track.
        self.with_host(|host| host.context_name.as_ref().map(ToString::to_string))
    }
}

impl Instance {
    /// Creates the plugin instance for an `AudioComponentInstance` the host opened.
    pub(crate) fn create(
        entry: &'static AuEntry,
        plugin_index: usize,
        description: AudioComponentDescription,
        unit: AudioComponentInstance,
    ) -> Option<Arc<Self>> {
        let proxy = Arc::new(HostProxy::<Self>::new());
        let Created {
            engine,
            descriptor,
            host_context,
            host_identifier,
        } = Engine::create(
            "au",
            entry,
            plugin_index,
            &description,
            LoadedFormat::Auv2,
            &proxy,
            RenderState::default(),
        )?;
        log::info!(
            "au: created {} as {}/{}/{} for \"{}\"",
            descriptor.id,
            crate::sys::four_cc(description.componentType),
            crate::sys::four_cc(description.componentSubType),
            crate::sys::four_cc(description.componentManufacturer),
            host_context.host().display_name,
        );
        let render_context_observer = engine
            .caps
            .audio_workgroup
            .clone()
            .map(crate::workgroup::Observer::new);
        let buses = Buses::new(&engine.sources);
        engine.lock_proc().render.sources = vec![InputSource::None; buses.inputs.len()];
        let preset_names: Vec<CFRetained<CFString>> = engine
            .presets
            .iter()
            .map(|preset| cf_string(&preset.name.to_string_lossy()))
            .collect();
        let preset_structs = preset_names
            .iter()
            .enumerate()
            .map(|(index, name)| AUPreset {
                presetNumber: index as i32,
                presetName: CFRetained::as_ptr(name).as_ptr().cast_const(),
            })
            .collect();
        let instance = Arc::new(Self {
            engine,
            description,
            unit,
            plugin_id: descriptor.id,
            plugin_name: descriptor.name,
            plugin_vendor: descriptor.vendor,
            plugin_version: descriptor.version,
            preset_names,
            render_context_observer,
            preset_structs,
            host: ReentrantMutex::new(RefCell::new(HostSide {
                buses,
                max_frames: DEFAULT_MAX_FRAMES,
                initialized: false,
                begun_initializing: false,
                listeners: Vec::with_capacity(32),
                preset_number: -1,
                preset_name: cf_string(nova_au_common::class_info::UNTITLED),
                context_name: None,
                nick_name: None,
                offline: false,
                cleaning_up: false,
                pending_port_rescan: false,
                scanning_ports: false,
            })),
            render_config: SharedRenderConfig::new(),
            retired_midi_blocks: Mutex::new(Vec::new()),
            requests: Requests::default(),
            initialized: AtomicBool::new(false),
            max_frames: AtomicU32::new(DEFAULT_MAX_FRAMES),
            sample_bytes: AtomicU32::new(4),
            output_count: AtomicU32::new(0),
            last_render_error: AtomicI32::new(0),
            values_synced: AtomicBool::new(false),
            host_identifier,
            view: Mutex::new(None),
            editor_open: AtomicBool::new(false),
            tick: Mutex::new(crate::idle::TickState::default()),
            last_render_time: AtomicU64::new(f64::MIN.to_bits()),
        });
        proxy.bind(Arc::downgrade(&instance));
        // Hosts list the plugin's own presets from the first tick.
        instance
            .engine
            .requests
            .presets_changed
            .store(true, Ordering::Release);
        instance
            .engine
            .with_core(|core| core.host_extensions_ready());
        crate::idle::register(&instance);
        Some(instance)
    }

    pub(crate) fn unit(&self) -> AudioComponentInstance {
        self.unit
    }

    /// Marks the instance as probing its ports or changing its bus set until the answer
    /// is dropped: the plugin's own port rescans meanwhile are what the backend reads
    /// anyway. The mark comes down even when the plugin panics inside the call.
    pub(crate) fn scanning_ports(&self) -> Marked<impl FnMut(bool) + '_> {
        Marked::new(|on| self.with_host(|host| host.scanning_ports = on))
    }

    /// Runs `call` on the buses with the plugin free to call back: the buses are taken
    /// out of the host side meanwhile (it is not borrowed across a call out), with the
    /// port-scan mark up. They go back, and the mark comes down, even when the plugin
    /// panics inside the call. `[host lock]`
    pub(crate) fn with_buses_out<T>(&self, call: impl FnOnce(&mut Buses) -> T) -> T {
        struct Out<'a> {
            instance: &'a Instance,
            buses: Buses,
        }
        impl Drop for Out<'_> {
            fn drop(&mut self) {
                let buses = std::mem::take(&mut self.buses);
                self.instance.with_host(|host| {
                    host.buses = buses;
                    host.scanning_ports = false;
                });
            }
        }
        let mut out = Out {
            instance: self,
            buses: self.with_host(|host| {
                host.scanning_ports = true;
                std::mem::take(&mut host.buses)
            }),
        };
        call(&mut out.buses)
    }

    /// Runs `call` with the host side borrowed, under the host lock. `call` must not call
    /// out (the host, the plugin, listeners).
    pub(crate) fn with_host<R>(&self, call: impl FnOnce(&mut HostSide) -> R) -> R {
        let guard = self.host.lock();
        let mut side = guard.borrow_mut();
        call(&mut side)
    }

    /// The host lock for a whole selector: the core's main thread while it's held.
    pub(crate) fn enter(&self) -> parking_lot::ReentrantMutexGuard<'_, RefCell<HostSide>> {
        self.host.lock()
    }

    // Listeners.

    /// `AUBase::PropertyChanged`: calls the host's listeners for `property` on this thread.
    pub(crate) fn property_changed(&self, property: AudioUnitPropertyID, scope: u32, element: u32) {
        let _host = self.enter();
        let listeners: Vec<Listener> = self.with_host(|host| {
            host.listeners
                .iter()
                .filter(|listener| listener.property == property)
                .copied()
                .collect()
        });
        for listener in listeners {
            if let Some(proc) = listener.proc {
                // SAFETY: the listener and its user data are the pair the host registered
                // for this unit and hasn't removed (removal takes the host lock held
                // here), called with the unit it opened.
                unsafe { proc(listener.user_data, self.unit(), property, scope, element) };
            }
        }
    }

    /// Tells the host's parameter listeners about a parameter (`AUEventListenerNotify`).
    /// Not on the render thread: AudioToolbox allocates.
    pub(crate) fn notify_param(&self, kind: u32, id: u32) {
        let event = UnitEvent {
            event_type: kind,
            argument: UnitEventArgument {
                parameter: UnitParameter {
                    unit: self.unit(),
                    parameter: id,
                    scope: kAudioUnitScope_Global,
                    element: 0,
                },
            },
        };
        // SAFETY: `event` is a complete parameter event that lives for the call; null
        // sender and listener mean "from the unit, to every listener".
        unsafe { AUEventListenerNotify(std::ptr::null_mut(), std::ptr::null_mut(), &event) };
    }

    // Lifecycle.

    /// `AudioUnitInitialize`: the plugin is activated with the formats the host set.
    pub(crate) fn initialize(self: &Arc<Self>) -> OSStatus {
        let mut host = self.enter();
        if self.with_host(|host| host.initialized) {
            return NO_ERR;
        }
        self.with_host(|host| host.begun_initializing = true);
        let applied = self.with_buses_out(|buses| buses.apply_formats(&self.engine.sources));
        if !applied || !activate_from_host(self, &mut host) {
            self.with_host(|host| host.begun_initializing = false);
            return kAudioUnitErr_FailedInitialization;
        }
        self.with_host(|host| host.initialized = true);
        self.initialized.store(true, Ordering::Release);
        NO_ERR
    }

    /// Activates the plugin for the formats the elements have. `[host lock]`
    pub(crate) fn activate(self: &Arc<Self>) -> Result<(), ActivationError> {
        let (sample_rate, max_frames, offline, sample_bytes, outputs) = self.with_host(|host| {
            (
                host.buses
                    .outputs
                    .first()
                    .map_or(crate::elements::DEFAULT_SAMPLE_RATE, |output| {
                        output.format.mSampleRate
                    }),
                host.max_frames,
                host.offline,
                host.buses.sample_bytes(),
                host.buses.outputs.len(),
            )
        });
        let Some(sample_bytes) = sample_bytes else {
            return Err(ActivationError::Formats(
                "elements of Float32 and Float64 together are not rendered",
            ));
        };
        let double = sample_bytes == 8;
        self.sample_bytes
            .store(sample_bytes as u32, Ordering::Release);
        self.output_count.store(outputs as u32, Ordering::Release);
        self.engine.activate(
            &Activation {
                sample_rate,
                // AU promises no smallest block: a host may render a single frame.
                min_frames: 1,
                max_frames,
                offline,
                double,
            },
            || {
                self.with_host(|host| {
                    Kernel::new(&self.engine, &host.buses, max_frames, sample_rate, double)
                })
            },
            self.as_ref(),
        )
    }

    /// `AudioUnitUninitialize`. The editor stays open: it lives with its view, not with
    /// initialization (see the `quirks` module).
    pub(crate) fn uninitialize(self: &Arc<Self>) -> OSStatus {
        let mut host = self.enter();
        if self.with_host(|host| host.initialized) {
            self.initialized.store(false, Ordering::Release);
            {
                let _cleaning_up = Marked::new(|on| self.with_host(|host| host.cleaning_up = on));
                deactivate_from_host(self, &mut host);
            }
            self.release_retired_midi_blocks();
        }
        let rescan = self.with_host(|host| {
            host.initialized = false;
            host.begun_initializing = false;
            std::mem::take(&mut host.pending_port_rescan)
        });
        if rescan {
            self.rescan_ports(None);
        }
        NO_ERR
    }

    /// Releases the MIDI output blocks the host replaced. Only once the unit is
    /// uninitialized (its `initialized` flag is down and `deactivate` has waited for the
    /// render that might still have been calling one). The block and callback the host
    /// last set stay: they are properties, which outlive `Uninitialize` as every other
    /// does, and hosts that re-initialize a unit to change its sample rate don't set them
    /// again.
    fn release_retired_midi_blocks(&self) {
        for block in self.retired_midi_blocks.lock().drain(..) {
            crate::render::release_block(block);
        }
    }

    /// Restarts the plugin underneath an initialized unit (its `request_restart`).
    /// `[main-thread, host lock]`
    pub(crate) fn restart(self: &Arc<Self>) {
        self.engine.restart(
            self.initialized.load(Ordering::Acquire),
            || self.activate_logged(),
            self.as_ref(),
        );
    }

    /// [`activate`](Self::activate), with a failure logged.
    pub(crate) fn activate_logged(self: &Arc<Self>) -> bool {
        self.activate()
            .inspect_err(|error| self.engine.log_activation_failure(error))
            .is_ok()
    }

    /// `AudioUnitReset`. `[realtime-safe]`: some hosts call it from the render thread.
    pub(crate) fn reset(&self) -> OSStatus {
        self.engine.reset();
        NO_ERR
    }

    pub(crate) fn sample_rate(&self) -> f64 {
        self.with_host(|host| {
            host.buses
                .outputs
                .first()
                .map_or(0.0, |output| output.format.mSampleRate)
        })
    }

    // Teardown.

    /// The host closed the instance. An open editor is destroyed first, on the main thread
    /// if that takes the close up in time (`view::close_editor`): a host may dispose of a
    /// unit on a worker while its main thread waits for that worker.
    pub(crate) fn close(self: &Arc<Self>) {
        crate::view::close_editor(self);
        // Before the host lock is taken for the rest: `uninitialize` must hold it only
        // once, to release it if the plugin is deactivated on the main thread.
        self.uninitialize();
        let _host = self.enter();
        self.engine.mark_destroyed();
        crate::idle::unregister(self.engine.token);
        // Here, on the host's thread, not wherever the last reference happens to go.
        self.teardown();
    }

    /// Destroys the core instance and releases what the host handed over; once.
    fn teardown(&self) {
        if !self.engine.teardown() {
            return;
        }
        self.release_retired_midi_blocks();
        let block = self.render_config.update(|config| {
            config.midi_callback = AUMIDIOutputCallbackStruct {
                midiOutputCallback: None,
                userData: std::ptr::null_mut(),
            };
            std::mem::replace(&mut config.midi_block, std::ptr::null())
        });
        crate::render::release_block(block);
    }

    /// The sample time of the last render, or the lowest double before any.
    pub(crate) fn last_render_time(&self) -> f64 {
        f64::from_bits(self.last_render_time.load(Ordering::Acquire))
    }
}

/// `AUBase`'s default `MaximumFramesPerSlice`.
pub(crate) const DEFAULT_MAX_FRAMES: u32 = 1156;

impl Drop for Instance {
    fn drop(&mut self) {
        self.teardown();
    }
}
