//! The engine both Audio Unit backends run: the core plugin instance and its frozen
//! capabilities, the processor's lifecycle (activation, restarts, flushes, teardown), the
//! render kernel ([`Kernel`]), the queue of what the host sent between renders, and the
//! plugin's edits on their way back.
//!
//! A backend is a front end over one engine: it owns what its API version says about buses,
//! presets and properties, translates the host's calls into the engine's, and announces what
//! the engine reports the way its hosts listen ([`Announce`], [`UnitHost`], [`RenderHost`]).
//!
//! Locks, in the order they may be taken (a front end's own host lock comes first):
//! - `core`, re-entrant: the core instance, for activation and `on_main_thread`.
//! - `proc`: the processors, the kernel and the front end's render state. The render thread
//!   only ever `try_lock`s it and outputs silence when another thread is inside; every other
//!   thread goes through [`Engine::lock_proc`].
//! - `pending`: a spin lock held only to copy events. A render only tries it.
//!
//! A processor that panics is never called again until the next activation
//! ([`nova_format_runtime::FaultLatch`]): the block it panicked in and every later one are
//! silent, and so is every flush and reset, active or not.

mod host;
mod idle;
mod kernel;
mod lifecycle;
mod main_hop;
mod presets;
mod silence;
#[cfg(test)]
#[cfg(feature = "testing")]
mod tests;

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};

use arc_swap::ArcSwap;
use nova_format_runtime::{
    ArcHandoff, FaultLatch, MAX_OPEN_GESTURES, OpenGestures, lock_beside_render,
};
use nova_plugin_api::{
    ActiveProcessor, EventBuffer, HostContext, InactiveProcessor, InputEventQueue, LoadedFormat,
    NoteDialects, PluginAudioPortsConfigExtension, PluginAudioPortsExtension,
    PluginConfigurableAudioPortsExtension, PluginDescriptor, PluginGuiExtension, PluginInstance,
    PluginInstanceContext, PluginLatencyExtension, PluginNotePortsExtension, PluginParamsQuery,
    PluginPresetLoadExtension, PluginRenderExtension, PluginStateExtension,
    PluginSurroundExtension, PluginTailExtension, PluginTimerSupportExtension,
    PluginTrackInfoExtension, PresetDescriptor, State,
};
use nova_sync::SpscRing;
use parking_lot::{Mutex, ReentrantMutex};

use crate::editor::PendingResize;
use crate::elements::PortSources;
use crate::entry::AuEntry;
use crate::main_thread::PluginTimers;
use crate::midi::Dialect;
use crate::params::{Clumps, ParamTable};
use crate::pending::{Pending, Taken};
use crate::spin::SpinLock;
use crate::sys::{
    AudioComponentDescription, MIDIProtocolID, kAudioUnitType_Effect, kAudioUnitType_MusicEffect,
};

pub use host::{HostProxy, TailFlag, UnitHost};
pub use idle::TICK_MS;
pub use kernel::{InputBus, Kernel, RenderCall, RenderError, RenderHost, render_silence};
pub use lifecycle::{Activation, ActivationError, MAX_FRAMES_LIMIT};
pub use main_hop::{activate_from_host, deactivate_from_host};
pub use presets::{user_preset_by_file, user_preset_number};
pub use silence::Silence;

