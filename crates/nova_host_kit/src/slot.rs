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
mod chain;
mod config;
mod error;
mod report;
mod routing;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nova_graph::{Connection, Graph, GraphConfig, GraphProcessor, NodeId};
use nova_plugin_host::{CrashInfo, HostRequest, PluginDescription, PortShape};

use crate::copies::BundleCopy;
use crate::diagnostics::{EventLog, Level, LoadMeter, Timings, millis};
use crate::hooks::{GateDecision, GateRequest, LoadGate, OutputPolicy};
use crate::matrix::{ChannelMatrix, MatrixHandle, MatrixNode};
use crate::plugin::{Isolation, LoadOptions, LoadedPlugin};
use crate::rematch::MappingHint;
use crate::source::Resolved;

pub use builds::{LastGood, StateOutcome};
pub use config::{LatencyMode, SlotConfig};
pub use error::{SlotError, StartError};

use config::{bus_list, channels, counts};

/// What the slot asks of its host after [`Slot::poll`] or a load.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum SlotEvent {
    /// Report a new latency: restart (deactivate and activate) to do it.
    LatencyChanged(u32),
    /// The hosted plugin's parameters changed (another plugin, a new build, a rescan):
    /// rebind macros and rename them.
    ParamsChanged,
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
}

impl Chain {
    fn plugin(&self) -> NodeId {
        self.nodes[0]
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
    /// differ, and notes go straight through; not with an output policy, whose host
    /// passes nothing it didn't run through the policy.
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
    /// Events from loads, handed out by the next poll.
    pending: Vec<SlotEvent>,
    /// Bundles loaded in process before (see `load`).
    loaded_paths: std::collections::HashSet<std::path::PathBuf>,
    /// The user's matrices; `None` uses the default mix for the plugin's buses.
    input_matrix: Option<ChannelMatrix>,
    output_matrix: Option<ChannelMatrix>,
    bypassed: bool,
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
            pending: Vec::new(),
            loaded_paths: std::collections::HashSet::new(),
            input_matrix: None,
            output_matrix: None,
            bypassed: false,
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
            last_good: None,
            previous_state: None,
            state_outcome: StateOutcome::Fresh,
            build_copies: None,
            current_copy: None,
            made_copies: std::collections::HashMap::new(),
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

    /// Bypasses the hosted plugin (channel `n` to `n`, crossfaded by the graph). The dry
    /// signal goes around the plugin and its channel mapping only: the output policy still
    /// runs on it, so bypassing never skips a product's limiter.
    pub fn set_bypassed(&mut self, bypassed: bool) {
        self.bypassed = bypassed;
        self.apply_bypass();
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

    /// Puts the slot in standby or takes it out: the chain is bypassed as by
    /// [`set_bypassed`](Self::set_bypassed), so an effect passes its input through dry and
    /// an instrument (no input) is silent, while the plugin stays loaded for the user to
    /// stay with it.
    pub fn set_standby(&mut self, standby: bool) {
        self.standby = standby;
        self.apply_bypass();
    }

    /// Whether the slot is in standby (see [`set_standby`](Self::set_standby)).
    pub fn is_standby(&self) -> bool {
        self.standby
    }

    fn chain_bypassed(&self) -> bool {
        self.bypassed || self.standby
    }

    fn apply_bypass(&self) {
        let bypassed = self.chain_bypassed();
        if let Some(active) = &self.active
            && let Some(chain) = &active.chain
        {
            for &node in chain
                .nodes
                .iter()
                .filter(|&&node| Some(node) != chain.policy)
            {
                active.graph.set_bypassed(node, bypassed);
            }
        }
    }

    /// Keeps a plugin that couldn't be loaded, with its state.
    pub fn set_placeholder(&mut self, placeholder: Option<Placeholder>) {
        self.placeholder = placeholder;
    }

    /// Loads a plugin and, while active, swaps it in with a crossfade.
    ///
    /// # Errors
    ///
    /// [`SlotError::Refused`] by the load gate, [`SlotError::Load`] when the plugin
    /// couldn't be loaded and [`SlotError::Start`] when it couldn't be activated or wired
    /// into the running graph. The current plugin keeps running, and the error is logged.
    pub fn load(
        &mut self,
        resolved: &Resolved,
        source: &str,
        start: StartState,
    ) -> Result<(), SlotError> {
        let began = Instant::now();
        let description = &resolved.description;
        if let Some(gate) = &self.gate
            && let GateDecision::Refuse(reason) = gate.check(&GateRequest {
                description,
                version: &resolved.version,
                source,
            })
        {
            return Err(self.failed(SlotError::Refused {
                plugin: description.name.clone(),
                reason,
            }));
        }
        let mut carried = None;
        let state = match start {
            StartState::Fresh => None,
            StartState::Bytes(bytes) => Some(bytes).filter(|bytes| !bytes.is_empty()),
            StartState::Carry => {
                let same = self
                    .identity()
                    .is_some_and(|(d, _)| d.identifier() == description.identifier());
                same.then(|| self.plugin_state())
                    .filter(|bytes| !bytes.is_empty())
            }
            StartState::NewBuild { hint } => {
                carried = Some(self.carried(hint));
                None
            }
        };
        // A bundle loaded before in this process is loaded from a fresh copy (a rebuilt
        // library at the same path would come back as the old code); a first load uses
        // the bundle itself, so a plugin that hosts plugins shares this binary's
        // recursion guard with its own copies.
        let mut options = self.options.clone();
        if !self.loaded_paths.contains(&description.path) {
            options.shadow_dir = None;
        }
        let mut plugin = match LoadedPlugin::load(description, &options) {
            Ok(plugin) => plugin,
            Err(error) => {
                let error = SlotError::Load {
                    plugin: description.name.clone(),
                    error,
                };
                if self.current.is_none() {
                    self.placeholder = Some(Placeholder {
                        description: description.clone(),
                        version: resolved.version.clone(),
                        state: state.unwrap_or_default(),
                        reason: error.to_string(),
                    });
                }
                return Err(self.failed(error));
            }
        };
        if plugin.isolation() == Isolation::InProcess {
            self.loaded_paths.insert(description.path.clone());
        }
        if self.offline
            && let Err(error) = plugin.set_offline(true)
        {
            log::warn!("slot: {} renders in real time: {error}", description.name);
        }
        let loaded_at = Instant::now();
        let outcome = match (&carried, &state) {
            (Some(carried), _) => self.start_new_build(&mut plugin, carried),
            (None, Some(bytes)) => match plugin.load_state(bytes) {
                Ok(()) => StateOutcome::Restored,
                Err(error) => {
                    self.log.push(
                        Level::Warning,
                        format!("{} refused the state: {error}", description.name),
                    );
                    StateOutcome::Refused
                }
            },
            (None, None) => StateOutcome::Fresh,
        };
        let state_at = Instant::now();
        let (inputs, outputs) = SlotConfig::buses(
            &description
                .ports
                .as_ref()
                .map(|p| p.audio_inputs.clone())
                .unwrap_or_default(),
            &description
                .ports
                .as_ref()
                .map(|p| p.audio_outputs.clone())
                .unwrap_or_else(|| vec![2]),
        );
        let mut current = Current {
            plugin,
            version: resolved.version.clone(),
            source: source.to_owned(),
            inputs,
            outputs,
            events: true,
            dialects_in: description.ports.as_ref().map_or(0, |p| p.note_dialects_in),
        };
        self.configure_plugin(&mut current);
        let old = self.current.as_ref().map(|old| {
            (
                old.plugin.description().clone(),
                old.version.clone(),
                old.source.clone(),
                old.inputs.clone(),
                old.outputs.clone(),
            )
        });
        let old_crashed = self.crash.is_some();
        if let Some(mut active) = self.active.take() {
            let swapped = self.swap_in(&mut active, &mut current);
            self.active = Some(active);
            if let Err(FailedChain { error, node }) = swapped {
                // Taken out of the graph again, its node may still be on the audio
                // thread: the plugin waits for it as a replaced one does.
                self.retiring.push(Retiring {
                    _plugin: current.plugin,
                    node,
                });
                return Err(self.failed(SlotError::Start {
                    plugin: description.name.clone(),
                    error,
                }));
            }
        } else {
            self.retire_current(None);
        }
        let done = Instant::now();
        self.timings = Timings {
            load_ms: millis(loaded_at - began),
            state_ms: millis(state_at - loaded_at),
            activate_ms: millis(done - state_at),
            total_ms: millis(done - began),
        };
        self.log.push(
            Level::Info,
            format!(
                "loaded {} {} ({}, {:.0} ms)",
                description.name,
                resolved.version,
                match current.plugin.isolation() {
                    Isolation::InProcess => "in process",
                    Isolation::OutOfProcess => "out of process",
                },
                self.timings.total_ms
            ),
        );
        let old_buses = old
            .as_ref()
            .filter(|_| carried.is_some())
            .map(|(.., inputs, outputs)| (inputs.clone(), outputs.clone()));
        let rack = (self.config.inputs.clone(), self.config.outputs.clone());
        self.fit_matrices(
            old_buses.map(|plugin| (rack.clone(), plugin)),
            (&current.inputs, &current.outputs),
        );
        self.current = Some(current);
        self.push_matrices();
        self.placeholder = None;
        self.crash = None;
        self.state_outcome = outcome;
        self.last_state = state;
        let old_copy = self.current_copy.take();
        match (carried, old) {
            (Some(carried), Some((description, version, source, ..))) => {
                if outcome == StateOutcome::Restored {
                    self.last_state = Some(carried.state.clone());
                }
                self.previous_state = Some(carried.state.clone());
                self.retire_build(
                    (description, version, source),
                    old_copy,
                    carried.state,
                    old_crashed,
                );
            }
            _ => {
                // Another plugin, or a state given: no going back across it.
                self.previous_state = None;
                let last_copy = self
                    .last_good
                    .take()
                    .map(|good| good.resolved.description.path);
                self.drop_copy(last_copy);
                self.drop_copy(old_copy);
            }
        }
        self.keep_build();
        Ok(())
    }

    fn failed(&mut self, error: SlotError) -> SlotError {
        self.log.push(Level::Error, error.to_string());
        error
    }

    /// Sets the current plugin aside until `node`, its node in the graph, has left the
    /// audio thread (see [`Retiring`]); the next poll drops it otherwise. Its editor closes
    /// now: the plugin only fades out, and a window left open would show it over its
    /// replacement until then.
    fn retire_current(&mut self, node: Option<NodeId>) {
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
        let mut node = None;
        if let Some(mut active) = self.active.take() {
            if let Some(chain) = active.chain.take() {
                node = Some(chain.plugin());
                active.remove_nodes(chain.nodes);
            }
            if active.through.is_empty() && self.policy.is_none() {
                active.pass_through(&self.config.inputs, &self.config.outputs);
            }
            let latency = active.graph.commit();
            self.check_latency(&mut active, latency);
            self.active = Some(active);
        }
        self.retire_current(node);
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
        let old_node = old.as_ref().map(Chain::plugin);
        if let Some(old) = old {
            active.remove_nodes(old.nodes);
        }
        self.retire_current(old_node);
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
        if active.chain.is_none() && self.placeholder.is_none() && self.policy.is_none() {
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
        self.retiring.clear();
    }

    /// Main-thread work: the plugin's requests, the graph's housekeeping, old plugins
    /// dropped once faded out, latency changes. Call it from the host's main-thread
    /// callbacks or a timer.
    pub fn poll(&mut self) -> Vec<SlotEvent> {
        let mut events = std::mem::take(&mut self.pending);
        let reported = self.active.as_ref().map(|active| active.reported_latency);
        if let Some(current) = self.current.as_mut() {
            for request in current.plugin.poll() {
                match request {
                    HostRequest::Restart | HostRequest::LatencyChanged => {
                        // The running node keeps its old compensation; restarting the host
                        // re-activates the plugin, which then reports the new latency.
                        if let Some(reported) = reported {
                            events.push(SlotEvent::LatencyChanged(reported));
                        }
                    }
                    HostRequest::ParamsRescan(_) => events.push(SlotEvent::ParamsChanged),
                    HostRequest::ParamChanged { id, value } => {
                        events.push(SlotEvent::ParamChanged { id, value })
                    }
                    HostRequest::StateDirty => {
                        events.push(SlotEvent::StateDirty);
                        if self
                            .last_state_at
                            .is_none_or(|at| at.elapsed() >= STATE_REFRESH)
                            && let Ok(bytes) = current.plugin.save_state()
                        {
                            self.last_state = Some(bytes);
                            self.last_state_at = Some(Instant::now());
                        }
                    }
                    HostRequest::TailChanged => events.push(SlotEvent::TailChanged),
                    HostRequest::GuiResize { width, height } => {
                        events.push(SlotEvent::EditorResize { width, height })
                    }
                    HostRequest::GuiResizeHintsChanged => {
                        events.push(SlotEvent::EditorHintsChanged)
                    }
                    HostRequest::GuiClosed { .. } => {
                        current.plugin.editor_closed();
                        events.push(SlotEvent::EditorClosed);
                    }
                    HostRequest::Fault(fault) => self.log.push(Level::Warning, fault.to_string()),
                    HostRequest::Crashed(crash) => {
                        let text = crash.to_string();
                        self.log.push(
                            Level::Error,
                            format!("{} crashed: {text}", current.plugin.name()),
                        );
                        self.crash = Some(crash);
                        events.push(SlotEvent::Crashed(text));
                    }
                    HostRequest::Restarted => {
                        self.crash = None;
                        self.log
                            .push(Level::Info, "the plugin's process was restarted");
                    }
                    _ => {}
                }
            }
        }
        if let Some(mut active) = self.active.take() {
            active.graph.poll();
            if active.graph.latency_changed() || active.graph.has_uncommitted_changes() {
                let latency = active.graph.commit();
                self.check_latency(&mut active, latency);
            }
            self.active = Some(active);
        }
        let graph = self.active.as_ref().map(|active| &active.graph);
        self.retiring.retain(|retiring| {
            matches!((graph, retiring.node), (Some(graph), Some(node)) if graph.is_leaving(node))
        });
        events.append(&mut self.pending);
        events
    }
}
