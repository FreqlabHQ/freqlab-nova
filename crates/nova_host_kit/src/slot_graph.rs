//! Several [`Slot`]s wired together in any shape: a chain, parallel lanes, or any graph
//! without a loop.
//!
//! Each slot keeps everything it does alone (crossfaded swaps, reloads, crashes, its own
//! latency compensation); its processor runs as one node of an outer graph, which
//! compensates latency between slots on parallel paths and fades rewiring in and out.
//!
//! ```text
//! INPUT ─┬─▶ [slot 1] ─┬─▶ [slot 3] ─▶ OUTPUT
//!        └─▶ [slot 2] ─┘
//! ```
//!
//! [`Routing`] says what goes where, bus by bus; buses of different shapes meet through
//! the default mix between them. Parameter changes for one slot's plugin (a macro) go
//! through [`SlotGraphProcessor::set_param`], which only that slot hears: parameter IDs of
//! different plugins overlap. Parameter events a plugin sends stay in its slot.
//!
//! Slots in a graph report their latency exactly ([`LatencyMode::Exact`]); the graph's
//! own [`LatencyMode`] decides what the host hears.

mod bypassing;
mod held;
mod node;
#[cfg(test)]
mod tests;
pub mod topology;
mod wiring;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use nova_graph::nodes::Delay;
use nova_graph::{EventBuffer, Graph, GraphConfig, GraphError, GraphProcessor, NodeId, Transport};
use nova_plugin_host::PortShape;
use serde::{Deserialize, Serialize};

use crate::slot::{LatencyMode, Slot, SlotEvent};
pub use bypassing::{Bypassing, SlotSwitches};
use node::{Lane, LaneEntry, SlotNode};
pub use topology::{Position, Skipped, SlotFacts, Step, Topology, TopologyError};

/// The most slots a graph holds.
pub const MAX_SLOTS: usize = 16;

/// A slot's place in its graph: never reused while the graph lives, and kept in saved
/// state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SlotId(pub u32);

impl SlotId {
    /// The first slot a graph hands out: the one slot of a host with one, and whose every
    /// mapping saved before there were several is.
    pub const FIRST: SlotId = SlotId(1);

    /// [`SlotId::FIRST`] (a serde default).
    pub fn first() -> Self {
        Self::FIRST
    }
}

impl fmt::Display for SlotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "slot {}", self.0)
    }
}

/// One end of a link: the graph's own input or output, or a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Terminal {
    /// What the host sends the graph (as a link's source only).
    Input,
    /// What the graph sends the host (as a link's destination only).
    Output,
    /// A slot's outputs (as a source) or inputs (as a destination).
    Slot(SlotId),
}

/// A bus of a terminal, main first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BusRef {
    /// Whose bus.
    pub at: Terminal,
    /// Which bus, 0 for the main one.
    pub bus: usize,
}

impl BusRef {
    /// `at`'s main bus.
    pub fn main(at: Terminal) -> Self {
        Self { at, bus: 0 }
    }
}

/// Audio from one bus to another; several links into one bus add up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AudioLink {
    /// An output bus (of a slot, or the graph's input).
    pub from: BusRef,
    /// An input bus (of a slot, or the graph's output).
    pub to: BusRef,
}

/// Events (notes, MIDI) from one terminal to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EventLink {
    /// Where the events come from.
    pub from: Terminal,
    /// Where they go.
    pub to: Terminal,
}

/// Everything that goes where in a graph.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Routing {
    /// Audio links.
    pub audio: Vec<AudioLink>,
    /// Event links.
    pub events: Vec<EventLink>,
}

/// The graph's buses and behaviour.
#[derive(Debug, Clone)]
pub struct SlotGraphConfig {
    /// The graph's input buses (from the host), main first.
    pub inputs: Vec<PortShape>,
    /// The graph's output buses (to the host), main first.
    pub outputs: Vec<PortShape>,
    /// How long rewiring and adding or removing a slot fade over.
    pub crossfade: Duration,
    /// How the graph's latency is reported to the host.
    pub latency: LatencyMode,
}