/// The capabilities the plugin returned when the instance was created; frozen.
pub struct Caps {
    /// Parameter info, values and text.
    pub params: Arc<dyn PluginParamsQuery>,
    /// The audio ports the buses are built from.
    pub audio_ports: Option<Arc<dyn PluginAudioPortsExtension>>,
    /// Lets the unit ask for other port widths and layouts.
    pub configurable_audio_ports: Option<Arc<dyn PluginConfigurableAudioPortsExtension>>,
    /// Named port configurations, offered as bus sets.
    pub audio_ports_config: Option<Arc<dyn PluginAudioPortsConfigExtension>>,
    /// Note ports: whether the unit takes MIDI and how many MIDI outputs it has.
    pub note_ports: Option<Arc<dyn PluginNotePortsExtension>>,
    /// Surround channel maps and ambisonic configs.
    pub surround: Option<Arc<dyn PluginSurroundExtension>>,
    /// State save and load, behind `ClassInfo` / `fullState`.
    pub state: Option<Arc<dyn PluginStateExtension>>,
    /// The editor.
    pub gui: Option<Arc<dyn PluginGuiExtension>>,
    /// Realtime or offline render mode.
    pub render: Option<Arc<dyn PluginRenderExtension>>,
    /// Loading factory presets by key.
    pub preset_load: Option<Arc<dyn PluginPresetLoadExtension>>,
    /// Told the track's name.
    pub track_info: Option<Arc<dyn PluginTrackInfoExtension>>,
    /// The tail length the unit reports.
    pub tail: Option<Arc<dyn PluginTailExtension>>,
    /// The latency the unit reports.
    pub latency: Option<Arc<dyn PluginLatencyExtension>>,
    /// Timers fired from the main thread's tick.
    pub timer_support: Option<Arc<dyn PluginTimerSupportExtension>>,
    /// Note names hosts show for an instrument's keys.
    pub note_name: Option<Arc<dyn nova_plugin_api::PluginNoteNameExtension>>,
    /// The plugin's MIDI CC to parameter map.
    pub midi_mapping: Option<Arc<dyn nova_plugin_api::PluginMidiMappingExtension>>,
    /// MIDI learn of that map.
    pub midi_learn: Option<Arc<dyn nova_plugin_api::PluginMidiLearnExtension>>,
    /// Told the host's render workgroup.
    pub audio_workgroup: Option<Arc<dyn nova_plugin_api::PluginAudioWorkgroupExtension>>,
    /// Pages of parameters for controllers: what an overview shows first.
    pub remote_controls: Option<Arc<dyn nova_plugin_api::PluginRemoteControlsExtension>>,
}

impl std::fmt::Debug for Caps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut list = f.debug_struct("Caps");
        for (name, present) in [
            ("audio_ports", self.audio_ports.is_some()),
            (
                "configurable_audio_ports",
                self.configurable_audio_ports.is_some(),
            ),
            ("audio_ports_config", self.audio_ports_config.is_some()),
            ("note_ports", self.note_ports.is_some()),
            ("surround", self.surround.is_some()),
            ("state", self.state.is_some()),
            ("gui", self.gui.is_some()),
            ("render", self.render.is_some()),
            ("preset_load", self.preset_load.is_some()),
            ("track_info", self.track_info.is_some()),
            ("tail", self.tail.is_some()),
            ("latency", self.latency.is_some()),
            ("timer_support", self.timer_support.is_some()),
            ("note_name", self.note_name.is_some()),
            ("midi_mapping", self.midi_mapping.is_some()),
            ("midi_learn", self.midi_learn.is_some()),
            ("audio_workgroup", self.audio_workgroup.is_some()),
            ("remote_controls", self.remote_controls.is_some()),
        ] {
            list.field(name, &present);
        }
        list.finish_non_exhaustive()
    }
}

impl Caps {
    fn of(core: &dyn PluginInstance) -> Self {
        Self {
            params: core.params(),
            audio_ports: core.audio_ports(),
            configurable_audio_ports: core.configurable_audio_ports(),
            audio_ports_config: core.audio_ports_config(),
            note_ports: core.note_ports(),
            surround: core.surround(),
            state: core.state(),
            gui: core.gui(),
            render: core.render(),
            preset_load: core.preset_load(),
            track_info: core.track_info(),
            tail: core.tail(),
            latency: core.latency(),
            timer_support: core.timer_support(),
            note_name: core.note_name(),
            midi_mapping: core.midi_mapping(),
            midi_learn: core.midi_learn(),
            audio_workgroup: core.audio_workgroup(),
            remote_controls: core.remote_controls(),
        }
    }

    /// Every audio port takes 64-bit samples, so the unit may render Float64 streams.
    pub fn takes_64_bit_samples(&self) -> bool {
        let Some(ports) = self.audio_ports.as_ref() else {
            return false;
        };
        [true, false].into_iter().all(|is_input| {
            (0..ports.audio_port_count(is_input)).all(|index| {
                ports
                    .audio_port_info(index, is_input)
                    .is_some_and(|info| info.flags.supports_64bits)
            })
        })
    }

