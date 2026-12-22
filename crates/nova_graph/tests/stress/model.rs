//! The graph's main-thread state as the tests model it: node specs, the topology, and
//! a shadow that edits graph and model in lockstep.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]

use super::*;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Gain,
    Delay,
    Line,
}

/// A node the tests know the exact behaviour of: output channel `o` is `gain` times input
/// channel `o % inputs`, `latency` samples late (silent without inputs), and events pass
/// through with the same delay when the node has both event ports. `nodes::Gain` and
/// `nodes::Delay` are special cases of it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Spec {
    pub(crate) kind: Kind,
    pub(crate) inputs: u32,
    pub(crate) outputs: u32,
    pub(crate) latency: u32,
    pub(crate) gain: f32,
    pub(crate) event_input: bool,
    pub(crate) event_output: bool,
}

pub(crate) const LATENCIES: [u32; 8] = [0, 0, 1, 5, 31, 64, 65, 100];
pub(crate) const GAINS: [f32; 5] = [1.0, -1.0, 0.5, -0.5, 2.0];

impl Spec {
    pub(crate) fn random(rng: &mut Rng) -> Self {
        let channels = rng.range(1, 3);
        match rng.below(3) {
            0 => Spec {
                kind: Kind::Gain,
                inputs: channels,
                outputs: channels,
                latency: 0,
                gain: rng.pick(&GAINS),
                event_input: false,
                event_output: false,
            },
            1 => Spec {
                kind: Kind::Delay,
                inputs: channels,
                outputs: channels,
                latency: rng.pick(&LATENCIES),
                gain: 1.0,
                event_input: true,
                event_output: true,
            },
            _ => Spec {
                kind: Kind::Line,
                inputs: rng.range(0, 3),
                outputs: rng.range(0, 3),
                latency: rng.pick(&LATENCIES),
                gain: rng.pick(&GAINS),
                event_input: rng.chance(60),
                event_output: rng.chance(60),
            },
        }
    }

    pub(crate) fn layout(&self) -> NodeLayout {
        NodeLayout {
            audio_inputs: self.inputs,
            audio_outputs: self.outputs,
            event_input: self.event_input,
            event_output: self.event_output,
        }
    }

    pub(crate) fn node(&self) -> Box<dyn Node> {
        match self.kind {
            Kind::Gain => Box::new(Gain::new(self.inputs, self.gain)),
            Kind::Delay => Box::new(Delay::new(self.inputs, self.latency)),
            Kind::Line => Box::new(Line::new(*self)),
        }
    }
}

pub(crate) const PENDING_EVENTS: usize = 4096;

/// [`Spec`]'s general case as a node.
pub(crate) struct Line {
    pub(crate) spec: Spec,
    pub(crate) rings: Vec<Vec<f32>>,
    pub(crate) position: usize,
    /// Events due at an absolute node clock.
    pub(crate) pending: Vec<(u64, EventKind)>,
    pub(crate) clock: u64,
}

impl Line {
    pub(crate) fn new(spec: Spec) -> Self {
        Self {
            spec,
            rings: Vec::new(),
            position: 0,
            pending: Vec::with_capacity(PENDING_EVENTS),
            clock: 0,
        }
    }
}

impl Node for Line {
    fn layout(&self) -> NodeLayout {
        self.spec.layout()
    }

    fn latency(&self) -> u32 {
        self.spec.latency
    }

    fn name(&self) -> &str {
        "line"
    }

    fn prepare(&mut self, _sample_rate: f64, _max_block: usize) {
        let len = self.spec.latency.max(1) as usize;
        self.rings = vec![vec![0.0; len]; self.spec.inputs as usize];
        self.position = 0;
        self.pending.clear();
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        let parts = context.parts();
        let latency = self.spec.latency as usize;
        let channels = self.rings.len();
        for s in 0..parts.frames {
            let mut delayed = [0.0_f32; 4];
            for ((ring, input), slot) in self.rings.iter_mut().zip(parts.inputs).zip(&mut delayed) {
                *slot = if latency == 0 {
                    input[s]
                } else {
                    std::mem::replace(&mut ring[self.position], input[s])
                };
            }
            if latency > 0 {
                self.position = (self.position + 1) % latency;
            }
            for (o, output) in parts.outputs.iter_mut().enumerate() {
                output[s] = if channels == 0 {
                    0.0
                } else {
                    self.spec.gain * delayed[o % channels]
                };
            }
        }
        if self.spec.event_input && self.spec.event_output {
            for event in parts.events_in {
                // Never past capacity: the audio thread must not allocate. A dropped event
                // shows up as a mismatch against the reference.
                if self.pending.len() < self.pending.capacity() {
                    let due = self.clock + u64::from(event.time) + latency as u64;
                    self.pending.push((due, event.kind));
                }
            }
            let end = self.clock + parts.frames as u64;
            for &(due, kind) in &self.pending {
                if due < end {
                    parts.events_out.push(Event {
                        time: (due - self.clock) as u32,
                        kind,
                    });
                }
            }
            self.pending.retain(|(due, _)| *due >= end);
        }
        self.clock += parts.frames as u64;
    }

