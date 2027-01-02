//! One plugin instance as both VST3 objects share it: the core instance, its frozen
//! capabilities, the parameter table and bus model the controller and processor answer
//! from, the processing state, and what the main thread still has to tell the host.
//!
//! Locks:
//! - `core` is taken on the UI thread only (activation, `on_main_thread`). A call that
//!   arrives while the core is in use further up the same stack is refused before it has
//!   taken anything ([`Instance::with_core`]).
//! - `proc` guards the processor. The audio thread only ever `try_lock`s it and outputs
//!   silence when it loses; the UI thread holds it while the processor is exchanged and
//!   while the plugin flushes parameters outside `process`. `setProcessing`, which hosts
//!   may call on the audio thread, takes no lock: it leaves a request the next holder of
//!   `proc` applies ([`ProcState::follow_host`]).
//! - `ui`, `buses`, `params` and `user_presets` are held only to copy state in or out,
//!   never across a call into the plugin or the host, so either may call back.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::thread::ThreadId;
use std::time::Instant;

use nova_format_runtime::{ArcHandoff, FaultLatch, lock_beside_render};

use nova_plugin_api::{
    ActiveProcessor, AudioPortsRescanFlags, HostContext, HostFamily, InactiveProcessor,
    LoadedFormat, NoteDialects, ParamRescanFlags, PluginAudioPortsActivationExtension,
    PluginAudioPortsConfigExtension, PluginAudioPortsExtension, PluginAutomationStateExtension,
    PluginConfigurableAudioPortsExtension, PluginContextMenuExtension, PluginGuiExtension,
    PluginInstance, PluginInstanceContext, PluginLatencyExtension, PluginMidiLearnExtension,
    PluginMidiMappingExtension, PluginNoteNameExtension, PluginNotePortsExtension,
    PluginParamsQuery, PluginPosixFdSupportExtension, PluginPresetLoadExtension,
    PluginRemoteControlsExtension, PluginRenderExtension, PluginStateExtension,
    PluginSurroundExtension, PluginTailExtension, PluginTimerSupportExtension,
    PluginTrackInfoExtension, PosixFdFlags, PresetDescriptor, ProcessMode, SampleFormat, TrackInfo,
    UserPreset,
};
use nova_sync::SpscRing;
use parking_lot::{Mutex, ReentrantMutex, RwLock};
use vst3::ComPtr;
use vst3::Steinberg::Vst::RestartFlags_::{
    kIoChanged, kIoTitlesChanged, kMidiCCAssignmentChanged, kParamTitlesChanged,
    kParamValuesChanged,
};
use vst3::Steinberg::Vst::{
    IComponentHandler, IComponentHandler2, IComponentHandler2Trait, IComponentHandlerTrait,
    IHostApplication, IHostApplicationTrait, String128,
};
use vst3::Steinberg::kResultOk;

use crate::buses::{Buses, PortSources};
use crate::controller::ControllerShape;
use crate::entry::Vst3Entry;
use crate::host::HostProxy;
use crate::params::{ParamTable, TableSources};
use crate::process::{Block, IdleFlush};
use crate::quirks::{ReportedLatency, StaleValues};
use crate::text::read_utf16;
use crate::view::ViewShared;

mod lifecycle;
mod presets;
pub(crate) mod progress;
mod requests;
mod state;
mod tick;
mod transport;