    /// The first input or output note port, or `None` when there is none.
    pub fn note_port(&self, is_input: bool) -> Option<nova_plugin_api::NotePortInfo> {
        self.note_ports
            .as_ref()
            .and_then(|notes| notes.note_port_info(0, is_input))
    }

    /// How many note output ports the plugin has: one MIDI output each.
    pub fn midi_outputs(&self) -> u32 {
        self.note_ports
            .as_ref()
            .map_or(0, |notes| notes.note_port_count(false))
    }

    /// The MIDI protocol the unit asks its host to send (`AudioUnitMIDIProtocol`), given
    /// the one the host said it speaks (`HostMIDIProtocol`, 0 when it said none): MIDI 2.0
    /// whenever the note input takes it, so per-note controllers and full resolution
    /// arrive unconverted, unless the host speaks MIDI 1.0, which is then taken as sent.
    pub fn midi_protocol(&self, host: MIDIProtocolID) -> MIDIProtocolID {
        let takes_midi2 = self
            .note_port(true)
            .is_some_and(|port| port.supported_dialects.contains(NoteDialects::MIDI2));
        input_protocol(takes_midi2, host)
    }

    /// The name of each MIDI output, by index; an output the plugin doesn't describe is
    /// named by its number.
    pub fn midi_output_names(&self) -> Vec<String> {
        (0..self.midi_outputs())
            .map(|index| {
                self.note_ports
                    .as_ref()
                    .and_then(|ports| ports.note_port_info(index, false))
                    .map_or_else(|| format!("MIDI Out {}", index + 1), |port| port.name)
            })
            .collect()
    }

    /// Whether the plugin has a note input port.
    pub fn takes_midi(&self) -> bool {
        self.note_ports
            .as_ref()
            .is_some_and(|notes| notes.note_port_count(true) > 0)
    }
}

/// The protocol a unit whose note input does (or doesn't) take MIDI 2.0 asks a host that
/// speaks `host` to send.
fn input_protocol(takes_midi2: bool, host: MIDIProtocolID) -> MIDIProtocolID {
    if takes_midi2 && host != MIDIProtocolID::Protocol_1_0 {
        MIDIProtocolID::Protocol_2_0
    } else {
        MIDIProtocolID::Protocol_1_0
    }
}

/// An edit the plugin made, on its way to the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    /// The plugin began a gesture on the parameter with this ID.
    Begin(u32),
    /// The plugin set the parameter with this ID; the table holds the new value.
    Value(u32),
    /// The plugin ended a gesture on the parameter with this ID.
    End(u32),
}

/// What the engine tells its front end, which announces it the way its hosts listen.
pub trait Announce {
    /// The plugin's latency changed with an activation or a restart. Called under the
    /// front end's host lock, off the render thread.
    fn latency_changed(&self);

    /// The bypass parameter moved, from the host or the plugin. Called on any thread, the
    /// render's included: an implementation records it (an atomic flag) for the main
    /// thread's tick, and must not block, allocate or call the host.
    fn bypass_changed(&self) {}
}

/// Requests raised from any thread, the render thread included, and served by the main
/// thread's tick. The plugin's host proxy shares them ([`HostProxy`]). A front end keeps
/// what only its API version has beside these.
#[derive(Debug, Default)]
pub struct Requests {
    /// A parameter flush is wanted (the plugin's `request_flush`, or values left queued).
    pub flush: AtomicBool,
    /// The plugin asked for `on_main_thread`.
    pub callback: AtomicBool,
    /// The plugin asked to be restarted.
    pub restart: AtomicBool,
    /// The plugin wants to be processed. No Audio Unit can make its host render: each
    /// front end's tick does what its API version allows instead.
    pub process: AtomicBool,
    /// The plugin's state changed; hosts are told from the main thread.
    pub mark_dirty: AtomicBool,
    /// `ParamRescanFlags` bits of rescans made off the main thread, for the tick to
    /// announce.
    pub param_rescan: AtomicU32,
    /// The plugin's own user presets changed (or haven't been read yet): hosts' lists
    /// follow from the tick.
    pub presets_changed: AtomicBool,
    /// The editor size the plugin asked for off the main thread.
    pub resize: PendingResize,
}

