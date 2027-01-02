//! One place for a hosted plugin, behind fixed buses: loads, swaps between any two plugins
//! with a crossfade, hot reloads with the state carried over, keeps a crashed or missing
//! plugin's identity and state, and reports latency changes.
//!
//! While the host is active the slot owns a [`Graph`] whose processor runs on the audio
//! thread:
//!
//! ```text
//! INPUT ─▶ input matrix ─▶ plugin ─▶ output matrix ─▶ latency pad ─▶ [policy] ─▶ OUTPUT
//!   └──────────── events ───▶┘
//! ```
//!
//! Every node from the input matrix to the policy belongs to the plugin's chain and is
//! made and removed with it.
//!
//! A swap builds the new chain beside the old one and commits once: with the graph's
//! commit fade the old chain's connections fade out while the new one's fade in, and the
//! old plugin's main-thread half is dropped once its node has left the audio thread.
//! Swapping never deactivates the host, so the DAW keeps playing; only a latency change it
//! must hear about asks it for a restart (or, with a fixed latency budget, never).

mod builds;
mod bypass;
mod chain;
mod config;
mod error;
mod load;
mod menus;
mod notes;
mod report;
mod requests;
mod rewire;
mod routing;
mod tails;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nova_graph::{Connection, Graph, GraphConfig, GraphProcessor, NodeId};
use nova_plugin_host::{ContextMenuTarget, CrashInfo, MenuItem, PluginDescription, PortShape};

use crate::copies::BundleCopy;
use crate::diagnostics::{EventLog, Level, LoadMeter, Timings};
use crate::hooks::{LoadGate, OutputPolicy};
use crate::matrix::{ChannelMatrix, MatrixHandle, MatrixNode};
use crate::plugin::{LoadOptions, LoadedPlugin};
use crate::rematch::MappingHint;

pub use builds::{LastGood, StateOutcome};
pub use config::{LatencyMode, SlotConfig};
pub use error::{SlotError, StartError};
pub use tails::{OVERRUN, QuietMeter};

use config::{bus_list, channels, counts};

/// What the slot asks of its host after [`Slot::poll`] or a load.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum SlotEvent {
    /// Report a new latency: restart (deactivate and activate) to do it.
    LatencyChanged(u32),
    /// The plugin asks to be restarted (deactivated and activated): a restart of the
    /// host does it. It may report a new latency then.
    RestartRequested,
    /// The hosted plugin's parameters changed (another plugin, a new build, a rescan):
    /// rebind macros and rename them.
    ParamsChanged,
    /// The plugin's editor took hold of a parameter (`begin`) or let go of it: the
    /// changes in between are one gesture.
    ParamGesture {
        /// The parameter's ID.
        id: u32,
        /// True when the gesture starts, false when it ends.
        begin: bool,
    },
    /// A hosted parameter moved by itself (its editor).
    ParamChanged {
        /// The parameter's ID.
        id: u32,
        /// Its new value, in the format's own units.
        value: f64,
    },
    /// Its state changed: mark the project dirty.
    StateDirty,
    /// Its tail changed.
    TailChanged,
    /// The embedded editor asks for another size.
    EditorResize {
        /// The width asked for, in the editor's units.
        width: u32,
        /// The height asked for, in the editor's units.
        height: u32,
    },
    /// Its resize hints changed.
    EditorHintsChanged,
    /// The user closed its floating editor.
    EditorClosed,
    /// The plugin asks the host to show its context menu for `target`
    /// ([`Slot::popup_menu`]), clicked `x` from the left of its embedded editor (in the
    /// editor's units: points on macOS, pixels elsewhere); `None` for a floating one.
    ContextMenu {
        /// What the menu is for.
        target: ContextMenuTarget,
        /// Where it was asked for, across an embedded editor.
        x: Option<i32>,
    },
    /// One of the host's items ([`Slot::set_context_menu_items`]) was picked from a context
    /// menu of the plugin's.
    ContextMenuAction {
        /// What the menu was for.
        target: ContextMenuTarget,
        /// The item's action.
        action: u32,
    },
    /// The plugin loaded one of its presets by itself (its own preset browser).
    PresetLoaded {
        /// Where the preset came from.
        location: nova_plugin_host::PresetLocation,
        /// Its key within the location (for some formats its name).
        load_key: String,
    },
    /// The plugin's process died; it is silent until reloaded.
    Crashed(String),
}

