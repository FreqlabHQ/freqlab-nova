//! The main-thread half of a graph: nodes, connections, validation, and building the
//! render sequence the audio thread runs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::config::GraphConfig;
use crate::node::{Node, NodeLayout};
use crate::processor::{Command, Garbage, GraphProcessor, Shared};
use nova_sync::spsc::{Consumer, Producer, channel};

mod connection;
mod error;
mod render;

pub use connection::{Connection, NodeId, Pin, Port};
pub use error::{GraphError, MAX_RESTORED_ID};
use render::{Edge, Endpoint, Retiring};

/// What the graph knows about a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInfo {
    /// The node's [`Node::name`] when it was added.
    pub name: String,
    /// Its channels and event ports, fixed when it was added.
    pub layout: NodeLayout,
    /// Its latency in samples, as the graph compensates it: the latest one the node
    /// reported or [`Graph::set_latency`] set.
    pub latency: u32,
}

struct Entry {
    info: NodeInfo,
    /// The audio side's table slot (none for the graph's input and output).
    slot: Option<usize>,
    bypass: Arc<AtomicBool>,
    /// The latency the node reports on the audio thread after each block, and the last
    /// report the graph took (a [`Graph::set_latency`] stands until the node reports
    /// something new).
    reported_latency: Arc<AtomicU32>,
    taken_latency: u32,
    /// Whether a commit has sent the node to the audio thread. Connections into a node
    /// that a commit adds don't fade in; the connections out of it do.
    committed: bool,
}

/// A graph of audio processors, edited on the main thread.
///
/// [`Graph::new`] returns the graph and its [`GraphProcessor`], which goes to the audio
/// thread. Edits (adding and removing nodes, connecting them, latency changes) are staged
/// here and reach the audio thread together at [`commit`](Graph::commit): the graph is
/// sorted into a render sequence with every buffer and latency-compensation delay
/// allocated, and the sequence is handed over through a lock-free queue. The audio thread
/// swaps it in at the start of its next block and hands the old one back to be freed
/// here; [`poll`](Graph::poll) (also run by every edit) frees it. Bypass is immediate.
///
/// ```
/// use nova_graph::{Connection, Graph, GraphConfig, NodeId, nodes::Gain};
///
/// let (mut graph, mut processor) = Graph::new(GraphConfig::new(48_000.0, 256));
/// let gain = graph.add_node(Gain::new(2, 0.5));
/// graph.connect_audio(NodeId::INPUT, gain).unwrap();
/// graph.connect_audio(gain, NodeId::OUTPUT).unwrap();
/// graph.commit();
///
/// // On the audio thread:
/// let input = vec![vec![1.0_f32; 64]; 2];
/// let mut output = vec![vec![0.0_f32; 64]; 2];
/// let (events_in, mut events_out) = Default::default();
/// processor.process_block(64, &input, &mut output, (&events_in, &mut events_out), None);
/// assert_eq!(output[1][63], 0.5);
/// ```
pub struct Graph {
    config: GraphConfig,
    shared: Arc<Shared>,
    nodes: BTreeMap<NodeId, Entry>,
    connections: BTreeSet<Connection>,
    next_id: u32,
    table_size: usize,
    free_slots: Vec<usize>,
    /// Slots of nodes removed since the last commit; emptied after the next sequence.
    removed: Vec<(usize, NodeId)>,
    /// How many removed nodes of each ID the audio thread hasn't handed back yet (an ID
    /// counts more than once when its node was replaced again before the last one left).
    leaving: BTreeMap<NodeId, usize>,
    commands: Producer<Command>,
    garbage: Consumer<Garbage>,
    /// Commands that didn't fit in the queue yet, in order.
    pending: VecDeque<Command>,
    latency: u32,
    delays: BTreeMap<Connection, u32>,
    dirty: bool,
    /// The connections the last commit sent (to tell which a commit adds and removes).
    committed: BTreeSet<Connection>,
    /// With a commit fade: removed audio connections still fading out.
    fading_out: BTreeSet<Edge>,
    /// With a commit fade: removed nodes still running until their outputs fade out.
    retiring: Vec<Retiring>,
    /// Counts the sequences sent; the audio thread reports the one whose fades finished.
    generation: u64,
    /// A node was removed (with a commit fade) since the last commit, so the fades the
    /// audio thread reports finished don't include it yet.
    unsent_fades: bool,
}