    fn reset(&mut self) {
        for ring in &mut self.rings {
            ring.fill(0.0);
        }
        self.pending.clear();
    }
}

/// A node as the model sees it. The bypass flag is shared like the graph's: a node
/// replaced but not yet committed keeps running under its old flag.
#[derive(Clone)]
pub(crate) struct ModelNode {
    pub(crate) spec: Spec,
    /// The latency the graph compensates (differs from the spec after `set_latency`).
    pub(crate) declared: u32,
    /// Changes when the node object does (a replacement), so its state starts afresh.
    pub(crate) generation: u64,
    pub(crate) bypass: Rc<Cell<bool>>,
}

#[derive(Clone)]
pub(crate) struct Topology {
    pub(crate) inputs: u32,
    pub(crate) outputs: u32,
    pub(crate) nodes: BTreeMap<NodeId, ModelNode>,
    pub(crate) connections: BTreeSet<Connection>,
}

impl Topology {
    pub(crate) fn new(inputs: u32, outputs: u32) -> Self {
        Self {
            inputs,
            outputs,
            nodes: BTreeMap::new(),
            connections: BTreeSet::new(),
        }
    }

    pub(crate) fn layout(&self, id: NodeId) -> Option<NodeLayout> {
        match id {
            NodeId::INPUT => Some(NodeLayout {
                audio_inputs: 0,
                audio_outputs: self.inputs,
                event_input: false,
                event_output: true,
            }),
            NodeId::OUTPUT => Some(NodeLayout {
                audio_inputs: self.outputs,
                audio_outputs: 0,
                event_input: true,
                event_output: false,
            }),
            _ => self.nodes.get(&id).map(|node| node.spec.layout()),
        }
    }

    pub(crate) fn declared(&self, id: NodeId) -> u32 {
        self.nodes.get(&id).map_or(0, |node| node.declared)
    }

    /// The input, the nodes in ID order, then the output.
    pub(crate) fn ids(&self) -> Vec<NodeId> {
        let mut ids = vec![NodeId::INPUT];
        ids.extend(self.nodes.keys().copied());
        ids.push(NodeId::OUTPUT);
        ids
    }

    pub(crate) fn incoming(&self, id: NodeId) -> impl Iterator<Item = &Connection> + '_ {
        self.connections
            .iter()
            .filter(move |c| c.destination.node == id)
    }

    /// Whether `from` feeds `to` through one or more connections.
    pub(crate) fn feeds(&self, from: NodeId, to: NodeId) -> bool {
        let mut stack = vec![from];
        let mut seen = BTreeSet::new();
        while let Some(node) = stack.pop() {
            for c in self.connections.iter().filter(|c| c.source.node == node) {
                if c.destination.node == to {
                    return true;
                }
                if seen.insert(c.destination.node) {
                    stack.push(c.destination.node);
                }
            }
        }
        false
    }

    /// Every node after its sources: sorted by the longest chain of connections into it.
    pub(crate) fn order(&self) -> Vec<NodeId> {
        let mut depth: BTreeMap<NodeId, usize> = self.ids().into_iter().map(|id| (id, 0)).collect();
        for _ in 0..depth.len() {
            for c in &self.connections {
                let next = depth[&c.source.node] + 1;
                let to = depth.get_mut(&c.destination.node).unwrap();
                *to = (*to).max(next);
            }
        }
        let mut ids = self.ids();
        ids.sort_by_key(|id| depth[id]);
        ids
    }

    /// The graph's latency and each connection's compensation, by the rule the docs give:
    /// a node's inputs are delayed to line up with the latest of them.
    pub(crate) fn compensation(&self) -> (u32, BTreeMap<Connection, u32>) {
        let mut arrival = BTreeMap::new();
        let mut ready = BTreeMap::new();
        for id in self.order() {
            let at = self
                .incoming(id)
                .map(|c| ready[&c.source.node])
                .max()
                .unwrap_or(0);
            arrival.insert(id, at);
            ready.insert(id, at + self.declared(id));
        }
        let delays = self
            .connections
            .iter()
            .map(|c| (*c, arrival[&c.destination.node] - ready[&c.source.node]))
            .collect();
        (arrival[&NodeId::OUTPUT], delays)
    }

    /// The output and every node that feeds it, each with its incoming connections.
    pub(crate) fn output_cone(&self) -> BTreeMap<NodeId, Vec<Connection>> {
        self.ids()
            .into_iter()
            .filter(|id| *id == NodeId::OUTPUT || self.feeds(*id, NodeId::OUTPUT))
            .map(|id| (id, self.incoming(id).copied().collect()))
            .collect()
    }
}