/// The capabilities the plugin returned when the instance was created; frozen.
pub(crate) struct Caps {
    pub(crate) params: Arc<dyn PluginParamsQuery>,
    pub(crate) audio_ports: Option<Arc<dyn PluginAudioPortsExtension>>,
    pub(crate) configurable_audio_ports: Option<Arc<dyn PluginConfigurableAudioPortsExtension>>,
    pub(crate) audio_ports_config: Option<Arc<dyn PluginAudioPortsConfigExtension>>,
    pub(crate) audio_ports_activation: Option<Arc<dyn PluginAudioPortsActivationExtension>>,
    pub(crate) note_ports: Option<Arc<dyn PluginNotePortsExtension>>,
    pub(crate) surround: Option<Arc<dyn PluginSurroundExtension>>,
    pub(crate) state: Option<Arc<dyn PluginStateExtension>>,
    pub(crate) gui: Option<Arc<dyn PluginGuiExtension>>,
    pub(crate) render: Option<Arc<dyn PluginRenderExtension>>,
    pub(crate) preset_load: Option<Arc<dyn PluginPresetLoadExtension>>,
    pub(crate) track_info: Option<Arc<dyn PluginTrackInfoExtension>>,
    pub(crate) automation_state: Option<Arc<dyn PluginAutomationStateExtension>>,
    pub(crate) tail: Option<Arc<dyn PluginTailExtension>>,
    pub(crate) latency: Option<Arc<dyn PluginLatencyExtension>>,
    pub(crate) timer_support: Option<Arc<dyn PluginTimerSupportExtension>>,
    #[cfg_attr(
        not(target_os = "linux"),
        allow(
            dead_code,
            reason = "only Linux hosts hand out file descriptors to watch"
        )
    )]
    pub(crate) posix_fd_support: Option<Arc<dyn PluginPosixFdSupportExtension>>,
    pub(crate) midi_mapping: Option<Arc<dyn PluginMidiMappingExtension>>,
    pub(crate) midi_learn: Option<Arc<dyn PluginMidiLearnExtension>>,
    pub(crate) context_menu: Option<Arc<dyn PluginContextMenuExtension>>,
    pub(crate) remote_controls: Option<Arc<dyn PluginRemoteControlsExtension>>,
    pub(crate) note_name: Option<Arc<dyn PluginNoteNameExtension>>,
    pub(crate) keyswitches: Option<Arc<dyn nova_plugin_api::PluginKeyswitchExtension>>,
    pub(crate) instrument: bool,
}

impl Caps {
    fn of(core: &dyn PluginInstance, instrument: bool) -> Self {
        Self {
            instrument,
            params: core.params(),
            audio_ports: core.audio_ports(),
            configurable_audio_ports: core.configurable_audio_ports(),
            audio_ports_config: core.audio_ports_config(),
            audio_ports_activation: core.audio_ports_activation(),
            note_ports: core.note_ports(),
            surround: core.surround(),
            state: core.state(),
            gui: core.gui(),
            render: core.render(),
            preset_load: core.preset_load(),
            track_info: core.track_info(),
            automation_state: core.automation_state(),
            tail: core.tail(),
            latency: core.latency(),
            timer_support: core.timer_support(),
            posix_fd_support: core.posix_fd_support(),
            midi_mapping: core.midi_mapping(),
            midi_learn: core.midi_learn(),
            context_menu: core.context_menu(),
            remote_controls: core.remote_controls(),
            note_name: core.note_name(),
            keyswitches: core.keyswitches(),
        }
    }

    pub(crate) fn port_sources(&self) -> PortSources {
        PortSources {
            audio: self.audio_ports.clone(),
            config: self.audio_ports_config.clone(),
            notes: self.note_ports.clone(),
            surround: self.surround.clone(),
            instrument: self.instrument,
        }
    }

    /// The MIDI channels of the first note input that takes MIDI, whose controllers map to
    /// proxy parameters (1 unless the plugin asks for more: plugin.toml `[midi] channels`).
    fn midi_channels(&self) -> u8 {
        self.note_ports
            .as_ref()
            .and_then(|notes| notes.note_port_info(0, true))
            .map_or(1, |info| crate::buses::event_bus_channels(&info) as u8)
    }

    fn input_dialects(&self) -> NoteDialects {
        let Some(notes) = self.note_ports.as_ref() else {
            return NoteDialects::empty();
        };
        (0..notes.note_port_count(true))
            .filter_map(|index| notes.note_port_info(index, true))
            .fold(NoteDialects::empty(), |all, info| {
                all | info.supported_dialects
            })
    }
}

/// What the host set up processing with (`setupProcessing`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Setup {
    pub(crate) sample_rate: f64,
    pub(crate) max_block: u32,
    pub(crate) mode: ProcessMode,
    pub(crate) sample_format: SampleFormat,
}

/// The processing side; the audio thread only ever `try_lock`s it.
pub(crate) struct ProcState {
    pub(crate) inactive: Option<Box<dyn InactiveProcessor>>,
    pub(crate) active: Option<Box<dyn ActiveProcessor>>,
    /// Translation buffers, built at activation.
    pub(crate) block: Option<Box<Block>>,
    /// The host's `setProcessing` state as last applied here.
    pub(crate) processing: bool,
    /// The host has called `process` since processing last started
    /// ([`note_process_called`](Self::note_process_called)).
    pub(crate) process_called: bool,
    /// Buffers for a flush of the inactive processor, made once.
    pub(crate) idle: IdleFlush,
}