/// Why a graph didn't take a slot or a routing. What it was playing keeps playing.
#[derive(Debug)]
#[non_exhaustive]
pub enum SlotGraphError {
    /// It holds [`MAX_SLOTS`] already.
    Full,
    /// The slot pads to a fixed latency: in a graph, the graph does that.
    FixedLatency,
    /// The slot is active already (a graph activates its slots itself).
    Active,
    /// The graph is active: its buses change only while the host has it inactive.
    Running,
    /// No slot with this ID.
    UnknownSlot(SlotId),
    /// A slot has this ID already.
    Taken(SlotId),
    /// A link names a bus its terminal doesn't have, or a terminal at the wrong end.
    NoSuchBus(BusRef),
    /// An event link from the graph's output or to its input.
    WrongEnd(Terminal),
    /// The links make a loop.
    Cycle,
    /// The graph refused the wiring.
    Graph(GraphError),
}

impl fmt::Display for SlotGraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => write!(f, "a graph holds at most {MAX_SLOTS} slots"),
            Self::FixedLatency => {
                f.write_str("a slot in a graph reports its latency exactly; the graph pads")
            }
            Self::Active => f.write_str("the slot is active already"),
            Self::Running => f.write_str("the graph's buses change only while it is inactive"),
            Self::UnknownSlot(id) => write!(f, "no {id}"),
            Self::Taken(id) => write!(f, "{id} is taken"),
            Self::NoSuchBus(bus) => write!(f, "no bus {} at {:?}", bus.bus, bus.at),
            Self::WrongEnd(at) => write!(f, "{at:?} can't be that end of a link"),
            Self::Cycle => f.write_str("the links make a loop"),
            Self::Graph(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SlotGraphError {}

impl From<GraphError> for SlotGraphError {
    fn from(error: GraphError) -> Self {
        Self::Graph(error)
    }
}

/// What a graph asks of its host after [`SlotGraph::poll`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum SlotGraphEvent {
    /// One slot's event (its own latency aside: the graph reports latency as a whole).
    Slot {
        /// Whose.
        id: SlotId,
        /// What.
        event: SlotEvent,
    },
    /// Report a new latency: restart (deactivate and activate) to do it.
    LatencyChanged(u32),
    /// A plugin asks to be restarted: a restart of the host does it.
    RestartRequested,
}

/// Where [`SlotGraphProcessor::set_param`] sends a parameter change: one slot's plugin.
/// From [`SlotGraph::param_target`]; a slot removed since hears nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamTarget {
    slot: SlotId,
    lane: usize,
}

impl ParamTarget {
    /// The slot it reaches.
    pub fn slot(&self) -> SlotId {
        self.slot
    }

    /// As one integer, to keep in an atomic (a rack's macro does).
    #[cfg(feature = "rack")]
    pub(crate) const fn to_bits(self) -> u64 {
        ((self.slot.0 as u64) << 32) | self.lane as u64
    }

    /// Back from [`to_bits`](Self::to_bits). Bits that never came from a target name a lane
    /// no graph has, which hears nothing.
    #[cfg(feature = "rack")]
    pub(crate) const fn from_bits(bits: u64) -> Self {
        Self {
            slot: SlotId((bits >> 32) as u32),
            lane: (bits & 0xffff_ffff) as usize,
        }
    }
}

struct Entry {
    slot: Slot,
    /// Its parameter lane, free again once its node has left the audio thread.
    lane: usize,
    node: Option<NodeId>,
}

/// A slot removed while its node still fades out on the audio thread.
struct Leaving {
    _slot: Slot,
    lane: usize,
    node: NodeId,
}

struct Active {
    graph: Graph,
    sample_rate: f64,
    max_block: u32,
    wiring: wiring::Wiring,
    /// The delay up to a fixed latency ([`LatencyMode::Fixed`]) in front of the output.
    pad: Option<(NodeId, u32)>,
    reported: u32,
    announced: Option<u32>,
}