/// Everything wrong with a connection; the graph must refuse it (with one of these) exactly
/// when this isn't empty.
pub(crate) fn violations(topology: &Topology, c: &Connection) -> Vec<GraphError> {
    let (source, destination) = (c.source.node, c.destination.node);
    let mut found = Vec::new();
    let from = topology.layout(source);
    let to = topology.layout(destination);
    if from.is_none() {
        found.push(GraphError::UnknownNode(source));
    }
    if to.is_none() {
        found.push(GraphError::UnknownNode(destination));
    }
    let (Some(from), Some(to)) = (from, to) else {
        return found;
    };
    match (c.source.port, c.destination.port) {
        (Port::Audio(out), Port::Audio(input)) => {
            if out >= from.audio_outputs {
                found.push(GraphError::NoSuchChannel {
                    node: source,
                    channel: out,
                    input: false,
                });
            }
            if input >= to.audio_inputs {
                found.push(GraphError::NoSuchChannel {
                    node: destination,
                    channel: input,
                    input: true,
                });
            }
        }
        (Port::Events, Port::Events) => {
            if !from.event_output {
                found.push(GraphError::NoEventPort {
                    node: source,
                    input: false,
                });
            }
            if !to.event_input {
                found.push(GraphError::NoEventPort {
                    node: destination,
                    input: true,
                });
            }
        }
        _ => found.push(GraphError::KindMismatch),
    }
    if topology.connections.contains(c) {
        found.push(GraphError::AlreadyConnected);
    }
    if source == destination || topology.feeds(destination, source) {
        found.push(GraphError::Cycle);
    }
    found
}

/// A graph and the model of its staged (uncommitted) state, edited in lockstep: every
/// edit's result is checked against what the model predicts.
pub(crate) struct Shadow {
    pub(crate) graph: Graph,
    pub(crate) staged: Topology,
    pub(crate) next_id: u32,
    pub(crate) generation: u64,
}

impl Shadow {
    pub(crate) fn new(config: GraphConfig) -> (Self, GraphProcessor) {
        let (graph, processor) = Graph::new(config);
        let shadow = Self {
            graph,
            staged: Topology::new(config.inputs, config.outputs),
            next_id: 2,
            generation: 0,
        };
        (shadow, processor)
    }

    pub(crate) fn model_node(&mut self, spec: Spec, bypassed: bool) -> ModelNode {
        self.generation += 1;
        ModelNode {
            spec,
            declared: spec.latency,
            generation: self.generation,
            bypass: Rc::new(Cell::new(bypassed)),
        }
    }

    pub(crate) fn node_ids(&self) -> Vec<NodeId> {
        self.staged.nodes.keys().copied().collect()
    }

    pub(crate) fn add(&mut self, spec: Spec) -> NodeId {
        let id = self.graph.add_boxed(spec.node());
        assert_eq!(id.get(), self.next_id, "IDs are handed out in order");
        self.next_id += 1;
        let node = self.model_node(spec, false);
        self.staged.nodes.insert(id, node);
        id
    }

    pub(crate) fn add_with_id(&mut self, id: NodeId, spec: Spec) -> Result<(), GraphError> {
        let expected = if id.get() <= NodeId::OUTPUT.get() {
            Err(GraphError::ReservedNode)
        } else if id.get() > MAX_RESTORED_ID {
            Err(GraphError::IdOutOfRange(id))
        } else if self.staged.nodes.contains_key(&id) {
            Err(GraphError::IdInUse(id))
        } else {
            Ok(())
        };
        let result = self.graph.add_boxed_with_id(id, spec.node());
        assert_eq!(result, expected, "adding under {id}");
        if result.is_ok() {
            let node = self.model_node(spec, false);
            self.staged.nodes.insert(id, node);
            self.next_id = self.next_id.max(id.get() + 1);
        }
        result
    }