/// The processing side; the render thread only ever `try_lock`s it.
pub struct ProcState<R> {
    /// The processor while the plugin is inactive.
    pub inactive: Option<Box<dyn InactiveProcessor>>,
    /// The processor while the plugin is active.
    pub active: Option<Box<dyn ActiveProcessor>>,
    /// The render kernel of the present activation.
    pub kernel: Option<Box<Kernel>>,
    /// The processor is up and renders may enter it. False while the unit's render
    /// resources stand but the plugin is being restarted underneath them: those renders
    /// output silence.
    pub rendering: bool,
    /// What the front end's render reads besides the kernel (the host's callbacks or
    /// blocks), so a render and a thread replacing them never overlap.
    pub render: R,
    /// Buffers for a flush of the inactive processor, made once.
    idle: IdleFlush,
}

impl<R: std::fmt::Debug> std::fmt::Debug for ProcState<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcState")
            .field("inactive", &self.inactive.is_some())
            .field("active", &self.active.is_some())
            .field("kernel", &self.kernel)
            .field("rendering", &self.rendering)
            .field("render", &self.render)
            .finish_non_exhaustive()
    }
}

impl<R> ProcState<R> {
    /// What a render needs to run the plugin, or `None` when it must output silence: the
    /// plugin is down or restarting, or its processor panicked.
    pub fn for_render(
        &mut self,
        fault: &FaultLatch,
    ) -> Option<(&mut dyn ActiveProcessor, &mut Kernel, &mut R)> {
        if !self.rendering || fault.is_tripped() {
            return None;
        }
        Some((
            self.active.as_deref_mut()?,
            self.kernel.as_deref_mut()?,
            &mut self.render,
        ))
    }
}

/// Storage a parameter flush of the inactive processor uses.
struct IdleFlush {
    taken: Taken,
    queue: InputEventQueue,
    output: EventBuffer,
    gestures: OpenGestures,
}

impl IdleFlush {
    fn new() -> Self {
        Self {
            taken: Taken::new(),
            queue: InputEventQueue::with_capacity(crate::pending::EVENTS * 2),
            output: EventBuffer::with_capacity(1024, 0),
            gestures: OpenGestures::with_capacity(MAX_OPEN_GESTURES),
        }
    }
}

/// How a state load ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restore {
    /// The plugin has no state to load, or the state was empty: nothing changed.
    Nothing,
    /// The plugin loaded the state.
    Loaded,
    /// Another restore is running further up this thread's stack.
    Reentered,
    /// The plugin refused the state.
    Failed,
}

/// Edits the plugin can queue between two deliveries.
const EDIT_QUEUE: usize = 4096;
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// The plugin and its descriptor, as [`Engine::create`] hands them to a front end.
pub struct Created<R> {
    /// The engine over the new instance.
    pub engine: Engine<R>,
    /// The plugin's descriptor.
    pub descriptor: PluginDescriptor,
    /// What the plugin was told of its host.
    pub host_context: HostContext,
    /// Fills in the host's identity once the front end learns it.
    pub host_identifier: nova_host_context::AuHostIdentifierWriter,
}

impl<R: std::fmt::Debug> std::fmt::Debug for Created<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Created")
            .field("engine", &self.engine)
            .field("plugin", &self.descriptor.id)
            .finish_non_exhaustive()
    }
}