impl ProcState {
    /// Applies the host's `setProcessing` calls since the last look: a stop (however many
    /// times it was asked) stops and resets the processor once, then processing is on or
    /// off as the host last said. Whoever holds the processor lock next calls this: the
    /// next `process`, the idle tick, or deactivation. `[realtime-safe]`
    pub(crate) fn follow_host(&mut self, requests: &Requests, fault: &FaultLatch) {
        // Read before it is taken down: the usual block finds no stop and writes nothing
        // to a line the UI thread reads.
        if requests.processing_stopped.load(Ordering::Acquire)
            && requests.processing_stopped.swap(false, Ordering::AcqRel)
        {
            self.note_process_called(requests, false);
            if let Some(active) = self.active.as_mut() {
                // No block is in flight here, so a panic has nothing to silence: the latch
                // alone keeps the processor from being called again.
                let _ = fault.run("vst3 setProcessing(false)", || {
                    active.stop_processing();
                    active.reset();
                });
            }
        }
        self.processing = requests.processing.load(Ordering::Acquire) && self.active.is_some();
    }

    /// Records whether the host has called `process` since processing last started, here
    /// and where the idle tick reads it without the lock ([`Requests::process_called`]).
    /// `[realtime-safe]`
    pub(crate) fn note_process_called(&mut self, requests: &Requests, called: bool) {
        if self.process_called != called {
            self.process_called = called;
            requests.process_called.store(called, Ordering::Release);
        }
    }
}

/// An edit the plugin made (its editor, or the DSP), on its way to the host.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum UiEdit {
    Begin(u32),
    Value(u32, f64),
    End(u32),
}

/// The host's own gesture on a parameter (`IEditControllerHostEditing`), on its way to
/// the plugin's next block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HostGesture {
    /// The plugin's ID for the parameter.
    pub(crate) param_id: u32,
    pub(crate) begin: bool,
}

/// Requests raised off the UI thread, served by the next idle tick (or, for the
/// processing state, by the next holder of the processor lock). Shared with the host proxy,
/// so raising one never touches the instance itself.
pub(crate) struct Requests {
    pub(crate) flush: AtomicBool,
    pub(crate) callback: AtomicBool,
    pub(crate) restart: AtomicBool,
    pub(crate) latency_changed: AtomicBool,
    /// The buses changed during `setActive(false)`: `kIoChanged`
    /// (`quirks::announce_after_set_active`).
    pub(crate) io_changed: AtomicBool,
    /// The plugin's MIDI mapping changed (a learn): `kMidiCCAssignmentChanged`.
    pub(crate) midi_mapping_changed: AtomicBool,
    /// The plugin's user presets changed: the program list is rebuilt.
    pub(crate) presets_changed: AtomicBool,
    pub(crate) param_rescan: AtomicU32,
    /// `width << 32 | height`, or [`NO_RESIZE`].
    pub(crate) resize: AtomicU64,
    /// The host's last `setProcessing`.
    pub(crate) processing: AtomicBool,
    /// The host turned processing off since [`ProcState::follow_host`] last looked.
    pub(crate) processing_stopped: AtomicBool,
    /// [`ProcState::process_called`], for the idle tick: while the host processes, the
    /// tick leaves the processor lock to the audio thread.
    pub(crate) process_called: AtomicBool,
    /// The host has called `setProcessing` since the last activation
    /// (`quirks::process_implies_set_processing`).
    pub(crate) processing_told: AtomicBool,
    /// The core's progress per kind (`progress::slot`): a fraction's bits, or
    /// `progress::NO_PROGRESS`.
    pub(crate) progress: [AtomicU64; 2],
}

/// No resize waits in [`Requests::resize`]: no size has both halves all ones.
pub(crate) const NO_RESIZE: u64 = u64::MAX;

impl Requests {
    pub(crate) fn new() -> Self {
        Self {
            flush: AtomicBool::new(false),
            callback: AtomicBool::new(false),
            restart: AtomicBool::new(false),
            latency_changed: AtomicBool::new(false),
            io_changed: AtomicBool::new(false),
            midi_mapping_changed: AtomicBool::new(false),
            presets_changed: AtomicBool::new(false),
            param_rescan: AtomicU32::new(0),
            resize: AtomicU64::new(NO_RESIZE),
            processing: AtomicBool::new(false),
            processing_stopped: AtomicBool::new(false),
            process_called: AtomicBool::new(false),
            processing_told: AtomicBool::new(false),
            progress: progress::idle(),
        }
    }
}