/// Slots wired together (see the module).
pub struct SlotGraph {
    config: SlotGraphConfig,
    slots: BTreeMap<SlotId, Entry>,
    next_id: u32,
    routing: Routing,
    lanes: Arc<[Lane]>,
    leaving: Vec<Leaving>,
    active: Option<Active>,
    pending: Vec<SlotGraphEvent>,
    /// Offline rendering, for every slot (see [`set_offline`](Self::set_offline)).
    offline: bool,
    /// The slot whose poll took longest at the last [`poll`](Self::poll), and how long.
    slowest_poll: Option<(SlotId, std::time::Duration)>,
    /// Slots whose held notes are released again at these times (see `release_cut_off`).
    releases: Vec<(SlotId, std::time::Instant)>,
    /// Each block's time, shared by the out-of-process slots (see [`BUDGET`]).
    #[cfg(any(unix, windows))]
    budget: Arc<nova_plugin_host::BlockBudget>,
}

/// The share of a block's time the graph's out-of-process slots wait for their helpers
/// in all, however many there are (only their waits count: the in-process slots' work,
/// and the host's, leave it alone).
#[cfg(any(unix, windows))]
const BUDGET: f64 = 0.75;

impl fmt::Debug for SlotGraph {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotGraph")
            .field("slots", &self.slots.keys().collect::<Vec<_>>())
            .field("routing", &self.routing)
            .field("active", &self.active.is_some())
            .finish_non_exhaustive()
    }
}

impl SlotGraph {
    /// An empty graph: nothing goes through until a routing says so.
    pub fn new(config: SlotGraphConfig) -> Self {
        Self {
            config,
            slots: BTreeMap::new(),
            next_id: SlotId::FIRST.0,
            routing: Routing::default(),
            lanes: (0..MAX_SLOTS).map(|_| Lane::new()).collect(),
            leaving: Vec::new(),
            active: None,
            pending: Vec::new(),
            offline: false,
            slowest_poll: None,
            releases: Vec::new(),
            #[cfg(any(unix, windows))]
            budget: Arc::new(nova_plugin_host::BlockBudget::new()),
        }
    }

    /// The graph's buses and behaviour.
    pub fn config(&self) -> &SlotGraphConfig {
        &self.config
    }

    /// Adds `slot`, unwired (see [`set_routing`](Self::set_routing)); when the graph is
    /// active, the slot is activated with it.
    ///
    /// # Errors
    ///
    /// [`SlotGraphError::Full`], [`SlotGraphError::FixedLatency`] or
    /// [`SlotGraphError::Active`]; the slot is dropped.
    pub fn insert(&mut self, slot: Slot) -> Result<SlotId, SlotGraphError> {
        let id = SlotId(self.next_id);
        self.insert_as(id, slot)?;
        Ok(id)
    }

    /// [`insert`](Self::insert) as `id`, for slots saved with their IDs; the IDs handed out
    /// later come after it.
    ///
    /// # Errors
    ///
    /// As [`insert`](Self::insert), and [`SlotGraphError::Taken`] when a slot has `id`.
    pub fn insert_as(&mut self, id: SlotId, slot: Slot) -> Result<(), SlotGraphError> {
        if self.slots.contains_key(&id) {
            return Err(SlotGraphError::Taken(id));
        }
        if self.slots.len() >= MAX_SLOTS {
            return Err(SlotGraphError::Full);
        }
        if matches!(slot.config().latency, LatencyMode::Fixed { .. }) {
            return Err(SlotGraphError::FixedLatency);
        }
        if slot.is_active() {
            return Err(SlotGraphError::Active);
        }
        let lane = (0..MAX_SLOTS)
            .find(|lane| !self.lane_taken(*lane))
            .ok_or(SlotGraphError::Full)?;
        self.next_id = self.next_id.max(id.0.saturating_add(1));
        let mut slot = slot;
        slot.set_offline(self.offline);
        #[cfg(any(unix, windows))]
        {
            slot.options_mut().budget = Some(self.budget.clone());
        }
        let mut entry = Entry {
            slot,
            lane,
            node: None,
        };
        if let Some(active) = &mut self.active {
            entry.node = Some(add_node(active, &mut entry, id, &self.lanes));
        }
        self.slots.insert(id, entry);
        Ok(())
    }

    fn lane_taken(&self, lane: usize) -> bool {
        self.slots.values().any(|entry| entry.lane == lane)
            || self.leaving.iter().any(|leaving| leaving.lane == lane)
    }