impl fmt::Debug for Graph {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Graph")
            .field("config", &self.config)
            .field("nodes", &self.nodes.len())
            .field("connections", &self.connections.len())
            .field("latency", &self.latency)
            .field("dirty", &self.dirty)
            .field("pending_commands", &self.pending.len())
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl Graph {
    /// A graph with only its input and output, and the processor that runs it.
    pub fn new(config: GraphConfig) -> (Graph, GraphProcessor) {
        let config = GraphConfig {
            max_block: config.max_block.max(1),
            node_capacity: config.node_capacity.max(1),
            queue_capacity: config.queue_capacity.max(4),
            ..config
        };
        let (commands, command_rx) = channel(config.queue_capacity);
        // Each command returns at most one piece of garbage, and the audio side only takes
        // a command when there is room for it, so this size just sets the pace.
        let (garbage_tx, garbage) = channel(config.queue_capacity);
        let layout = NodeLayout {
            audio_inputs: config.inputs,
            audio_outputs: config.outputs,
            event_input: true,
            event_output: true,
        };
        let shared = Arc::new(Shared {
            latency: AtomicU32::new(0),
            settled: AtomicU64::new(0),
            layout,
            sample_rate: config.sample_rate,
            max_block: config.max_block,
        });
        let processor = GraphProcessor::new(
            command_rx,
            garbage_tx,
            shared.clone(),
            config.node_capacity,
            (config.event_capacity, config.sysex_capacity),
        );
        let io = |name: &str, layout| Entry {
            info: NodeInfo {
                name: name.into(),
                layout,
                latency: 0,
            },
            slot: None,
            bypass: Arc::new(AtomicBool::new(false)),
            reported_latency: Arc::new(AtomicU32::new(0)),
            taken_latency: 0,
            committed: true,
        };
        let mut nodes = BTreeMap::new();
        nodes.insert(
            NodeId::INPUT,
            io(
                "input",
                NodeLayout {
                    audio_inputs: 0,
                    audio_outputs: config.inputs,
                    event_input: false,
                    event_output: true,
                },
            ),
        );
        nodes.insert(
            NodeId::OUTPUT,
            io(
                "output",
                NodeLayout {
                    audio_inputs: config.outputs,
                    audio_outputs: 0,
                    event_input: true,
                    event_output: false,
                },
            ),
        );
        let mut graph = Graph {
            config,
            shared,
            nodes,
            connections: BTreeSet::new(),
            next_id: 2,
            table_size: config.node_capacity,
            free_slots: (0..config.node_capacity).rev().collect(),
            removed: Vec::new(),
            leaving: BTreeMap::new(),
            commands,
            garbage,
            pending: VecDeque::new(),
            latency: 0,
            delays: BTreeMap::new(),
            dirty: true,
            committed: BTreeSet::new(),
            fading_out: BTreeSet::new(),
            retiring: Vec::new(),
            generation: 0,
            unsent_fades: false,
        };
        graph.commit();
        (graph, processor)
    }

    /// The configuration the graph was made with (minimums applied).
    pub fn config(&self) -> &GraphConfig {
        &self.config
    }

    /// Adds a node, prepared for the graph's format. It runs once the next
    /// [`commit`](Self::commit) reaches the audio thread.
    pub fn add_node(&mut self, node: impl Node) -> NodeId {
        self.add_boxed(Box::new(node))
    }

    /// As [`add_node`](Self::add_node), for a boxed node.
    ///
    /// # Panics
    ///
    /// When the graph has handed out every node ID: over two billion additions.
    pub fn add_boxed(&mut self, node: Box<dyn Node>) -> NodeId {
        let id = NodeId(self.next_id);
        #[expect(
            clippy::expect_used,
            reason = "restored IDs stay below `MAX_RESTORED_ID`, so this needs over two \
                      billion additions to fail"
        )]
        let next = self.next_id.checked_add(1).expect("node IDs exhausted");
        self.next_id = next;
        self.add_boxed_as(id, node);
        id
    }

    /// Adds `node` under `id`, which no node in the graph has.
    fn add_boxed_as(&mut self, id: NodeId, mut node: Box<dyn Node>) {
        self.drain_queues();
        node.prepare(self.config.sample_rate, self.config.max_block);
        let slot = match self.free_slots.pop() {
            Some(slot) => slot,
            None => {
                let size = (self.table_size * 2).max(8);
                let table: Vec<Option<Box<dyn Node>>> = (0..size).map(|_| None).collect();
                self.send(Command::Grow(table));
                self.free_slots.extend((self.table_size + 1..size).rev());
                let slot = self.table_size;
                self.table_size = size;
                slot
            }
        };
        let info = NodeInfo {
            name: node.name().to_owned(),
            layout: node.layout(),
            latency: node.latency(),
        };
        self.send(Command::Install { slot, node });
        let latency = info.latency;
        self.nodes.insert(
            id,
            Entry {
                info,
                slot: Some(slot),
                bypass: Arc::new(AtomicBool::new(false)),
                reported_latency: Arc::new(AtomicU32::new(latency)),
                taken_latency: latency,
                committed: false,
            },
        );
        self.dirty = true;
    }

    /// Adds a node under a given ID (restoring a saved layout). Later IDs continue after
    /// the largest.
    ///
    /// # Errors
    ///
    /// [`GraphError::ReservedNode`] for the graph's own input and output,
    /// [`GraphError::IdOutOfRange`] above [`MAX_RESTORED_ID`] and
    /// [`GraphError::IdInUse`] for an ID in the graph. The node is dropped.
    pub fn add_boxed_with_id(&mut self, id: NodeId, node: Box<dyn Node>) -> Result<(), GraphError> {
        if id.is_io() {
            return Err(GraphError::ReservedNode);
        }
        if id.0 > MAX_RESTORED_ID {
            return Err(GraphError::IdOutOfRange(id));
        }
        if self.nodes.contains_key(&id) {
            return Err(GraphError::IdInUse(id));
        }
        self.add_boxed_as(id, node);
        self.next_id = self.next_id.max(id.0 + 1);
        Ok(())
    }

    /// Puts another node in a node's place, under the same ID and with its connections
    /// and bypass (those the new node's layout still allows; the rest are returned). The
    /// audio thread switches at the next commit and hands the old node back to be dropped
    /// here. Use it to re-create a hosted plugin that asked for a restart, as another
    /// instance, since one instance can't be active twice. With
    /// [`GraphConfig::with_commit_fade`] the switch is a crossfade.
    ///
    /// # Errors
    ///
    /// [`GraphError::ReservedNode`] for the graph's own input and output and
    /// [`GraphError::UnknownNode`] for an ID not in the graph; the graph is unchanged.
    pub fn replace_node(
        &mut self,
        id: NodeId,
        node: Box<dyn Node>,
    ) -> Result<Vec<(Connection, GraphError)>, GraphError> {
        if id.is_io() {
            return Err(GraphError::ReservedNode);
        }
        if !self.nodes.contains_key(&id) {
            return Err(GraphError::UnknownNode(id));
        }
        let bypassed = self.is_bypassed(id);
        let connections: Vec<Connection> = self
            .connections
            .iter()
            .filter(|c| c.source.node == id || c.destination.node == id)
            .copied()
            .collect();
        self.remove_node(id)?;
        // Not through `add_boxed_with_id`, whose range check would refuse (after the old
        // node is gone) a node added after a restore near `MAX_RESTORED_ID`.
        self.add_boxed_as(id, node);
        self.set_bypassed(id, bypassed);
        Ok(connections
            .into_iter()
            .filter_map(|connection| {
                self.connect(connection)
                    .err()
                    .map(|error| (connection, error))
            })
            .collect())
    }

    /// Removes a node and its connections. The audio thread stops running it at the next
    /// commit (with a [`commit fade`](GraphConfig::with_commit_fade), once its outputs have
    /// faded out), and hands it back to be dropped on the main thread.
    ///
    /// # Errors
    ///
    /// [`GraphError::ReservedNode`] for the graph's own input and output and
    /// [`GraphError::UnknownNode`] for an ID not in the graph.
    pub fn remove_node(&mut self, id: NodeId) -> Result<(), GraphError> {
        self.drain_queues();
        if id.is_io() {
            return Err(GraphError::ReservedNode);
        }
        let entry = self.nodes.remove(&id).ok_or(GraphError::UnknownNode(id))?;
        self.connections
            .retain(|c| c.source.node != id && c.destination.node != id);
        if let Some(slot) = entry.slot {
            *self.leaving.entry(id).or_default() += 1;
            if self.config.commit_fade > 0 {
                self.retire(id, slot, entry);
            } else {
                self.removed.push((slot, id));
            }
        }
        self.dirty = true;
        Ok(())
    }

    /// Whether a node removed (or replaced) under this ID may still run on the audio
    /// thread: from its removal until the audio thread has handed it back, which with a
    /// [`commit fade`](GraphConfig::with_commit_fade) is after its outputs have faded
    /// out. As current as the last [`poll`](Self::poll) or edit. What the node needs off
    /// the audio thread (a hosted plugin's main-thread half) has to live that long,
    /// however long the audio thread takes: it may be paused.
    pub fn is_leaving(&self, id: NodeId) -> bool {
        self.leaving.contains_key(&id)
    }

    /// Removes every node but the graph's input and output, and every connection.
    pub fn clear(&mut self) {
        let ids: Vec<NodeId> = self
            .nodes
            .keys()
            .copied()
            .filter(|id| !id.is_io())
            .collect();
        for id in ids {
            // Can't fail: the node exists and isn't the graph's input or output.
            let _ = self.remove_node(id);
        }
        // Connections straight from the graph's input to its output have no node to
        // take them out.
        self.dirty |= !self.connections.is_empty();
        self.connections.clear();
    }

    /// Whether a node with this ID is in the graph.
    pub fn contains(&self, id: NodeId) -> bool {
        self.nodes.contains_key(&id)
    }

    /// What the graph knows about a node, or `None` if it isn't in the graph.
    pub fn node_info(&self, id: NodeId) -> Option<&NodeInfo> {
        self.nodes.get(&id).map(|entry| &entry.info)
    }

    /// Every node (the graph's input and output included), in ID order.
    pub fn nodes(&self) -> impl Iterator<Item = (NodeId, &NodeInfo)> + '_ {
        self.nodes.iter().map(|(id, entry)| (*id, &entry.info))
    }

    /// Every connection, committed or not, in sorted order.
    pub fn connections(&self) -> impl Iterator<Item = &Connection> + '_ {
        self.connections.iter()
    }

    /// Checks a connection without making it.
    ///
    /// # Errors
    ///
    /// - [`GraphError::UnknownNode`] if either node isn't in the graph.
    /// - [`GraphError::NoSuchChannel`] or [`GraphError::NoEventPort`] if a node lacks the
    ///   channel or event port on that side.
    /// - [`GraphError::KindMismatch`] for audio connected to events.
    /// - [`GraphError::AlreadyConnected`] if the connection exists.
    /// - [`GraphError::Cycle`] if it would close a feedback loop (a node into itself
    ///   included).
    pub fn can_connect(&self, connection: &Connection) -> Result<(), GraphError> {
        let (source, destination) = (connection.source, connection.destination);
        let layout = |node| {
            self.nodes
                .get(&node)
                .map(|entry| entry.info.layout)
                .ok_or(GraphError::UnknownNode(node))
        };
        let from = layout(source.node)?;
        let to = layout(destination.node)?;
        match (source.port, destination.port) {
            (Port::Audio(out), Port::Audio(input)) => {
                if out >= from.audio_outputs {
                    return Err(GraphError::NoSuchChannel {
                        node: source.node,
                        channel: out,
                        input: false,
                    });
                }
                if input >= to.audio_inputs {
                    return Err(GraphError::NoSuchChannel {
                        node: destination.node,
                        channel: input,
                        input: true,
                    });
                }
            }
            (Port::Events, Port::Events) => {
                if !from.event_output {
                    return Err(GraphError::NoEventPort {
                        node: source.node,
                        input: false,
                    });
                }
                if !to.event_input {
                    return Err(GraphError::NoEventPort {
                        node: destination.node,
                        input: true,
                    });
                }
            }
            _ => return Err(GraphError::KindMismatch),
        }
        if self.connections.contains(connection) {
            return Err(GraphError::AlreadyConnected);
        }
        if source.node == destination.node || self.is_an_input_to(destination.node, source.node) {
            return Err(GraphError::Cycle);
        }
        Ok(())
    }

    /// Makes a connection.
    ///
    /// # Errors
    ///
    /// What [`can_connect`](Self::can_connect) refuses.
    pub fn connect(&mut self, connection: Connection) -> Result<(), GraphError> {
        self.drain_queues();
        self.can_connect(&connection)?;
        self.connections.insert(connection);
        self.dirty = true;
        Ok(())
    }

    /// Connects `from`'s output channels to `to`'s input channels one to one, as many as
    /// both have, skipping pairs already connected. Returns how many it connected.
    ///
    /// # Errors
    ///
    /// [`GraphError::UnknownNode`] if either node isn't in the graph, or the first error
    /// [`connect`](Self::connect) returns other than [`GraphError::AlreadyConnected`]
    /// (such as [`GraphError::Cycle`]); channels connected before it stay connected.
    pub fn connect_audio(&mut self, from: NodeId, to: NodeId) -> Result<u32, GraphError> {
        let outputs = self
            .node_info(from)
            .ok_or(GraphError::UnknownNode(from))?
            .layout
            .audio_outputs;
        let inputs = self
            .node_info(to)
            .ok_or(GraphError::UnknownNode(to))?
            .layout
            .audio_inputs;
        let mut made = 0;
        for channel in 0..outputs.min(inputs) {
            match self.connect(Connection::audio(from, channel, to, channel)) {
                Ok(()) => made += 1,
                Err(GraphError::AlreadyConnected) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(made)
    }

    /// Removes a connection at the next commit. Returns whether it existed.
    pub fn disconnect(&mut self, connection: &Connection) -> bool {
        self.drain_queues();
        let removed = self.connections.remove(connection);
        self.dirty |= removed;
        removed
    }

    /// Removes every connection to and from `id`. Returns whether there were any.
    pub fn disconnect_node(&mut self, id: NodeId) -> bool {
        self.drain_queues();
        let before = self.connections.len();
        self.connections
            .retain(|c| c.source.node != id && c.destination.node != id);
        let removed = self.connections.len() != before;
        self.dirty |= removed;
        removed
    }

    /// Whether the connection exists (made, not necessarily committed).
    pub fn is_connected(&self, connection: &Connection) -> bool {
        self.connections.contains(connection)
    }

    /// Whether `source` feeds `destination`, directly or through other nodes.
    pub fn is_an_input_to(&self, source: NodeId, destination: NodeId) -> bool {
        let mut stack = vec![source];
        let mut seen = BTreeSet::new();
        while let Some(node) = stack.pop() {
            for connection in &self.connections {
                if connection.source.node != node {
                    continue;
                }
                let next = connection.destination.node;
                if next == destination {
                    return true;
                }
                if seen.insert(next) {
                    stack.push(next);
                }
            }
        }
        false
    }

    /// Bypasses a node (immediately, no commit needed): input channel `n` reaches output
    /// channel `n` and events pass through, delayed by the node's latency so the graph
    /// stays aligned; outputs past its input count are silent. With
    /// [`GraphConfig::bypass_fade`] the change crossfades over that many frames. Returns
    /// false for an unknown node.
    pub fn set_bypassed(&self, id: NodeId, bypassed: bool) -> bool {
        self.nodes.get(&id).is_some_and(|entry| {
            entry.bypass.store(bypassed, Ordering::Relaxed);
            true
        })
    }

    /// Whether a node is bypassed; false for an unknown node.
    pub fn is_bypassed(&self, id: NodeId) -> bool {
        self.nodes
            .get(&id)
            .is_some_and(|entry| entry.bypass.load(Ordering::Relaxed))
    }

    /// Whether a node reported a latency on the audio thread (its [`Node::latency`] after
    /// a block) that the graph hasn't taken yet: [`commit`](Self::commit) takes them and
    /// rebuilds the compensation. A host can check this from a timer.
    pub fn latency_changed(&self) -> bool {
        self.nodes.values().any(|entry| {
            entry.slot.is_some()
                && entry.reported_latency.load(Ordering::Relaxed) != entry.taken_latency
        })
    }

    fn take_reported_latencies(&mut self) {
        for entry in self.nodes.values_mut() {
            let reported = entry.reported_latency.load(Ordering::Relaxed);
            if entry.slot.is_some() && reported != entry.taken_latency {
                entry.taken_latency = reported;
                if entry.info.latency != reported {
                    entry.info.latency = reported;
                    self.dirty = true;
                }
            }
        }
    }

    /// Records a node's new latency (compensated from the next commit). A latency the
    /// node itself reports later (on the audio thread) replaces it.
    ///
    /// # Errors
    ///
    /// [`GraphError::UnknownNode`] for an ID not in the graph and
    /// [`GraphError::ReservedNode`] for the graph's own input and output.
    pub fn set_latency(&mut self, id: NodeId, samples: u32) -> Result<(), GraphError> {
        self.drain_queues();
        let entry = self.nodes.get_mut(&id).ok_or(GraphError::UnknownNode(id))?;
        if entry.slot.is_none() {
            return Err(GraphError::ReservedNode);
        }
        if entry.info.latency != samples {
            entry.info.latency = samples;
            self.dirty = true;
        }
        Ok(())
    }

    /// Whether there are edits [`commit`](Self::commit) hasn't sent yet.
    pub fn has_uncommitted_changes(&self) -> bool {
        self.dirty
    }

    /// Sends the edited graph to the audio thread: builds the render sequence (order,
    /// buffers, latency compensation) and queues it, then the removals it makes possible.
    /// Latencies nodes reported on the audio thread are taken first. Returns the graph's
    /// latency (input to output) in samples. Without edits since the last commit it sends
    /// nothing. The audio thread carries delay lines over to the new sequence where a
    /// connection's compensation is unchanged, so audio in flight isn't dropped.
    pub fn commit(&mut self) -> u32 {
        self.drain_queues();
        self.take_reported_latencies();
        if self.fades_finished() {
            self.fading_out.clear();
            for retired in std::mem::take(&mut self.retiring) {
                self.removed.push((retired.slot, retired.id));
            }
            self.dirty = true;
        }
        if !self.dirty && self.removed.is_empty() {
            return self.latency;
        }
        let mut dip = false;
        if self.config.commit_fade > 0 {
            for connection in self.committed.difference(&self.connections) {
                if let (Port::Audio(_), Port::Audio(_)) =
                    (connection.source.port, connection.destination.port)
                {
                    self.fading_out.insert(Edge::from(*connection));
                }
            }
            for connection in &self.connections {
                self.fading_out.remove(&Edge::from(*connection));
            }
            if self.order(true).is_none() {
                // A connection fading out runs against one added (a -> b removed, b -> a
                // added, as reordering two nodes does): the old wiring can't run beside
                // the new, so the whole output dips instead.
                self.fading_out.clear();
                dip = true;
            }
        }
        self.generation += 1;
        let (mut sequence, latency, delays) = self.build();
        if dip {
            sequence.dip = Some(1.0 / self.config.commit_fade as f32);
        }
        self.committed.clone_from(&self.connections);
        self.unsent_fades = false;
        for entry in self.nodes.values_mut() {
            entry.committed = true;
        }
        self.send(Command::Sequence(Box::new(sequence)));
        for (slot, id) in std::mem::take(&mut self.removed) {
            self.send(Command::Remove { slot, id });
            self.free_slots.push(slot);
        }
        self.latency = latency;
        self.delays = delays;
        self.shared.latency.store(latency, Ordering::Relaxed);
        self.dirty = false;
        latency
    }

    /// The graph's latency as of the last commit.
    pub fn latency(&self) -> u32 {
        self.latency
    }

    /// The compensation delay the last commit put on a connection, in samples.
    pub fn connection_delay(&self, connection: &Connection) -> Option<u32> {
        self.delays.get(connection).copied()
    }

    /// Whether the audio thread has finished every fade of the last commit while removed
    /// connections or nodes are still waiting for it.
    fn fades_finished(&self) -> bool {
        (!self.fading_out.is_empty() || !self.retiring.is_empty())
            && !self.unsent_fades
            && self.shared.settled.load(Ordering::Acquire) == self.generation
    }

    /// Keeps a removed node running (with a commit fade) until its outputs have faded out:
    /// the connections it had at the last commit fade out from it, and it keeps its inputs.
    fn retire(&mut self, id: NodeId, slot: usize, entry: Entry) {
        let (live, retiring) = (Endpoint::Live(id), Endpoint::Retiring(slot));
        let rename = |endpoint: &mut Endpoint| {
            if *endpoint == live {
                *endpoint = retiring;
            }
        };
        let renamed = |mut edge: Edge| {
            rename(&mut edge.from);
            rename(&mut edge.to);
            edge
        };
        self.fading_out = std::mem::take(&mut self.fading_out)
            .into_iter()
            .map(renamed)
            .collect();
        for other in &mut self.retiring {
            for edge in &mut other.inputs {
                *edge = renamed(*edge);
            }
        }
        let mut inputs = Vec::new();
        for connection in self
            .committed
            .iter()
            .filter(|c| c.source.node == id || c.destination.node == id)
        {
            let edge = renamed(Edge::from(*connection));
            if connection.destination.node == id {
                inputs.push(edge);
            } else if let Port::Audio(_) = connection.source.port {
                self.fading_out.insert(edge);
            }
        }
        self.committed
            .retain(|c| c.source.node != id && c.destination.node != id);
        self.unsent_fades = true;
        self.retiring.push(Retiring {
            slot,
            id,
            entry,
            inputs,
        });
    }

    /// Asks the audio thread to reset every node and delay line (a transport jump).
    pub fn reset(&mut self) {
        self.send(Command::Reset);
    }

    /// Moves queued commands into the audio thread's queue as room allows, and frees what
    /// the audio thread handed back. Every edit does this; call it now and then (from a
    /// timer) so freed memory doesn't wait for the next edit. With a
    /// [`commit fade`](GraphConfig::with_commit_fade) and no uncommitted edits, it also
    /// commits once removed nodes have faded out, so they are dropped.
    pub fn poll(&mut self) {
        self.drain_queues();
        if !self.dirty && self.fades_finished() {
            self.commit();
        }
    }

    fn drain_queues(&mut self) {
        while let Some(garbage) = self.garbage.pop() {
            if let Garbage::Removed(id, _) = &garbage
                && let Some(count) = self.leaving.get_mut(id)
            {
                *count -= 1;
                if *count == 0 {
                    self.leaving.remove(id);
                }
            }
            drop(garbage);
        }
        while let Some(command) = self.pending.pop_front() {
            if let Err(command) = self.commands.push(command) {
                self.pending.push_front(command);
                break;
            }
        }
    }

    /// Commands still waiting on the main thread because the queue was full.
    pub fn pending_commands(&self) -> usize {
        self.pending.len()
    }

    /// Changes the format while audio is stopped (`processor` is in the caller's hands, so
    /// the audio thread isn't using it): delivers every queued command, prepares every node
    /// for the new format and installs a sequence rebuilt for it.
    ///
    /// # Errors
    ///
    /// [`GraphError::ForeignProcessor`] when `processor` is another graph's; nothing
    /// changes.
    pub fn prepare(
        &mut self,
        processor: &mut GraphProcessor,
        sample_rate: f64,
        max_block: usize,
    ) -> Result<(), GraphError> {
        if !Arc::ptr_eq(&processor.shared, &self.shared) {
            return Err(GraphError::ForeignProcessor);
        }
        self.deliver(processor);
        self.config.sample_rate = sample_rate;
        self.config.max_block = max_block.max(1);
        self.shared = Arc::new(Shared {
            latency: AtomicU32::new(self.latency),
            settled: AtomicU64::new(self.shared.settled.load(Ordering::Acquire)),
            layout: self.shared.layout,
            sample_rate,
            max_block: self.config.max_block,
        });
        processor.shared = self.shared.clone();
        for node in processor.nodes.iter_mut().flatten() {
            node.prepare(sample_rate, self.config.max_block);
        }
        processor.prepare_format();
        // Buffers are sized for the old block: rebuild even without edits.
        self.dirty = true;
        self.commit();
        self.deliver(processor);
        Ok(())
    }

    /// Hands every queued command to a processor the caller holds (audio stopped).
    fn deliver(&mut self, processor: &mut GraphProcessor) {
        loop {
            self.drain_queues();
            processor.apply_commands();
            self.drain_queues();
            if self.pending.is_empty() && processor.commands.is_empty() {
                break;
            }
        }
    }

    fn send(&mut self, command: Command) {
        if self.pending.is_empty() {
            if let Err(command) = self.commands.push(command) {
                self.pending.push_back(command);
            }
        } else {
            self.pending.push_back(command);
            self.drain_queues();
        }
    }
}

#[cfg(test)]
mod tests;