/// What state a load starts the plugin with.
#[derive(Debug, Clone, PartialEq)]
pub enum StartState {
    /// Its own defaults.
    Fresh,
    /// These bytes (a saved session).
    Bytes(Vec<u8>),
    /// The current plugin's state, when the new one has the same identity (a reload, a
    /// new version); fresh otherwise.
    Carry,
    /// A new build of the current plugin (its identifier may differ): the current state,
    /// or, when the build refuses it, the current parameter values matched to the build's
    /// parameters (`hint` first). The replaced build becomes the one to roll back to, and
    /// the user's routing edits carry over where the new buses still have their channels.
    NewBuild {
        /// What the source says it renamed or renumbered, if it knows.
        hint: Option<MappingHint>,
    },
}

/// A plugin the slot should host but can't (missing, refused, crashed while loading):
/// kept so that saving the host's state doesn't lose it, and shown as a placeholder.
#[derive(Debug, Clone, PartialEq)]
pub struct Placeholder {
    /// The plugin to host.
    pub description: PluginDescription,
    /// Its version, as its source named it.
    pub version: String,
    /// Its last known state, saved with the host's.
    pub state: Vec<u8>,
    /// Why it can't be hosted, for the user.
    pub reason: String,
}

/// A replaced plugin's main-thread half, kept while its node may still run: dropping it
/// ends an out-of-process plugin's helper, which would cut the node's fade-out to
/// silence.
struct Retiring {
    _plugin: LoadedPlugin,
    /// The plugin's node in the graph it was removed from; `None` when the host wasn't
    /// active, so there was none.
    node: Option<NodeId>,
}

/// Why a plugin's chain couldn't be put in the graph, and the plugin's node when it got
/// as far as the graph: removed from it again, but possibly still on the audio thread.
struct FailedChain {
    error: StartError,
    node: Option<NodeId>,
}

struct Chain {
    /// Every node of the chain, the plugin's first and the policy's included (they go
    /// together).
    nodes: Vec<NodeId>,
    /// The output policy's node: never bypassed.
    policy: Option<NodeId>,
    input: Option<MatrixHandle>,
    output: Option<MatrixHandle>,
    /// The dry/wet mix, for a slot with a main input and output (see [`Slot::set_mix`]).
    mix: Option<MatrixHandle>,
    /// How long the plugin's output has been quiet (see `tails`).
    quiet: Arc<QuietMeter>,
    /// The gate in front of a plugin that takes events: never bypassed (see `notes`).
    notes: Option<(NodeId, notes::NoteGateHandle)>,
}

impl Chain {
    fn plugin(&self) -> NodeId {
        self.nodes[0]
    }

    /// The note gate's handle, for a plugin that takes events.
    fn note_gate(&self) -> Option<&notes::NoteGateHandle> {
        self.notes.as_ref().map(|(_, handle)| handle)
    }

    /// The nodes a bypass bypasses: all but the output policy's and the note gate's.
    fn bypassable(&self) -> impl Iterator<Item = NodeId> + '_ {
        let gate = self.notes.as_ref().map(|(gate, _)| *gate);
        self.nodes
            .iter()
            .copied()
            .filter(move |&node| Some(node) != self.policy && Some(node) != gate)
    }
}

struct Active {
    graph: Graph,
    sample_rate: f64,
    max_block: u32,
    chain: Option<Chain>,
    /// What the host was told at activation; it holds until the host restarts.
    reported_latency: u32,
    /// A different latency the host was asked to restart for.
    announced: Option<u32>,
    /// While nothing is hosted (and nothing is missing), the main input goes to the main
    /// output, as a bypassed rack would, through the default mix when their layouts
    /// differ, and notes go straight through; not for a slot set silent when empty, nor
    /// with an output policy (see `Slot::may_pass_through`).
    through: Vec<Connection>,
    /// The default mix's node, when the main buses' layouts differ.
    through_mix: Option<NodeId>,
}

impl Active {
    /// Takes a chain's nodes out of the graph.
    fn remove_nodes(&mut self, nodes: impl IntoIterator<Item = NodeId>) {
        for node in nodes {
            // Can't fail: the slot added each of a chain's nodes and removes it once.
            let _ = self.graph.remove_node(node);
        }
    }