/// One plugin instance behind a unit, and everything its front end shares between the
/// host's threads. `R` is the front end's render state, kept under the processor lock.
pub struct Engine<R> {
    /// The backend's name in log lines ("au", "auv3").
    label: &'static str,
    entry: &'static AuEntry,
    core: ReentrantMutex<RefCell<Option<Box<dyn PluginInstance>>>>,
    /// The plugin's capabilities, frozen at creation.
    pub caps: Caps,
    /// The port capabilities the buses are built from.
    pub sources: PortSources,
    /// How host MIDI is handed to the plugin's note input.
    pub dialect: Dialect,
    /// The note input takes MPE.
    pub mpe: bool,
    /// The protocol the host wants the unit's MIDI in (`HostMIDIProtocol`); 0 until it
    /// says. Fixed while the unit is initialized.
    host_midi_protocol: AtomicI32,
    /// The entry's factory presets for this plugin, in the entry's order.
    pub presets: Vec<&'static PresetDescriptor>,
    /// Parameter clump IDs, kept across rescans.
    pub clumps: Clumps,
    /// Replaced whole on a rescan ([`replace_params`](Self::replace_params)); values are
    /// read and written from any thread, the render's included, which must neither wait
    /// for nor miss a swap.
    params: ArcSwap<ParamTable>,
    /// A replaced table on its way to the kernel, which keeps its own reference.
    params_handoff: ArcHandoff<ParamTable>,
    /// The tables replaced since the plugin was last deactivated. A reader on a real-time
    /// thread ([`params`](Self::params)) can be left holding a table's last reference when
    /// it is replaced under it, and would free it there: the tables are kept until no
    /// render runs.
    replaced_params: Mutex<Vec<Arc<ParamTable>>>,
    /// The render `try_lock`s it; every other thread goes through [`Self::lock_proc`].
    pub proc: Mutex<ProcState<R>>,
    /// What the host sent between renders.
    pub pending: SpinLock<Pending>,
    /// The plugin's edits, from the render (or an idle flush) to the main thread's tick.
    pub edits: SpscRing<Edit>,
    /// Edits the queue had no room for since the main thread last looked.
    dropped_edits: AtomicU32,
    /// What the plugin asked for, served by the main thread's tick.
    pub requests: Arc<Requests>,
    /// The active processor reported a new tail, to announce from the tick.
    pub tail_changed: Arc<AtomicBool>,
    /// The host's bypass as the render thread sees it.
    pub bypass: AtomicBool,
    /// Parameter gestures the plugin has open.
    pub open_gestures: AtomicU32,
    /// A render ran since the main thread's last tick.
    pub rendered: AtomicBool,
    /// A host's reset found the processor busy: the next render runs it.
    reset_pending: AtomicBool,
    /// A reset asked the next render to render whatever its timestamp.
    render_time_reset: AtomicBool,
    /// The processor panicked: it is not called again until the next activation.
    pub fault: FaultLatch,
    /// The plugin's activation and deactivation need the main thread
    /// ([`activate_from_host`], [`deactivate_from_host`]).
    activates_on_main: bool,
    /// Zeros for a render that can't run the plugin and was given no buffers.
    pub silence: Silence,
    /// The plugin's timers.
    pub timers: PluginTimers,
    flush_clock: Mutex<idle::FlushClock>,
    /// Identifies the engine in its front end's
    /// [`InstanceRegistry`](nova_format_runtime::InstanceRegistry).
    pub token: u64,
    destroyed: AtomicBool,
}

impl<R> std::fmt::Debug for Engine<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("label", &self.label)
            .field("token", &self.token)
            .field("caps", &self.caps)
            .field("bypass", &self.bypass)
            .field("fault", &self.fault.is_tripped())
            .field("destroyed", &self.destroyed)
            .finish_non_exhaustive()
    }
}