/// No program change waits (`preset_request`), or no preset is known to be in effect
/// (`preset_in_effect`); see also `quirks::preset_request_after_a_load`.
pub(crate) const NO_PRESET_REQUEST: i64 = -1;

pub(crate) struct Timer {
    id: u32,
    period_ms: u32,
    next: Instant,
    #[cfg(target_os = "linux")]
    pub(crate) handler: Option<vst3::ComPtr<vst3::Steinberg::Linux::ITimerHandler>>,
}

impl Timer {
    #[cfg(target_os = "linux")]
    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn period(&self) -> u32 {
        self.period_ms
    }
}

pub(crate) struct Fd {
    pub(crate) fd: i32,
    pub(crate) flags: PosixFdFlags,
    #[cfg(target_os = "linux")]
    pub(crate) handler: Option<vst3::ComPtr<vst3::Steinberg::Linux::IEventHandler>>,
}

/// UI-thread state.
pub(crate) struct Ui {
    pub(crate) handler: Option<ComPtr<IComponentHandler>>,
    pub(crate) view: Option<Weak<ViewShared>>,
    pub(crate) track_info: Option<TrackInfo>,
    pub(crate) automation_state: i32,
    pub(crate) setup: Setup,
    pub(crate) active: bool,
    pub(crate) deactivating: bool,
    /// A port rescan the plugin asked for while it was being deactivated, applied once
    /// the deactivation is done ([`Instance::apply_rescan_from_deactivation`]).
    pub(crate) pending_port_rescan: AudioPortsRescanFlags,
    pub(crate) applying_port_configuration: bool,
    pub(crate) latency: ReportedLatency,
    /// The tail while last active, for hosts that ask while inactive.
    pub(crate) cached_tail: u32,
    /// Gestures the plugin left open when it was deactivated, ended in the host after the
    /// edits still queued.
    pub(crate) gestures_to_end: Vec<u32>,
    pub(crate) values_synced_during_load: bool,
    /// Inside `setState`: title changes wait for it to return
    /// (`quirks::titles_wait_for_the_state_load`).
    pub(crate) restoring_state: bool,
    pub(crate) timers: Vec<Timer>,
    pub(crate) fds: Vec<Fd>,
    /// The operations the host shows progress for, by `progress::slot`.
    pub(crate) progress: [Option<progress::Shown>; 2],
}

pub(crate) struct Instance {
    pub(crate) entry: &'static Vst3Entry,
    core: ReentrantMutex<RefCell<Option<Box<dyn PluginInstance>>>>,
    pub(crate) caps: Caps,
    pub(crate) shape: ControllerShape,
    pub(crate) presets: Vec<&'static PresetDescriptor>,
    /// The user's presets, after the factory ones in the program list.
    pub(crate) user_presets: RwLock<Vec<UserPreset>>,
    pub(crate) params: RwLock<Arc<ParamTable>>,
    pub(crate) buses: Mutex<Buses>,
    pub(crate) proc: Mutex<ProcState>,
    /// Set by a panic in the processor: it is not called again until the next activation.
    pub(crate) fault: FaultLatch,
    /// A rebuilt parameter table on its way to the audio thread's block.
    pub(crate) table_handoff: ArcHandoff<ParamTable>,
    pub(crate) ui: Mutex<Ui>,
    pub(crate) requests: Arc<Requests>,
    /// Edits from the plugin to the host; written under `proc`, read on the UI thread.
    pub(crate) edits: SpscRing<UiEdit>,
    /// The host's gestures, from the UI thread to the next block.
    pub(crate) host_gestures: SpscRing<HostGesture>,
    preset_request: AtomicI64,
    preset_in_effect: AtomicI64,
    /// A state arrived through the component (`IComponent::setState` or
    /// `setComponentState`), so the controller's own `setState` that follows restores
    /// nothing: it takes the flag down again, and a later load starts over.
    pub(crate) component_state_arrived: AtomicBool,
    /// The host, for the entries in [`crate::quirks`].
    pub(crate) host_family: HostFamily,
    /// The context the host gave `initialize`.
    host_application: Option<ComPtr<IHostApplication>>,
    /// Playing, looping and recording, as the last block saw them (`transport`).
    host_transport: AtomicU8,
    /// The values a state load replaced, for the first block after it, and the parameters
    /// that block found sent back stale, to edit in the host at the next idle tick
    /// (`quirks::guards_a_load_against_stale_values`).
    pub(crate) stale_values: ArcHandoff<StaleValues>,
    pub(crate) relearn: SpscRing<u32>,
    main_thread: ThreadId,
    pub(crate) token: u64,
    /// Which of the entry's plugins this is: a controller only adopts its own class's.
    pub(crate) plugin_index: usize,
    /// The host's run loop, while an open editor's frame offers one.
    #[cfg(target_os = "linux")]
    pub(crate) run_loop: Mutex<Option<crate::idle::Attached>>,
    host: Arc<HostProxy>,
}