    /// Takes a slot out, with its links. While active, its output fades out first and the
    /// slot (with its plugin) is dropped once the audio thread is done with it.
    ///
    /// # Errors
    ///
    /// [`SlotGraphError::UnknownSlot`].
    pub fn remove(&mut self, id: SlotId) -> Result<(), SlotGraphError> {
        let entry = self
            .slots
            .remove(&id)
            .ok_or(SlotGraphError::UnknownSlot(id))?;
        let routing = Routing {
            audio: self
                .routing
                .audio
                .iter()
                .filter(|link| {
                    link.from.at != Terminal::Slot(id) && link.to.at != Terminal::Slot(id)
                })
                .copied()
                .collect(),
            events: self
                .routing
                .events
                .iter()
                .filter(|link| link.from != Terminal::Slot(id) && link.to != Terminal::Slot(id))
                .copied()
                .collect(),
        };
        self.release_cut_off(&routing);
        self.routing = routing;
        if let (Some(active), Some(node)) = (&mut self.active, entry.node) {
            // Fades out with its links in the commit that rewires the rest.
            if let Err(error) = active.graph.remove_node(node) {
                log::warn!("slot graph: {id} stays wired: {error}");
            }
            self.leaving.push(Leaving {
                _slot: entry.slot,
                lane: entry.lane,
                node,
            });
        }
        self.rewire();
        Ok(())
    }