    fn pass_through(&mut self, inputs: &[PortShape], outputs: &[PortShape]) {
        let events = Connection::events(NodeId::INPUT, NodeId::OUTPUT);
        if self.graph.connect(events).is_ok() {
            self.through.push(events);
        }
        let (Some(input), Some(output)) = (inputs.first(), outputs.first()) else {
            return;
        };
        let channels = input.channels.min(output.channels);
        if input == output {
            for channel in 0..channels {
                let connection = Connection::audio(NodeId::INPUT, channel, NodeId::OUTPUT, channel);
                if self.graph.connect(connection).is_ok() {
                    self.through.push(connection);
                }
            }
            return;
        }
        let Ok(matrix) = ChannelMatrix::adapt_shape(input, output) else {
            return;
        };
        let mix = self.graph.add_node(MatrixNode::new(&matrix).0);
        self.through_mix = Some(mix);
        let wire = (0..input.channels)
            .map(|channel| Connection::audio(NodeId::INPUT, channel, mix, channel))
            .chain(
                (0..output.channels)
                    .map(|channel| Connection::audio(mix, channel, NodeId::OUTPUT, channel)),
            );
        for connection in wire {
            if self.graph.connect(connection).is_ok() {
                self.through.push(connection);
            }
        }
    }

    fn stop_passing_through(&mut self) {
        for connection in std::mem::take(&mut self.through) {
            self.graph.disconnect(&connection);
        }
        if let Some(mix) = self.through_mix.take() {
            // Can't fail: added by `pass_through` and removed once.
            let _ = self.graph.remove_node(mix);
        }
    }
}

struct Current {
    plugin: LoadedPlugin,
    version: String,
    source: String,
    /// The plugin's buses, as it reports them after the slot asked for its own (or from
    /// the scan, else its node's totals).
    inputs: Vec<PortShape>,
    outputs: Vec<PortShape>,
    events: bool,
    /// The note dialects it takes (`CLAP_NOTE_DIALECT_*`, 0 when unknown).
    dialects_in: u32,
    /// Its note ports as it reported them after a rescan; until one, the scan's.
    note_ports: Option<nova_plugin_host::NotePorts>,
}

impl Current {
    /// The note ports: as the plugin last reported them, else as scanned; `None` when
    /// neither is known.
    fn note_ports(&self) -> Option<nova_plugin_host::NotePorts> {
        self.note_ports.or_else(|| {
            let ports = self.plugin.description().ports.as_ref()?;
            Some(nova_plugin_host::NotePorts {
                inputs: ports.note_inputs,
                outputs: ports.note_outputs,
                dialects_in: ports.note_dialects_in,
                dialects_out: ports.note_dialects_out,
            })
        })
    }

    /// Whether notes and MIDI reach the plugin: its node takes events, and it has a note
    /// input, as far as it says.
    fn takes_notes(&self) -> bool {
        self.events && self.note_ports().is_none_or(|ports| ports.inputs > 0)
    }

    /// Whether the plugin sends notes or MIDI, as far as it says.
    fn sends_notes(&self) -> bool {
        self.note_ports().is_some_and(|ports| ports.outputs > 0)
    }
}