fn table_sources<'a>(
    caps: &'a Caps,
    shape: ControllerShape,
    presets: &[&'static PresetDescriptor],
    user_presets: &[UserPreset],
) -> TableSources<'a> {
    TableSources {
        params: caps.params.as_ref(),
        midi_proxies: shape.midi_mapping,
        midi_channels: caps.midi_channels(),
        // The program list holds the factory presets, then the user's. A plugin without
        // factory presets gets no selector, and the selector's ID can't appear later, so
        // user presets need factory ones.
        presets: caps
            .preset_load
            .as_ref()
            .filter(|_| !presets.is_empty())
            .map(|_| {
                presets
                    .iter()
                    .map(|preset| preset.name.to_string_lossy().into_owned())
                    .chain(user_presets.iter().map(|preset| preset.name.clone()))
                    .collect()
            }),
        note_names: caps.note_name.is_some(),
        mpe: caps.input_dialects().contains(NoteDialects::MIDI_MPE),
        page_order: caps
            .remote_controls
            .as_ref()
            .map(|pages| {
                pages
                    .pages()
                    .iter()
                    .flat_map(|page| page.params)
                    .filter(|&id| id != nova_plugin_api::RemoteControlsPage::EMPTY_SLOT)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// Most edits the plugin can queue for the host between two idle ticks.
const EDIT_QUEUE: usize = 4096;
/// Most host gestures that can wait for a block.
const HOST_GESTURE_QUEUE: usize = 256;
/// Most stale values one block can report (`quirks::guards_a_load_against_stale_values`).
const RELEARN_QUEUE: usize = 1024;
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

impl Instance {
    /// Creates the plugin instance. `[main-thread]`
    pub(crate) fn create(
        entry: &'static Vst3Entry,
        plugin_index: usize,
        host_application: Option<ComPtr<IHostApplication>>,
    ) -> Option<Arc<Self>> {
        let descriptor = entry.descriptor(plugin_index)?;
        let host_name = host_application.as_ref().and_then(|host| {
            let mut name: String128 = [0; _];
            // SAFETY: `name` is a writable String128.
            (unsafe { host.getName(&mut name) } == kResultOk)
                // SAFETY: the host wrote a NUL-terminated name into the field.
                .then(|| unsafe { read_utf16(name.as_ptr(), name.len()) })
                .flatten()
        });
        let (host_context, _) =
            HostContext::detect_native(LoadedFormat::Vst3, host_name.as_deref());
        let requests = Arc::new(Requests::new());
        let host = Arc::new(HostProxy::new(requests.clone()));
        let fault = FaultLatch::new();
        let context = PluginInstanceContext {
            host_params: host.clone(),
            host_state: host.clone(),
            host_audio_ports: host.clone(),
            host_note_ports: host.clone(),
            host_lifecycle: host.clone(),
            host_gui: host.clone(),
            host_run_loop: host.clone(),
            host_context: host_context.clone(),
            format: LoadedFormat::Vst3,
            processor_fault: fault.fault(),
        };
        entry.retain_instance();
        let created = entry
            .plugin_factory()
            .and_then(|factory| factory.create_plugin(descriptor.id, context));
        let Some(mut core) = created else {
            log::warn!(
                "vst3: the plugin factory created no {} instance",
                descriptor.id
            );
            entry.release_instance();
            return None;
        };
        let display = host_context.host();
        log::info!(
            "vst3: created {} for host \"{}\" (reports \"{}\")",
            descriptor.id,
            display.display_name,
            host_name.as_deref().unwrap_or("")
        );
        let instrument = descriptor
            .features
            .iter()
            .any(|feature| matches!(feature, nova_plugin_api::PluginFeature::Instrument));
        let caps = Caps::of(core.as_ref(), instrument);
        let inactive = match core.initialize_processor() {
            Ok(inactive) => inactive,
            Err(error) => {
                log::warn!("vst3: {} failed to initialize: {error}", descriptor.id);
                core.destroy();
                drop(core);
                entry.release_instance();
                return None;
            }
        };
        let input_dialects = caps.input_dialects();
        let shape = ControllerShape {
            midi_mapping: input_dialects.contains(NoteDialects::MIDI),
            function_names: caps.params.has_param_roles(),
            remap: caps.params.has_vst3_old_ids(),
            gain_reduction: caps.params.gain_adjustment_db().is_some(),
        };
        let presets: Vec<&'static PresetDescriptor> = entry
            .presets()
            .iter()
            .filter(|preset| preset.plugin_id.to_bytes() == descriptor.id.as_bytes())
            .collect();
        let user_presets = caps
            .preset_load
            .as_ref()
            .filter(|_| !presets.is_empty())
            .map(|loader| loader.user_presets())
            .unwrap_or_default();
        let table = ParamTable::build(&table_sources(&caps, shape, &presets, &user_presets));
        let buses = Buses::new(&caps.port_sources());
        let instance = Arc::new(Self {
            entry,
            core: ReentrantMutex::new(RefCell::new(Some(core))),
            caps,
            shape,
            presets,
            user_presets: RwLock::new(user_presets),
            params: RwLock::new(Arc::new(table)),
            buses: Mutex::new(buses),
            proc: Mutex::new(ProcState {
                inactive: Some(inactive),
                active: None,
                block: None,
                processing: false,
                process_called: false,
                idle: IdleFlush::new(),
            }),
            fault,
            table_handoff: ArcHandoff::new(),
            ui: Mutex::new(Ui {
                handler: None,
                view: None,
                track_info: None,
                automation_state: 0,
                setup: Setup {
                    sample_rate: 44100.0,
                    max_block: 1024,
                    mode: ProcessMode::Realtime,
                    sample_format: SampleFormat::F32,
                },
                active: false,
                deactivating: false,
                pending_port_rescan: AudioPortsRescanFlags::empty(),
                applying_port_configuration: false,
                latency: ReportedLatency::default(),
                cached_tail: 0,
                gestures_to_end: Vec::new(),
                values_synced_during_load: false,
                restoring_state: false,
                timers: Vec::new(),
                fds: Vec::new(),
                progress: [None; 2],
            }),
            requests,
            edits: SpscRing::new(EDIT_QUEUE),
            host_gestures: SpscRing::new(HOST_GESTURE_QUEUE),
            preset_request: AtomicI64::new(NO_PRESET_REQUEST),
            preset_in_effect: AtomicI64::new(NO_PRESET_REQUEST),
            component_state_arrived: AtomicBool::new(false),
            host_family: host_context.host().family,
            host_application,
            host_transport: AtomicU8::new(0),
            stale_values: ArcHandoff::new(),
            relearn: SpscRing::new(RELEARN_QUEUE),
            main_thread: std::thread::current().id(),
            token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
            plugin_index,
            #[cfg(target_os = "linux")]
            run_loop: Mutex::new(None),
            host,
        });
        instance.table().sync_values(instance.caps.params.as_ref());
        instance.host.bind(Arc::downgrade(&instance));
        instance.with_core(|core| core.host_extensions_ready());
        crate::idle::register(&instance);
        entry.remember_shape(plugin_index, shape);
        Some(instance)
    }

    /// The parameter table as it stands, to read without holding its lock.
    pub(crate) fn table(&self) -> Arc<ParamTable> {
        self.params.read().clone()
    }

    /// Reads the plugin's parameters into a new table.
    fn build_table(&self) -> ParamTable {
        let user_presets = self.user_presets.read().clone();
        ParamTable::build(&table_sources(
            &self.caps,
            self.shape,
            &self.presets,
            &user_presets,
        ))
    }

    /// Makes `table` the parameter table: for the controller at once, for the audio thread
    /// from its next block. The audio thread never frees the table it stops using
    /// ([`ArcHandoff`]). `[non-realtime]`
    pub(crate) fn replace_table(&self, table: ParamTable) {
        let table = Arc::new(table);
        let previous = std::mem::replace(&mut *self.params.write(), table.clone());
        self.table_handoff.offer(table);
        drop(previous);
    }

    /// The processor's state, from any thread but the audio thread's, which only tries
    /// the lock ([`lock_beside_render`]).
    pub(crate) fn lock_proc(&self) -> parking_lot::MutexGuard<'_, ProcState> {
        lock_beside_render(&self.proc)
    }

    pub(crate) fn is_main_thread(&self) -> bool {
        std::thread::current().id() == self.main_thread
    }

    /// Runs `call` on the core instance, unless it is already in use further up this
    /// thread's stack (a host callback re-entering activation): then `call` is not run and
    /// the answer is `None`. Callers take what they need from the instance inside `call`,
    /// so a refused call has taken nothing.
    pub(crate) fn with_core<R>(
        &self,
        call: impl FnOnce(&mut dyn PluginInstance) -> R,
    ) -> Option<R> {
        let guard = self.core.lock();
        let mut slot = guard.try_borrow_mut().ok()?;
        slot.as_mut().map(|core| call(core.as_mut()))
    }

    pub(crate) fn handler(&self) -> Option<ComPtr<IComponentHandler>> {
        self.ui.lock().handler.clone()
    }

    /// `[main-thread]`
    pub(crate) fn restart_component(&self, flags: i32) {
        if flags == 0 {
            return;
        }
        if let Some(handler) = self.handler() {
            // SAFETY: the handler is the host's live object (the controller holds a
            // reference until `terminate`), and every caller is on the UI thread: the idle
            // tick, or a `[main-thread]` request of the plugin's.
            unsafe { handler.restartComponent(flags) };
        }
    }

    pub(crate) fn view(&self) -> Option<Arc<ViewShared>> {
        self.ui.lock().view.as_ref().and_then(Weak::upgrade)
    }

    /// `[main-thread]` by the core's contract; a call from another thread still rebuilds
    /// the table and leaves the restart to the idle tick.
    pub(crate) fn rescan_params(&self, flags: ParamRescanFlags) {
        let mut restart = 0;
        if flags.contains(ParamRescanFlags::LIST) {
            // VST3 has no flag for a changed list short of `kReloadComponent`, which
            // unloads the plugin. A host rereads every parameter's info on
            // `kParamTitlesChanged`, its values on `kParamValuesChanged`, and the MIDI
            // mapping and program-change parameters on `kMidiCCAssignmentChanged`.
            restart |=
                (kParamTitlesChanged | kParamValuesChanged | kMidiCCAssignmentChanged) as i32;
        }
        if flags.contains(ParamRescanFlags::VALUES) {
            restart |= kParamValuesChanged as i32;
        }
        if flags.contains(ParamRescanFlags::INFO) {
            restart |= (kParamValuesChanged | kParamTitlesChanged) as i32;
        }
        if restart == 0 {
            return;
        }
        self.ui.lock().values_synced_during_load = true;
        if flags.intersects(ParamRescanFlags::LIST | ParamRescanFlags::INFO) {
            // Names are read with the list: a renamed parameter gets a new table too.
            self.replace_table(self.build_table());
        }
        self.table().sync_values(self.caps.params.as_ref());
        let restoring = self.ui.lock().restoring_state;
        let (now, later) = crate::quirks::titles_wait_for_the_state_load(restart, restoring);
        if later != 0 {
            self.requests
                .param_rescan
                .fetch_or(later as u32, Ordering::AcqRel);
        }
        if now == 0 {
            return;
        }
        if self.is_main_thread() {
            self.restart_component(now);
        } else {
            self.requests
                .param_rescan
                .fetch_or(now as u32, Ordering::AcqRel);
        }
    }

    /// The host begins or ends its own gesture on parameter `id`: the plugin hears it as a
    /// gesture event in its next block. False for an ID that is no plugin parameter.
    /// `[main-thread]`
    pub(crate) fn host_gesture(&self, id: u32, begin: bool) -> bool {
        let Some(param_id) = self
            .table()
            .get(id)
            .filter(|param| param.is_plugin_owned())
            .map(|param| param.plugin_id)
        else {
            return false;
        };
        if !self.host_gestures.push(HostGesture { param_id, begin }) {
            log::warn!("vst3: the host's gesture on {id} was dropped; no block took the last");
        }
        true
    }

    /// `[main-thread]`
    pub(crate) fn mark_dirty(&self) {
        let Some(handler) = self.handler() else {
            return;
        };
        if let Some(handler2) = handler.cast::<IComponentHandler2>() {
            // SAFETY: the host's live handler, on the UI thread (the core's contract for
            // `HostState::mark_dirty`).
            unsafe { handler2.setDirty(1) };
        }
    }

    /// `[main-thread]`
    pub(crate) fn request_open_editor(&self) -> bool {
        let Some(handler2) = self
            .handler()
            .and_then(|handler| handler.cast::<IComponentHandler2>())
        else {
            return false;
        };
        // SAFETY: the host's live handler, on the UI thread (the core's contract for
        // `HostGui::request_show`); the view type is a static NUL-terminated string.
        unsafe { handler2.requestOpenEditor(c"editor".as_ptr()) == kResultOk }
    }

    /// The event input buses: one per note input port that takes notes or MIDI.
    pub(crate) fn event_input_count(&self) -> usize {
        self.buses.lock().event_inputs.len()
    }

    /// `[main-thread]`
    pub(crate) fn rescan_audio_ports(&self, flags: AudioPortsRescanFlags) {
        if flags.is_empty() {
            return;
        }
        let Some(ports) = self.caps.audio_ports.as_ref() else {
            return;
        };
        let (active, deactivating, applying) = {
            let ui = self.ui.lock();
            (ui.active, ui.deactivating, ui.applying_port_configuration)
        };
        if applying {
            return;
        }
        if deactivating {
            // From inside the plugin's deactivation: applied once it is done.
            self.ui.lock().pending_port_rescan |= flags;
            return;
        }
        if flags != AudioPortsRescanFlags::NAMES {
            if !active {
                self.rebuild_audio_buses();
                self.restart_component(kIoChanged as i32);
                return;
            }
            log::info!("vst3: audio_ports.rescan ignored while active, apart from names");
            if !flags.contains(AudioPortsRescanFlags::NAMES) {
                return;
            }
        }
        let names = |is_input: bool| -> Vec<Option<String>> {
            (0..ports.audio_port_count(is_input))
                .map(|index| ports.audio_port_info(index, is_input).map(|info| info.name))
                .collect()
        };
        let (inputs, outputs) = (names(true), names(false));
        {
            let mut buses = self.buses.lock();
            for (is_input, names) in [(true, inputs), (false, outputs)] {
                for (bus, name) in buses.list_mut(is_input).iter_mut().zip(names) {
                    if let Some(name) = name {
                        bus.name = name;
                    }
                }
            }
        }
        self.restart_component(kIoTitlesChanged as i32);
    }

    /// Applies a port rescan the plugin asked for while it was being deactivated. The
    /// buses change before `setActive(false)` returns, so a host that reads them or
    /// reactivates straight away gets the new set; the host hears `kIoChanged` from the
    /// next idle tick (`quirks::announce_after_set_active`). `[main-thread]`
    pub(crate) fn apply_rescan_from_deactivation(&self) {
        let (flags, active) = {
            let mut ui = self.ui.lock();
            (std::mem::take(&mut ui.pending_port_rescan), ui.active)
        };
        if flags.is_empty() {
            return;
        }
        if active {
            // The deactivation was refused: the rescan is one made while active.
            self.rescan_audio_ports(flags);
            return;
        }
        self.rebuild_audio_buses();
        crate::quirks::announce_after_set_active(&self.requests.io_changed);
    }

    /// Re-reads the plugin's audio ports into the bus model, asking the plugin with no
    /// lock held.
    pub(crate) fn rebuild_audio_buses(&self) {
        let mut rebuilt = self.buses.lock().clone();
        rebuilt.rebuild_audio(&self.caps.port_sources());
        *self.buses.lock() = rebuilt;
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        crate::idle::detach_run_loop(self);
        crate::idle::unregister(self.token);
        let (active, inactive) = {
            let proc = self.proc.get_mut();
            proc.block = None;
            (proc.active.take(), proc.inactive.take())
        };
        if let Some(mut core) = self.core.get_mut().get_mut().take() {
            if let Some(active) = active
                && let Err(error) = core.deactivate(active)
            {
                log::warn!("vst3: deactivation at teardown failed: {error}");
            }
            drop(inactive);
            core.destroy();
        }
        self.entry.release_instance();
    }
}