    /// The slots, in the order of their IDs.
    pub fn ids(&self) -> impl Iterator<Item = SlotId> + '_ {
        self.slots.keys().copied()
    }

    /// A slot.
    pub fn slot(&self, id: SlotId) -> Option<&Slot> {
        self.slots.get(&id).map(|entry| &entry.slot)
    }

    /// A slot, to load into, bypass, mix and so on.
    pub fn slot_mut(&mut self, id: SlotId) -> Option<&mut Slot> {
        self.slots.get_mut(&id).map(|entry| &mut entry.slot)
    }

    /// Where parameter changes for `id`'s plugin go (see [`SlotGraphProcessor::set_param`]).
    pub fn param_target(&self, id: SlotId) -> Option<ParamTarget> {
        self.slots.get(&id).map(|entry| ParamTarget {
            slot: id,
            lane: entry.lane,
        })
    }

    /// Changes the graph's own buses (inactive only); its slots keep theirs. Links to a
    /// bus that is gone are dropped.
    ///
    /// # Errors
    ///
    /// [`SlotGraphError::Running`] while the host has the graph active.
    pub fn set_buses(
        &mut self,
        inputs: Vec<PortShape>,
        outputs: Vec<PortShape>,
    ) -> Result<(), SlotGraphError> {
        if self.active.is_some() {
            return Err(SlotGraphError::Running);
        }
        self.config.inputs = inputs;
        self.config.outputs = outputs;
        let (inputs, outputs) = (self.config.inputs.len(), self.config.outputs.len());
        let exists = |bus: &BusRef, source: bool| match bus.at {
            Terminal::Input => source && bus.bus < inputs,
            Terminal::Output => !source && bus.bus < outputs,
            Terminal::Slot(_) => true,
        };
        self.routing
            .audio
            .retain(|link| exists(&link.from, true) && exists(&link.to, false));
        Ok(())
    }

    /// How the graph's latency is reported to the host, from the next activation on (a
    /// fixed budget's pad is made at activation).
    pub fn set_latency_mode(&mut self, mode: LatencyMode) {
        self.config.latency = mode;
    }

    /// Offline or realtime rendering, from now on, for every slot and every slot added
    /// later (see [`Slot::set_offline`]).
    pub fn set_offline(&mut self, offline: bool) {
        self.offline = offline;
        for entry in self.slots.values_mut() {
            entry.slot.set_offline(offline);
        }
    }

    /// Releases the notes held by each slot that `routing` cuts off from a source it hears
    /// now: their note-offs would never come. Once more after the rewire has faded in, for
    /// a note that came the old way while the old wiring still played.
    fn release_cut_off(&mut self, routing: &Routing) {
        let before = event_sources(&self.routing);
        let after = event_sources(routing);
        for (id, sources) in &before {
            let kept = after.get(id);
            let lost = sources
                .iter()
                .any(|source| !kept.is_some_and(|kept| kept.contains(source)));
            if lost && let Some(entry) = self.slots.get(id) {
                self.lanes[entry.lane].release_notes(*id);
                let again = std::time::Instant::now() + self.config.crossfade * 2;
                self.releases.retain(|(waiting, _)| waiting != id);
                self.releases.push((*id, again));
            }
        }
    }

    /// The releases due again once their rewire has faded in.
    fn release_again(&mut self) {
        let now = std::time::Instant::now();
        let slots = &self.slots;
        let lanes = &self.lanes;
        self.releases.retain(|(id, at)| {
            if *at > now {
                return true;
            }
            if let Some(entry) = slots.get(id) {
                lanes[entry.lane].release_notes(*id);
            }
            false
        });
    }

    /// The routing.
    pub fn routing(&self) -> &Routing {
        &self.routing
    }

    /// Replaces the routing. Links that stay keep their audio in flight; new ones fade in,
    /// old ones out, and a change that reverses one dips the output.
    ///
    /// # Errors
    ///
    /// [`SlotGraphError::UnknownSlot`], [`SlotGraphError::NoSuchBus`],
    /// [`SlotGraphError::WrongEnd`] or [`SlotGraphError::Cycle`]; the routing is kept.
    pub fn set_routing(&mut self, routing: Routing) -> Result<(), SlotGraphError> {
        wiring::check(&routing, &self.config, |id| {
            self.slots.get(&id).map(|entry| entry.slot.config())
        })?;
        self.release_cut_off(&routing);
        self.routing = routing;
        self.rewire();
        Ok(())
    }

    /// Builds the graph for the host's activation: every slot activated, the processor for
    /// the audio thread and the latency to report.
    pub fn activate(&mut self, sample_rate: f64, max_block: u32) -> (SlotGraphProcessor, u32) {
        self.deactivate();
        let fade = (self.config.crossfade.as_secs_f64() * sample_rate).round() as usize;
        let inputs = channels(&self.config.inputs);
        let outputs = channels(&self.config.outputs);
        let (mut graph, processor) = Graph::new(
            GraphConfig::new(sample_rate, max_block as usize)
                .with_channels(inputs, outputs)
                .with_commit_fade(fade)
                .with_bypass_fade(fade),
        );
        let pad = match self.config.latency {
            LatencyMode::Fixed { samples } => {
                Some((graph.add_node(Delay::new(outputs, samples)), samples))
            }
            LatencyMode::Exact | LatencyMode::ExactWhenStopped => None,
        };
        let mut active = Active {
            graph,
            sample_rate,
            max_block,
            wiring: wiring::Wiring::default(),
            pad,
            reported: 0,
            announced: None,
        };
        if let Some((pad, _)) = pad {
            for channel in 0..outputs {
                if let Err(error) = active.graph.connect(nova_graph::Connection::audio(
                    pad,
                    channel,
                    NodeId::OUTPUT,
                    channel,
                )) {
                    // A fresh node and the graph's own output, channel for channel.
                    log::warn!("slot graph: the latency pad isn't wired: {error}");
                }
            }
        }
        for (id, entry) in &mut self.slots {
            entry.node = Some(add_node(&mut active, entry, *id, &self.lanes));
        }
        self.active = Some(active);
        self.rewire();
        let reported = self.latency();
        if let Some(active) = &mut self.active {
            active.reported = reported;
        }
        (
            SlotGraphProcessor {
                graph: processor,
                lanes: self.lanes.clone(),
                #[cfg(any(unix, windows))]
                budget: (self.budget.clone(), sample_rate),
            },
            reported,
        )
    }

    /// After the host deactivated (and dropped the processor, with the slots' nodes).
    pub fn deactivate(&mut self) {
        self.active = None;
        self.leaving.clear();
        for entry in self.slots.values_mut() {
            entry.slot.deactivate();
            entry.node = None;
        }
        for lane in self.lanes.iter() {
            lane.clear();
        }
    }

    /// Whether the host has activated the graph.
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// The latency reported to the host at the last activation; while inactive, what a
    /// fixed budget promises (0 otherwise).
    pub fn reported_latency(&self) -> u32 {
        match (&self.active, self.config.latency) {
            (Some(active), _) => active.reported,
            (None, LatencyMode::Fixed { samples }) => samples,
            (None, LatencyMode::Exact | LatencyMode::ExactWhenStopped) => 0,
        }
    }

    /// The latency the graph has now (what it would report were the host to restart).
    pub fn latency(&self) -> u32 {
        self.active.as_ref().map_or(0, |active| match active.pad {
            Some((_, pad)) => active.graph.latency().max(pad),
            None => active.graph.latency(),
        })
    }

    /// The slot whose poll took longest at the last [`poll`](Self::poll) (an out-of-process
    /// slot waits for its helper), and how long: for diagnosing a slow main thread.
    pub fn slowest_poll(&self) -> Option<(SlotId, std::time::Duration)> {
        self.slowest_poll
    }

    /// Main-thread work: every slot's, then the graph's (removed slots dropped once faded
    /// out, latency compensation after a slot's latency changed). Call it from the host's
    /// main-thread callbacks or a timer.
    pub fn poll(&mut self) -> Vec<SlotGraphEvent> {
        self.release_again();
        let mut events = std::mem::take(&mut self.pending);
        self.slowest_poll = None;
        for (id, entry) in &mut self.slots {
            let started = std::time::Instant::now();
            let polled = entry.slot.poll();
            let took = started.elapsed();
            if self.slowest_poll.is_none_or(|(_, slowest)| took > slowest) {
                self.slowest_poll = Some((*id, took));
            }
            for event in polled {
                match event {
                    // The graph compensates and reports latency as a whole (below).
                    SlotEvent::LatencyChanged(_) => {}
                    SlotEvent::RestartRequested => {
                        if !events.contains(&SlotGraphEvent::RestartRequested) {
                            events.push(SlotGraphEvent::RestartRequested);
                        }
                    }
                    event => events.push(SlotGraphEvent::Slot { id: *id, event }),
                }
            }
        }
        let Some(active) = &mut self.active else {
            return events;
        };
        active.graph.poll();
        let graph = &active.graph;
        self.leaving
            .retain(|leaving| graph.is_leaving(leaving.node));
        if active.graph.latency_changed() || active.graph.has_uncommitted_changes() {
            self.commit();
        }
        if let Some(active) = &mut self.active {
            let wanted = match active.pad {
                Some((_, pad)) => active.graph.latency().max(pad),
                None => active.graph.latency(),
            };
            if wanted != active.reported && active.announced != Some(wanted) {
                active.announced = Some(wanted);
                events.push(SlotGraphEvent::LatencyChanged(wanted));
            }
        }
        events
    }

    /// Wires the routing into the active graph and commits it.
    fn rewire(&mut self) {
        let Some(active) = &mut self.active else {
            return;
        };
        let nodes: BTreeMap<SlotId, NodeId> = self
            .slots
            .iter()
            .filter_map(|(id, entry)| Some((*id, entry.node?)))
            .collect();
        let configs: BTreeMap<SlotId, _> = self
            .slots
            .iter()
            .map(|(id, entry)| (*id, entry.slot.config().clone()))
            .collect();
        let output = active.pad.map_or(NodeId::OUTPUT, |(pad, _)| pad);
        if let Err(error) = active.wiring.apply(
            &mut active.graph,
            &self.routing,
            &self.config,
            &wiring::Ends {
                nodes: &nodes,
                configs: &configs,
                output,
            },
        ) {
            // `check` let it through: a slot's node without the port a link needs.
            log::warn!("slot graph: a link wasn't made: {error}");
        }
        self.commit();
    }

    /// Commits, keeping a fixed latency's pad at the budget less the graph's own latency.
    fn commit(&mut self) {
        let Some(active) = &mut self.active else {
            return;
        };
        let latency = active.graph.commit();
        if let Some((pad, delay)) = active.pad {
            let through = latency.saturating_sub(delay);
            let budget = match self.config.latency {
                LatencyMode::Fixed { samples } => samples,
                LatencyMode::Exact | LatencyMode::ExactWhenStopped => 0,
            };
            let wanted = budget.saturating_sub(through);
            if wanted != delay {
                let channels = channels(&self.config.outputs);
                match active
                    .graph
                    .replace_node(pad, Box::new(Delay::new(channels, wanted)))
                {
                    Ok(lost) => {
                        // The same channels: every connection is kept.
                        for (connection, error) in lost {
                            log::warn!("slot graph: the pad lost {connection:?}: {error}");
                        }
                        active.pad = Some((pad, wanted));
                        active.graph.commit();
                    }
                    Err(error) => log::warn!("slot graph: the latency pad is unchanged: {error}"),
                }
            }
        }
    }
}