    pub(crate) fn expect_editable(&self, id: NodeId) -> Result<(), GraphError> {
        if id == NodeId::INPUT || id == NodeId::OUTPUT {
            Err(GraphError::ReservedNode)
        } else if !self.staged.nodes.contains_key(&id) {
            Err(GraphError::UnknownNode(id))
        } else {
            Ok(())
        }
    }

    pub(crate) fn remove(&mut self, id: NodeId) -> Result<(), GraphError> {
        let expected = self.expect_editable(id);
        let result = self.graph.remove_node(id);
        assert_eq!(result, expected, "removing {id}");
        if result.is_ok() {
            self.staged.nodes.remove(&id);
            self.staged
                .connections
                .retain(|c| c.source.node != id && c.destination.node != id);
        }
        result
    }

    pub(crate) fn replace(&mut self, id: NodeId, spec: Spec) -> Result<(), GraphError> {
        let expected = self.expect_editable(id);
        let refused = match self.graph.replace_node(id, spec.node()) {
            Err(error) => {
                assert_eq!(Err(error), expected, "replacing {id}");
                return Err(error);
            }
            Ok(refused) => refused,
        };
        assert_eq!(expected, Ok(()), "replacing {id}");
        let bypassed = self.staged.nodes.remove(&id).unwrap().bypass.get();
        let touching: Vec<Connection> = self
            .staged
            .connections
            .iter()
            .filter(|c| c.source.node == id || c.destination.node == id)
            .copied()
            .collect();
        self.staged
            .connections
            .retain(|c| c.source.node != id && c.destination.node != id);
        let node = self.model_node(spec, bypassed);
        self.staged.nodes.insert(id, node);
        let mut expected_refused = Vec::new();
        for c in touching {
            let wrong = violations(&self.staged, &c);
            if wrong.is_empty() {
                self.staged.connections.insert(c);
            } else {
                expected_refused.push((c, wrong));
            }
        }
        assert_eq!(
            refused.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
            expected_refused.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
            "connections the replacement can't keep"
        );
        for ((_, error), (_, wrong)) in refused.iter().zip(&expected_refused) {
            assert!(wrong.contains(error), "{error:?} not among {wrong:?}");
        }
        assert_eq!(self.graph.is_bypassed(id), bypassed, "bypass kept");
        Ok(())
    }

    pub(crate) fn connect(&mut self, c: Connection) -> Result<(), GraphError> {
        let wrong = violations(&self.staged, &c);
        let checked = self.graph.can_connect(&c);
        let result = self.graph.connect(c);
        assert_eq!(checked, result, "can_connect agrees with connect");
        match result {
            Ok(()) => {
                assert!(wrong.is_empty(), "{c:?} accepted despite {wrong:?}");
                self.staged.connections.insert(c);
            }
            Err(error) => assert!(
                wrong.contains(&error),
                "{c:?} refused with {error:?}, expected one of {wrong:?}"
            ),
        }
        result
    }

    pub(crate) fn connect_audio(&mut self, from: NodeId, to: NodeId) -> Result<u32, GraphError> {
        let result = self.graph.connect_audio(from, to);
        let (Some(source), Some(destination)) = (self.staged.layout(from), self.staged.layout(to))
        else {
            let unknown = [from, to]
                .into_iter()
                .filter(|id| self.staged.layout(*id).is_none())
                .map(GraphError::UnknownNode)
                .collect::<Vec<_>>();
            let error = result.expect_err("an unknown node is refused");
            assert!(unknown.contains(&error), "{error:?} not among {unknown:?}");
            return Err(error);
        };
        let mut made = 0;
        for channel in 0..source.audio_outputs.min(destination.audio_inputs) {
            let c = Connection::audio(from, channel, to, channel);
            if self.staged.connections.contains(&c) {
                continue;
            }
            let wrong = violations(&self.staged, &c);
            if !wrong.is_empty() {
                let error = result.expect_err("a connection the model refuses");
                assert!(wrong.contains(&error), "{error:?} not among {wrong:?}");
                return Err(error);
            }
            self.staged.connections.insert(c);
            made += 1;
        }
        assert_eq!(result, Ok(made), "connect_audio({from}, {to})");
        result
    }

    pub(crate) fn disconnect(&mut self, c: &Connection) -> bool {
        let expected = self.staged.connections.remove(c);
        assert_eq!(self.graph.disconnect(c), expected, "disconnecting {c:?}");
        expected
    }

    pub(crate) fn disconnect_node(&mut self, id: NodeId) -> bool {
        let before = self.staged.connections.len();
        self.staged
            .connections
            .retain(|c| c.source.node != id && c.destination.node != id);
        let expected = self.staged.connections.len() != before;
        assert_eq!(
            self.graph.disconnect_node(id),
            expected,
            "disconnecting {id}"
        );
        expected
    }