/// The slot (main thread).
pub struct Slot {
    config: SlotConfig,
    options: LoadOptions,
    current: Option<Current>,
    placeholder: Option<Placeholder>,
    active: Option<Active>,
    /// Replaced plugins whose nodes the audio thread may still run.
    retiring: Vec<Retiring>,
    /// The plugin's node while its chain is down to be wired again (see `rewire`).
    rewiring: Option<NodeId>,
    /// Replaced plugins heard out with their input cut (see `tails`).
    tailing: Vec<tails::Tailing>,
    /// The bypassed plugin heard out (see `bypass`).
    bypass_ring: Option<bypass::BypassRing>,
    /// Events from loads, handed out by the next poll.
    pending: Vec<SlotEvent>,
    /// Bundles this slot loaded in process before (see `load`).
    loaded_paths: std::collections::HashSet<std::path::PathBuf>,
    /// The host's items for its plugins' context menus, given to each plugin it loads.
    menu_items: Vec<MenuItem>,
    /// The host's track, told to each plugin it loads.
    track: Option<nova_plugin_host::TrackInfo>,
    /// The user's matrices; `None` uses the default mix for the plugin's buses.
    input_matrix: Option<ChannelMatrix>,
    output_matrix: Option<ChannelMatrix>,
    bypassed: bool,
    /// The plugin's share of the main output, 0 (dry) to 1 (see [`set_mix`](Self::set_mix)).
    mix: f32,
    /// Offline rendering, told to each plugin the slot loads (see
    /// [`set_offline`](Self::set_offline)).
    offline: bool,
    /// The plugin's source isn't offering it ([`crate::binding`]): bypassed like the user's
    /// bypass, which leaves an effect's input dry and an instrument silent.
    standby: bool,
    meter: Arc<LoadMeter>,
    log: EventLog,
    timings: Timings,
    crash: Option<CrashInfo>,
    /// The last state read from the plugin, for a reload after it crashed.
    last_state: Option<Vec<u8>>,
    last_state_at: Option<Instant>,
    gate: Option<Arc<dyn LoadGate>>,
    policy: Option<Arc<dyn OutputPolicy>>,
    /// Whether the main input and notes go straight through while nothing is hosted (see
    /// [`set_through_when_empty`](Self::set_through_when_empty)).
    through_when_empty: bool,
    /// The build a newer one replaced, to roll back to.
    last_good: Option<LastGood>,
    /// The state the running build was given when it replaced the previous one.
    previous_state: Option<Vec<u8>>,
    state_outcome: StateOutcome,
    /// Where builds' bundles are copied, while the plugin is a build that may be replaced.
    build_copies: Option<PathBuf>,
    /// The copy of the running build's bundle.
    current_copy: Option<PathBuf>,
    /// This slot's copies by their folders: the only folders it ever deletes, each when
    /// its build is retired, the rest with the slot. Never restored from a state, which
    /// may come from anyone. Declared last, so a build running from a copy is unloaded
    /// before its copy goes.
    made_copies: std::collections::HashMap<PathBuf, BundleCopy>,
    /// A plugin loading out of process in the background ([`Slot::begin_load`]).
    #[cfg(any(unix, windows))]
    loading: Option<load::Loading>,
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Slot")
            .field("config", &self.config)
            .field("plugin", &self.plugin())
            .field("version", &self.version())
            .field("source", &self.source())
            .field(
                "placeholder",
                &self.placeholder.as_ref().map(|p| &p.description.name),
            )
            .field("active", &self.is_active())
            .field("bypassed", &self.bypassed)
            .field("standby", &self.standby)
            .field("crash", &self.crash)
            .field("state_outcome", &self.state_outcome)
            .finish_non_exhaustive()
    }
}

/// How often a plugin that reports state changes has its state read for crash recovery.
const STATE_REFRESH: Duration = Duration::from_secs(1);

impl Slot {
    /// An empty, inactive slot with `config`'s buses, loading with `options`.
    pub fn new(config: SlotConfig, options: LoadOptions) -> Self {
        Self {
            config,
            options,
            current: None,
            placeholder: None,
            active: None,
            retiring: Vec::new(),
            rewiring: None,
            tailing: Vec::new(),
            bypass_ring: None,
            pending: Vec::new(),
            loaded_paths: std::collections::HashSet::new(),
            menu_items: Vec::new(),
            track: None,
            input_matrix: None,
            output_matrix: None,
            bypassed: false,
            mix: 1.0,
            offline: false,
            standby: false,
            meter: Arc::new(LoadMeter::default()),
            log: EventLog::new(64),
            timings: Timings::default(),
            crash: None,
            last_state: None,
            last_state_at: None,
            gate: None,
            policy: None,
            through_when_empty: true,
            last_good: None,
            previous_state: None,
            state_outcome: StateOutcome::Fresh,
            build_copies: None,
            current_copy: None,
            made_copies: std::collections::HashMap::new(),
            #[cfg(any(unix, windows))]
            loading: None,
        }
    }

    /// The sample rate the slot is activated at.
    pub fn sample_rate(&self) -> Option<f64> {
        self.active.as_ref().map(|active| active.sample_rate)
    }

    /// The fixed buses and behaviour.
    pub fn config(&self) -> &SlotConfig {
        &self.config
    }

    /// How the next loads load (isolation, helper, host info); a plugin already hosted
    /// keeps how it was loaded.
    pub fn options(&self) -> &LoadOptions {
        &self.options
    }