impl SlotFacts for SlotGraph {
    fn buses(&self, id: SlotId) -> Option<(&[PortShape], &[PortShape])> {
        self.slot(id)
            .map(|slot| (&slot.config().inputs[..], &slot.config().outputs[..]))
    }

    fn sends_events(&self, id: SlotId) -> bool {
        self.slot(id).is_some_and(Slot::sends_events)
    }
}

/// Activates `entry`'s slot and adds its node to the graph.
fn add_node(active: &mut Active, entry: &mut Entry, id: SlotId, lanes: &Arc<[Lane]>) -> NodeId {
    let (processor, _) = entry.slot.activate(active.sample_rate, active.max_block);
    let capacity = GraphConfig::new(active.sample_rate, active.max_block as usize);
    let node = SlotNode::new(
        processor,
        id,
        lanes[entry.lane].clone(),
        (capacity.event_capacity, capacity.sysex_capacity),
    );
    active.graph.add_node(node)
}

/// Where each slot's events come from.
fn event_sources(routing: &Routing) -> BTreeMap<SlotId, BTreeSet<Terminal>> {
    let mut sources: BTreeMap<SlotId, BTreeSet<Terminal>> = BTreeMap::new();
    for link in &routing.events {
        if let Terminal::Slot(id) = link.to {
            sources.entry(id).or_default().insert(link.from);
        }
    }
    sources
}