impl<R> Engine<R> {
    /// Creates the plugin instance a host opened: the core instance through `proxy`'s
    /// `Host*` traits, its capabilities, an inactive processor and the parameter table.
    /// The entry counts the instance from here until [`teardown`](Self::teardown).
    pub fn create<U: UnitHost>(
        label: &'static str,
        entry: &'static AuEntry,
        plugin_index: usize,
        description: &AudioComponentDescription,
        format: LoadedFormat,
        proxy: &Arc<HostProxy<U>>,
        render: R,
    ) -> Option<Created<R>> {
        let descriptor = entry.descriptor(plugin_index)?;
        let (host_context, host_identifier) = HostContext::detect_native(format, None);
        let fault = FaultLatch::new();
        let context = PluginInstanceContext {
            host_params: proxy.clone(),
            host_state: proxy.clone(),
            host_audio_ports: proxy.clone(),
            host_note_ports: proxy.clone(),
            host_lifecycle: proxy.clone(),
            host_gui: proxy.clone(),
            host_run_loop: proxy.clone(),
            host_context: host_context.clone(),
            format,
            processor_fault: fault.fault(),
        };
        entry.retain_instance();
        let created = entry
            .plugin_factory()
            .and_then(|factory| factory.create_plugin(descriptor.id, context));
        let Some(mut core) = created else {
            log::warn!(
                "{label}: the plugin factory created no {} instance",
                descriptor.id
            );
            entry.release_instance();
            return None;
        };
        let caps = Caps::of(core.as_ref());
        let activates_on_main = core.activation_needs_main_thread();
        let inactive = match core.initialize_processor() {
            Ok(inactive) => inactive,
            Err(error) => {
                log::warn!("{label}: {} failed to initialize: {error}", descriptor.id);
                core.destroy();
                drop(core);
                entry.release_instance();
                return None;
            }
        };
        let input = caps.note_port(true);
        let dialect = input.as_ref().map_or(
            Dialect::new(NoteDialects::NOTE, NoteDialects::empty()),
            |port| Dialect::new(port.preferred_dialect, port.supported_dialects),
        );
        let mpe = input
            .as_ref()
            .is_some_and(|port| port.supported_dialects.contains(NoteDialects::MIDI_MPE));
        let presets: Vec<&'static PresetDescriptor> = entry
            .presets()
            .iter()
            .filter(|preset| preset.plugin_id.to_bytes() == descriptor.id.as_bytes())
            .collect();
        let sources = PortSources {
            ports: caps.audio_ports.clone(),
            configurable: caps.configurable_audio_ports.clone(),
            surround: caps.surround.clone(),
            bus_sets: caps.audio_ports_config.clone(),
            effect: description.componentType == kAudioUnitType_Effect
                || description.componentType == kAudioUnitType_MusicEffect,
            label,
        };
        let clumps = Clumps::default();
        let table = ParamTable::build(caps.params.as_ref(), &clumps);
        let bypass = table
            .bypass
            .and_then(|id| table.get(id))
            .is_some_and(|param| table.is_bypassing(f64::from(param.value())));
        let engine = Self {
            label,
            entry,
            core: ReentrantMutex::new(RefCell::new(Some(core))),
            caps,
            sources,
            dialect,
            mpe,
            host_midi_protocol: AtomicI32::new(0),
            presets,
            clumps,
            params: ArcSwap::from_pointee(table),
            params_handoff: ArcHandoff::new(),
            replaced_params: Mutex::new(Vec::new()),
            proc: Mutex::new(ProcState {
                inactive: Some(inactive),
                active: None,
                kernel: None,
                rendering: false,
                render,
                idle: IdleFlush::new(),
            }),
            pending: SpinLock::new(Pending::new()),
            edits: SpscRing::new(EDIT_QUEUE),
            dropped_edits: AtomicU32::new(0),
            requests: proxy.requests(),
            tail_changed: Arc::new(AtomicBool::new(false)),
            bypass: AtomicBool::new(bypass),
            open_gestures: AtomicU32::new(0),
            rendered: AtomicBool::new(false),
            reset_pending: AtomicBool::new(false),
            render_time_reset: AtomicBool::new(false),
            fault,
            activates_on_main,
            silence: Silence::new(),
            timers: PluginTimers::default(),
            flush_clock: Mutex::new(idle::FlushClock::default()),
            token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
            destroyed: AtomicBool::new(false),
        };
        Some(Created {
            engine,
            descriptor,
            host_context,
            host_identifier,
        })
    }

    /// The host said which MIDI protocol it wants the unit's MIDI in
    /// (`HostMIDIProtocol`). Takes effect at the next activation.
    pub fn set_host_midi_protocol(&self, protocol: MIDIProtocolID) {
        self.host_midi_protocol.store(protocol.0, Ordering::Release);
    }

    /// The protocol the host wants the unit's MIDI in; 0 when it said none.
    pub fn host_midi_protocol(&self) -> MIDIProtocolID {
        MIDIProtocolID(self.host_midi_protocol.load(Ordering::Acquire))
    }