    /// Changes how the next loads load ([`options`](Self::options)).
    pub fn options_mut(&mut self) -> &mut LoadOptions {
        &mut self.options
    }

    /// Sets or removes the gate checked before every load, reload and swap.
    pub fn set_gate(&mut self, gate: Option<Arc<dyn LoadGate>>) {
        self.gate = gate;
    }

    /// Applies to every chain built from now on: the next load, reload, swap or
    /// activation.
    pub fn set_policy(&mut self, policy: Option<Arc<dyn OutputPolicy>>) {
        self.policy = policy;
    }

    /// Whether the slot passes its main input and notes straight through while nothing is
    /// hosted, as a bypassed effect would (the default), or stays silent and sends nothing,
    /// as an instrument with nothing to play does. Applies from the next activation,
    /// unload or rewire.
    pub fn set_through_when_empty(&mut self, through: bool) {
        self.through_when_empty = through;
    }

    /// Whether an empty slot may pass its input through: not when set silent, nor with an
    /// output policy, whose host passes nothing it didn't run through the policy.
    fn may_pass_through(&self) -> bool {
        self.through_when_empty && self.policy.is_none()
    }

    /// Changes how latency is reported, from the next activation or swap.
    pub fn set_latency_mode(&mut self, mode: LatencyMode) {
        self.config.latency = mode;
    }

    /// The hosted plugin, if any.
    pub fn plugin(&self) -> Option<&LoadedPlugin> {
        self.current.as_ref().map(|current| &current.plugin)
    }

    /// The hosted plugin, mutably, if any.
    pub fn plugin_mut(&mut self) -> Option<&mut LoadedPlugin> {
        self.current.as_mut().map(|current| &mut current.plugin)
    }

    /// The hosted plugin's version, as its source named it.
    pub fn version(&self) -> Option<&str> {
        self.current
            .as_ref()
            .map(|current| current.version.as_str())
    }

    /// The name of the source the hosted plugin came from.
    pub fn source(&self) -> Option<&str> {
        self.current.as_ref().map(|current| current.source.as_str())
    }

    /// The plugin the slot should host but can't, if any.
    pub fn placeholder(&self) -> Option<&Placeholder> {
        self.placeholder.as_ref()
    }

    /// How the hosted plugin's helper process ended, while it is down.
    pub fn crash(&self) -> Option<&CrashInfo> {
        self.crash.as_ref()
    }

    /// Adds an entry to the diagnostics log. Allocates; main thread.
    pub fn log(&mut self, level: Level, message: impl Into<String>) {
        self.log.push(level, message);
    }

    /// Whether the host has activated the slot (a graph is running).
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// The latency the host reports for the slot (as of the last activation or commit).
    pub fn reported_latency(&self) -> u32 {
        self.active
            .as_ref()
            .map_or_else(|| self.expected_latency(), |a| a.reported_latency)
    }

    fn expected_latency(&self) -> u32 {
        match self.config.latency {
            LatencyMode::Exact | LatencyMode::ExactWhenStopped => 0,
            LatencyMode::Fixed { samples } => samples,
        }
    }

    /// The identity the host's state should record: the plugin, or the placeholder.
    pub fn identity(&self) -> Option<(&PluginDescription, &str)> {
        match (&self.current, &self.placeholder) {
            (Some(current), _) => Some((current.plugin.description(), current.version.as_str())),
            (None, Some(placeholder)) => {
                Some((&placeholder.description, placeholder.version.as_str()))
            }
            (None, None) => None,
        }
    }

    /// The hosted plugin's state for the host's own state: read from the plugin, else the
    /// last read (it crashed), else the placeholder's.
    pub fn plugin_state(&mut self) -> Vec<u8> {
        if let Some(current) = &self.current
            && self.crash.is_none()
        {
            match current.plugin.save_state() {
                Ok(bytes) => {
                    self.last_state = Some(bytes.clone());
                    self.last_state_at = Some(Instant::now());
                    return bytes;
                }
                Err(error) => self
                    .log
                    .push(Level::Warning, format!("couldn't save its state: {error}")),
            }
        }
        if self.current.is_some() {
            return self.last_state.clone().unwrap_or_default();
        }
        self.placeholder
            .as_ref()
            .map(|p| p.state.clone())
            .unwrap_or_default()
    }