/// The channels of `buses` together.
fn channels(buses: &[PortShape]) -> u32 {
    buses.iter().map(|bus| bus.channels).sum()
}

/// The audio-thread half of a [`SlotGraph`].
pub struct SlotGraphProcessor {
    graph: GraphProcessor,
    lanes: Arc<[Lane]>,
    /// The out-of-process slots' shared time, started each block, and the sample rate.
    #[cfg(any(unix, windows))]
    budget: (Arc<nova_plugin_host::BlockBudget>, f64),
}

impl fmt::Debug for SlotGraphProcessor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotGraphProcessor")
            .field("graph", &self.graph)
            .finish_non_exhaustive()
    }
}

impl SlotGraphProcessor {
    /// Sets a parameter of one slot's plugin at `time` in the next block: only that slot
    /// hears it. Returns false when the slot's queue is full (the change is dropped).
    /// Doesn't allocate, lock or block.
    pub fn set_param(&self, target: ParamTarget, time: u32, param_id: u32, value: f64) -> bool {
        self.lanes.get(target.lane).is_some_and(|lane| {
            lane.push(LaneEntry {
                slot: target.slot.0,
                time,
                param_id,
                value,
            })
        })
    }

    /// Clears every node's state (delay lines, voices), as on a transport jump.
    pub fn reset(&mut self) {
        nova_graph::Node::reset(&mut self.graph);
    }

    /// Processes one block of `frames` frames (at most the activation's `max_block`) from
    /// caller buffers, as [`GraphProcessor::process_block`] does.
    pub fn process_block(
        &mut self,
        frames: usize,
        inputs: &[Vec<f32>],
        outputs: &mut [Vec<f32>],
        events: (&EventBuffer, &mut EventBuffer),
        transport: Option<&Transport>,
    ) {
        #[cfg(any(unix, windows))]
        {
            let (budget, sample_rate) = &self.budget;
            let block = frames as f64 / sample_rate * BUDGET;
            budget.start(std::time::Duration::from_secs_f64(block.max(0.0)));
        }
        self.graph
            .process_block(frames, inputs, outputs, events, transport);
    }
}