    /// The MIDI protocol the unit asks its host to send ([`Caps::midi_protocol`]).
    pub fn midi_protocol(&self) -> MIDIProtocolID {
        self.caps.midi_protocol(self.host_midi_protocol())
    }

    /// The plugin's MIDI goes out as MIDI 2.0: it has a MIDI output and the host asked for
    /// MIDI 2.0. The plugin is told it may send it.
    pub fn sends_midi2(&self) -> bool {
        self.caps.midi_outputs() > 0 && self.host_midi_protocol() == MIDIProtocolID::Protocol_2_0
    }

    /// The parameters hosts show in an overview, at most `count`
    /// ([`ParamTable::overview`]). `[main-thread]`
    pub fn overview_params(&self, count: usize) -> Vec<u32> {
        let pages = self
            .caps
            .remote_controls
            .as_ref()
            .map(|pages| pages.current_pages())
            .unwrap_or_default();
        self.table().overview(&pages, count)
    }

    /// The backend's name in log lines ("au", "auv3").
    pub fn label(&self) -> &'static str {
        self.label
    }

    /// The component the instance was created from.
    pub fn entry(&self) -> &'static AuEntry {
        self.entry
    }

    /// Runs `call` on the core instance, unless it is gone or already in use further up
    /// this thread's stack (a host callback re-entering activation).
    pub fn with_core<T>(&self, call: impl FnOnce(&mut dyn PluginInstance) -> T) -> Option<T> {
        let guard = self.core.lock();
        let mut slot = guard.try_borrow_mut().ok()?;
        slot.as_mut().map(|core| call(core.as_mut()))
    }

    /// The processor's state, from any thread but the render's ([`lock_beside_render`]).
    pub fn lock_proc(&self) -> parking_lot::MutexGuard<'_, ProcState<R>> {
        lock_beside_render(&self.proc)
    }

    /// The parameter table, to keep. `[non-realtime]`
    pub fn table(&self) -> Arc<ParamTable> {
        self.params.load_full()
    }

    /// The parameter table, for the length of a call. `[realtime-safe]`
    pub fn params(&self) -> arc_swap::Guard<Arc<ParamTable>> {
        self.params.load()
    }

    /// Makes `table` the parameter table (the plugin rescanned its parameters): for every
    /// reader at once, and for the render kernel from its next block or flush. Returns the
    /// table as it is shared. `[non-realtime]`
    pub fn replace_params(&self, table: ParamTable) -> Arc<ParamTable> {
        let table = Arc::new(table);
        let replaced = self.params.swap(table.clone());
        self.params_handoff.offer(table.clone());
        self.replaced_params.lock().push(replaced);
        table
    }

    /// Frees the tables replaced while the plugin was active. Only once no render runs.
    fn free_replaced_params(&self) {
        self.params_handoff.collect();
        let replaced = std::mem::take(&mut *self.replaced_params.lock());
        drop(replaced);
    }

    /// Whether the host closed the unit ([`mark_destroyed`](Self::mark_destroyed)).
    pub fn is_destroyed(&self) -> bool {
        self.destroyed.load(Ordering::Acquire)
    }

    /// The host closed the unit: its proxy goes inert and the tick skips it.
    pub fn mark_destroyed(&self) {
        self.destroyed.store(true, Ordering::Release);
    }

    /// The plugin's latency in samples; 0 without a latency extension.
    pub fn latency_frames(&self) -> u32 {
        self.caps
            .latency
            .as_ref()
            .map_or(0, |latency| latency.latency_frames())
    }

    /// The plugin's tail at `sample_rate`, in seconds; infinite when it says so.
    pub fn tail_seconds(&self, sample_rate: f64) -> f64 {
        let Some(tail) = self.caps.tail.as_ref() else {
            return 0.0;
        };
        let frames = tail.tail_frames();
        if frames == u32::MAX {
            return f64::INFINITY;
        }
        if sample_rate > 0.0 {
            f64::from(frames) / sample_rate
        } else {
            0.0
        }
    }

    /// Records the bypass state and tells the front end when it changed.
    /// `[realtime-safe]`
    pub fn note_bypass(&self, bypassing: bool, announce: &impl Announce) {
        if self.bypass.swap(bypassing, Ordering::AcqRel) != bypassing {
            announce.bypass_changed();
        }
    }

    /// Reads every value from the plugin again (after a state or preset load) and the
    /// bypass with them.
    pub fn sync_values(&self, announce: &impl Announce) {
        let table = self.table();
        table.sync_values(self.caps.params.as_ref());
        if let Some(param) = table.bypass.and_then(|id| table.get(id)) {
            self.note_bypass(table.is_bypassing(f64::from(param.value())), announce);
        }
    }

    /// Queues an edit for the host. `[realtime-safe]`
    fn push_edit(&self, edit: Edit) -> bool {
        let pushed = self.edits.push(edit);
        if !pushed {
            self.dropped_edits.fetch_add(1, Ordering::Relaxed);
        }
        pushed
    }

    /// The plugin ended one of its gestures. `[realtime-safe]`
    fn gesture_closed(&self) {
        // Never below zero: a deactivation zeroes the count whatever was open.
        let _ = self
            .open_gestures
            .try_update(Ordering::AcqRel, Ordering::Acquire, |open| {
                open.checked_sub(1)
            });
    }

    // State.

    /// The plugin's state bytes (empty for a plugin without state), with the values the
    /// host set since the last render or flush in them: an inactive plugin gets them now
    /// rather than at the next idle flush. `[front end's host lock]`
    ///
    /// # Errors
    ///
    /// The plugin's error when it fails to save its state.
    pub fn save_state(&self, announce: &impl Announce) -> nova_plugin_api::PluginResult<Vec<u8>> {
        self.flush_inactive(announce);
        let Some(state) = self.caps.state.as_ref() else {
            return Ok(Vec::new());
        };
        let prepared = state.save_state().inspect_err(|error| {
            log::warn!("{}: saving the state failed: {error}", self.label);
        })?;
        let bytes = prepared.state.bytes;
        if let Some(completion) = prepared.completion {
            completion.complete(nova_plugin_api::StateSaveOutcome::Written);
        }
        Ok(bytes)
    }

    /// Hands a state's bytes to the plugin, holding back the host's parameter values from
    /// before the load ([`Pending`]'s recall). No lock but the front end's is held while
    /// the plugin loads: renders go on (without parameter values), and a listener the
    /// plugin notifies may render or set parameters. `[front end's host lock]`
    pub fn restore_state(&self, bytes: Vec<u8>) -> Restore {
        if bytes.is_empty() {
            return Restore::Nothing;
        }
        let Some(state) = self.caps.state.clone() else {
            return Restore::Nothing;
        };
        if !self.pending.lock().begin_recall() {
            return Restore::Reentered;
        }
        // A render that took values before the restore began may still be handing them to
        // the plugin: wait for it, so none lands after the load and undoes it. Later
        // renders and flushes find the values held back.
        drop(self.lock_proc());
        let loaded = match state.restore_state(State { bytes }) {
            Ok(()) => true,
            Err(error) => {
                log::warn!("{}: restoring the state failed: {error}", self.label);
                false
            }
        };
        self.pending.lock().end_recall(loaded);
        // A flush during the load held values back: deliver what's left, rendering or not.
        self.requests.flush.store(true, Ordering::Release);
        if loaded {
            Restore::Loaded
        } else {
            Restore::Failed
        }
    }

    // Teardown.

    /// Destroys the core instance and gives the entry its count back. Once: false when it
    /// was already done.
    pub fn teardown(&self) -> bool {
        let core = self.core.lock().borrow_mut().take();
        let Some(mut core) = core else {
            return false;
        };
        let (active, inactive, kernel) = {
            let mut proc = self.lock_proc();
            proc.rendering = false;
            (proc.active.take(), proc.inactive.take(), proc.kernel.take())
        };
        drop(kernel);
        self.free_replaced_params();
        if let Some(active) = active {
            match core.deactivate(active) {
                Ok(inactive) => drop(inactive),
                Err(error) => log::warn!("{}: deactivation failed: {error}", self.label),
            }
        }
        drop(inactive);
        core.destroy();
        drop(core);
        self.entry.release_instance();
        true
    }
}