    /// The plugin's buses, main first, once known.
    pub fn plugin_buses(&self) -> Option<(&[PortShape], &[PortShape])> {
        let current = self.current.as_ref()?;
        Some((&current.inputs, &current.outputs))
    }

    /// Whether the hosted plugin's main input or output has another layout than the
    /// slot's (it refused the slot's), so the routing converts between them. Extra buses
    /// aren't counted: a plugin with fewer sidechains than the rack isn't adapted.
    pub fn adapted(&self) -> bool {
        let Some(current) = self.current.as_ref() else {
            return false;
        };
        let differs = |slot: &[PortShape], plugin: &[PortShape]| {
            slot.first()
                .zip(plugin.first())
                .is_some_and(|(slot, plugin)| slot != plugin)
        };
        differs(&self.config.inputs, &current.inputs)
            || differs(&self.config.outputs, &current.outputs)
    }

    /// Whether events (notes, MIDI) come out of the slot: its plugin's, when it says it
    /// sends them (a MIDI effect or an arpeggiator does; its note ports after a rescan,
    /// else its scan's), or its input's while it passes that through (nothing hosted,
    /// nothing missing, and [`set_through_when_empty`](Self::set_through_when_empty) on
    /// with no output policy).
    pub fn sends_events(&self) -> bool {
        let passes_through = match &self.active {
            Some(active) => !active.through.is_empty(),
            // As the next activation will.
            None => self.current.is_none() && self.placeholder.is_none() && self.may_pass_through(),
        };
        passes_through || self.current.as_ref().is_some_and(Current::sends_notes)
    }

    /// Whether notes and MIDI reach the hosted plugin: its note inputs after a rescan,
    /// else its scan's (a plugin that says nothing is taken to).
    pub fn takes_notes(&self) -> bool {
        self.current.as_ref().is_some_and(Current::takes_notes)
    }

    /// Offline or realtime rendering, from now on: for the plugin loaded now and every one
    /// the slot loads after it (a swap, a new build, a reload after a crash). Offline, an
    /// out-of-process plugin's blocks are waited for instead of dropped when late. A
    /// plugin that refuses the mode is logged and keeps rendering as it did.
    pub fn set_offline(&mut self, offline: bool) {
        if self.offline == offline {
            return;
        }
        self.offline = offline;
        if let Some(current) = &mut self.current
            && let Err(error) = current.plugin.set_offline(offline)
        {
            log::warn!(
                "slot: {} keeps its render mode: {error}",
                current.plugin.description().name
            );
        }
    }

    /// Keeps a plugin that couldn't be loaded, with its state.
    pub fn set_placeholder(&mut self, placeholder: Option<Placeholder>) {
        self.placeholder = placeholder;
    }

    fn failed(&mut self, error: SlotError) -> SlotError {
        self.log.push(Level::Error, error.to_string());
        error
    }

    /// Sets the current plugin aside until `node`, its node in the graph, has left the
    /// audio thread (see [`Retiring`]); the next poll drops it otherwise. Its editor closes
    /// now: the plugin only fades out, and a window left open would show it over its
    /// replacement until then. A chain down to be wired again still has its node leaving.
    fn retire_current(&mut self, node: Option<NodeId>) {
        let node = node.or(self.rewiring.take());
        if let Some(old) = self.current.take() {
            let mut plugin = old.plugin;
            plugin.close_editor();
            self.retiring.push(Retiring {
                _plugin: plugin,
                node,
            });
        }
    }

    /// Unloads the plugin (fading out while active).
    pub fn unload(&mut self) {
        if let Some(mut active) = self.active.take() {
            if let Some(chain) = active.chain.take() {
                self.release(&mut active, chain);
            }
            if active.through.is_empty() && self.may_pass_through() {
                active.pass_through(&self.config.inputs, &self.config.outputs);
            }
            let latency = active.graph.commit();
            self.check_latency(&mut active, latency);
            self.active = Some(active);
        }
        self.retire_current(None);
        self.placeholder = None;
    }