    pub(crate) fn set_bypassed(&mut self, id: NodeId, bypassed: bool) -> bool {
        let known =
            id == NodeId::INPUT || id == NodeId::OUTPUT || self.staged.nodes.contains_key(&id);
        assert_eq!(
            self.graph.set_bypassed(id, bypassed),
            known,
            "bypassing {id}"
        );
        if let Some(node) = self.staged.nodes.get(&id) {
            node.bypass.set(bypassed);
        }
        known
    }

    pub(crate) fn set_latency(&mut self, id: NodeId, samples: u32) -> Result<(), GraphError> {
        let expected = self.expect_editable(id);
        let result = self.graph.set_latency(id, samples);
        assert_eq!(result, expected, "setting {id}'s latency");
        if let Some(node) = self.staged.nodes.get_mut(&id) {
            node.declared = samples;
        }
        result
    }

    pub(crate) fn clear(&mut self) {
        self.graph.clear();
        self.staged.nodes.clear();
        self.staged.connections.clear();
    }

    /// Commits, checking the latency and every connection's compensation.
    pub(crate) fn commit(&mut self) -> u32 {
        let latency = self.graph.commit();
        let (expected, delays) = self.staged.compensation();
        assert_eq!(latency, expected, "graph latency");
        for (c, delay) in delays {
            assert_eq!(self.graph.connection_delay(&c), Some(delay), "{c:?}");
        }
        latency
    }

    /// The graph's nodes, connections and bypass flags are the model's.
    pub(crate) fn check(&self) {
        let ids: Vec<NodeId> = self.graph.nodes().map(|(id, _)| id).collect();
        let mut expected = vec![NodeId::INPUT, NodeId::OUTPUT];
        expected.extend(self.staged.nodes.keys());
        assert_eq!(ids, expected, "nodes");
        let connections: Vec<Connection> = self.graph.connections().copied().collect();
        let expected: Vec<Connection> = self.staged.connections.iter().copied().collect();
        assert_eq!(connections, expected, "connections");
        for (id, node) in &self.staged.nodes {
            let info = self.graph.node_info(*id).unwrap();
            assert_eq!(info.layout, node.spec.layout());
            assert_eq!(info.latency, node.declared);
            assert_eq!(self.graph.is_bypassed(*id), node.bypass.get());
        }
    }
}

/// One connection, mostly from an earlier node to a later one (in ID order, the input
/// first and the output last) so paths reach the output; `backwards` allows any pair.
pub(crate) fn random_connection(rng: &mut Rng, topology: &Topology, backwards: bool) -> Connection {
    let ids = topology.ids();
    let (source, destination) = if backwards {
        (rng.pick(&ids), rng.pick(&ids))
    } else {
        let from = rng.below(ids.len() - 1);
        let to = from + 1 + rng.below(ids.len() - 1 - from);
        (ids[from], ids[to])
    };
    connection_between(rng, topology, source, destination)
}

/// A connection from `source` to `destination` on ports they have (where they have any).
pub(crate) fn connection_between(
    rng: &mut Rng,
    topology: &Topology,
    source: NodeId,
    destination: NodeId,
) -> Connection {
    let from = topology.layout(source).unwrap();
    let to = topology.layout(destination).unwrap();
    if from.event_output && to.event_input && rng.chance(30) {
        Connection::events(source, destination)
    } else {
        Connection::audio(
            source,
            rng.below(from.audio_outputs as usize) as u32,
            destination,
            rng.below(to.audio_inputs as usize) as u32,
        )
    }
}

pub(crate) fn random_config(rng: &mut Rng) -> GraphConfig {
    let max_block = rng.pick(&[16, 64]);
    let (inputs, outputs) = (rng.range(1, 3), rng.range(1, 3));
    GraphConfig::new(48_000.0, max_block)
        .with_channels(inputs, outputs)
        // Small, so adding nodes grows the audio side's table now and then.
        .with_node_capacity(4)
}

/// A random graph of up to six nodes, its connections mostly running forwards.
pub(crate) fn random_graph(rng: &mut Rng, config: GraphConfig) -> (Shadow, GraphProcessor) {
    let (mut shadow, processor) = Shadow::new(config);
    for _ in 0..rng.range(1, 6) {
        shadow.add(Spec::random(rng));
    }
    for _ in 0..rng.range(4, 18) {
        let backwards = rng.chance(10);
        let c = random_connection(rng, &shadow.staged, backwards);
        let _ = shadow.connect(c);
    }
    (shadow, processor)
}