    /// Activates `current` and builds its chain next to the running one, then commits.
    fn swap_in(&mut self, active: &mut Active, current: &mut Current) -> Result<(), FailedChain> {
        let node = current
            .plugin
            .activate(active.sample_rate, active.max_block)
            .map_err(|error| FailedChain {
                error: error.into(),
                node: None,
            })?;
        let old = active.chain.take();
        match self.build_chain(active, current, node) {
            // The pass-through stops only once the new chain is built: one that couldn't be
            // built leaves the graph as it was, dry signal included.
            Ok(chain) => {
                active.stop_passing_through();
                active.chain = Some(chain);
            }
            Err(failed) => {
                active.chain = old;
                return Err(failed);
            }
        }
        match old {
            Some(old) => self.release(active, old),
            None => self.retire_current(None),
        }
        let latency = active.graph.commit();
        self.check_latency(active, latency);
        Ok(())
    }

    /// The latency to report for a graph latency of `latency`.
    fn to_report(&self, latency: u32) -> u32 {
        match self.config.latency {
            LatencyMode::Fixed { samples } => latency.max(samples),
            LatencyMode::Exact | LatencyMode::ExactWhenStopped => latency,
        }
    }

    /// Asks (once per value) for the restart a new latency needs.
    fn check_latency(&mut self, active: &mut Active, latency: u32) {
        let wanted = self.to_report(latency);
        if wanted == active.reported_latency || active.announced == Some(wanted) {
            return;
        }
        active.announced = Some(wanted);
        self.log.push(
            Level::Info,
            format!(
                "latency {wanted} samples (reported {}): asking the host to restart",
                active.reported_latency
            ),
        );
        self.pending.push(SlotEvent::LatencyChanged(wanted));
    }

    /// Builds the graph around the plugin for the host's activation: the processor for
    /// the audio thread and the latency to report.
    pub fn activate(&mut self, sample_rate: f64, max_block: u32) -> (GraphProcessor, u32) {
        let fade = (self.config.crossfade.as_secs_f64() * sample_rate).round() as usize;
        let (graph, processor) = Graph::new(
            GraphConfig::new(sample_rate, max_block as usize)
                .with_channels(self.config.input_channels(), self.config.output_channels())
                .with_commit_fade(fade)
                .with_bypass_fade(fade),
        );
        let mut active = Active {
            graph,
            sample_rate,
            max_block,
            chain: None,
            reported_latency: 0,
            announced: None,
            through: Vec::new(),
            through_mix: None,
        };
        if let Some(mut current) = self.current.take() {
            match current.plugin.activate(sample_rate, max_block) {
                Ok(node) => match self.build_chain(&mut active, &mut current, node) {
                    Ok(chain) => active.chain = Some(chain),
                    Err(FailedChain { error, .. }) => {
                        self.log.push(
                            Level::Error,
                            format!("couldn't wire {}: {error}", current.plugin.name()),
                        );
                    }
                },
                Err(error) => {
                    self.log.push(
                        Level::Error,
                        format!("couldn't activate {}: {error}", current.plugin.name()),
                    );
                }
            }
            self.current = Some(current);
        }
        if active.chain.is_none() && self.placeholder.is_none() && self.may_pass_through() {
            active.pass_through(&self.config.inputs, &self.config.outputs);
        }
        let latency = active.graph.commit();
        active.reported_latency = self.to_report(latency);
        let reported = active.reported_latency;
        self.active = Some(active);
        (processor, reported)
    }

    /// After the host deactivated (and dropped the processor, with the plugin's node).
    pub fn deactivate(&mut self) {
        self.active = None;
        self.rewiring = None;
        self.bypass_ring = None;
        self.tailing.clear();
        self.retiring.clear();
    }

    /// Main-thread work: the plugin's requests, the graph's housekeeping, old plugins
    /// dropped once faded out, latency changes. Call it from the host's main-thread
    /// callbacks or a timer.
    pub fn poll(&mut self) -> Vec<SlotEvent> {
        let mut events = std::mem::take(&mut self.pending);
        self.take_requests(&mut events, self.active.is_some());
        if let Some(mut active) = self.active.take() {
            active.graph.poll();
            if active.graph.latency_changed() || active.graph.has_uncommitted_changes() {
                let latency = active.graph.commit();
                self.check_latency(&mut active, latency);
            }
            self.active = Some(active);
        }
        self.finish_rewire();
        self.finish_tails();
        self.finish_bypass_ring();
        let graph = self.active.as_ref().map(|active| &active.graph);
        self.retiring.retain(|retiring| {
            matches!((graph, retiring.node), (Some(graph), Some(node)) if graph.is_leaving(node))
        });
        events.append(&mut self.pending);
        events
    }
}
