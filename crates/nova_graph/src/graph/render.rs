//! Compiling the graph for the audio thread: the topological processing order, the render
//! sequence and latency compensation.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;

use super::{Connection, Entry, Graph, NodeId, Port};
use crate::delay::DelayLine;
use crate::event::EventBuffer;
use crate::sequence::{AudioSource, EventSource, RenderSequence, Step, StepKind};

/// A node as the render sequence sees it: one of the graph's, or a removed one that keeps
/// running while its outputs fade out (a [commit fade](crate::GraphConfig::with_commit_fade)),
/// known by its table slot because a replacement may already have its ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Endpoint {
    Live(NodeId),
    Retiring(usize),
}

/// A connection between [`Endpoint`]s: a removed audio connection fading out, or an input
/// of a retiring node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Edge {
    pub(super) from: Endpoint,
    pub(super) from_port: Port,
    pub(super) to: Endpoint,
    pub(super) to_port: Port,
}

impl From<Connection> for Edge {
    fn from(connection: Connection) -> Self {
        Self {
            from: Endpoint::Live(connection.source.node),
            from_port: connection.source.port,
            to: Endpoint::Live(connection.destination.node),
            to_port: connection.destination.port,
        }
    }
}

/// A removed node that keeps running until the connections out of it have faded out.
pub(super) struct Retiring {
    pub(super) slot: usize,
    pub(super) id: NodeId,
    pub(super) entry: Entry,
    /// The connections into it at its removal; they don't fade.
    pub(super) inputs: Vec<Edge>,
}

/// What an edge of the render sequence is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Role {
    /// A connection of the graph, fading in when the commit added it (with a commit fade).
    Connection {
        connection: Connection,
        fades_in: bool,
    },
    FadingOut,
    RetiringInput,
}

impl Graph {
    fn has_endpoint(&self, endpoint: Endpoint) -> bool {
        match endpoint {
            Endpoint::Live(id) => self.nodes.contains_key(&id),
            Endpoint::Retiring(slot) => self.retiring.iter().any(|r| r.slot == slot),
        }
    }

    fn retiring_at(&self, slot: usize) -> Option<&Retiring> {
        self.retiring.iter().find(|r| r.slot == slot)
    }

    /// Every edge the render sequence runs: the graph's connections, the inputs of retiring
    /// nodes and (with `fading_out`) the removed connections still fading out.
    fn edges(&self, fading_out: bool) -> Vec<(Edge, Role)> {
        let fade = self.config.commit_fade > 0;
        let mut edges: Vec<(Edge, Role)> = self
            .connections
            .iter()
            .map(|connection| {
                let fades_in = fade
                    && !self.committed.contains(connection)
                    && self.nodes[&connection.destination.node].committed;
                (
                    Edge::from(*connection),
                    Role::Connection {
                        connection: *connection,
                        fades_in,
                    },
                )
            })
            .collect();
        for retiring in &self.retiring {
            edges.extend(retiring.inputs.iter().map(|e| (*e, Role::RetiringInput)));
        }
        if fading_out {
            edges.extend(self.fading_out.iter().map(|e| (*e, Role::FadingOut)));
        }
        edges.retain(|(edge, _)| self.has_endpoint(edge.from) && self.has_endpoint(edge.to));
        edges
    }

    /// Nodes (retiring ones included) in processing order: every node after all its
    /// sources (Kahn's algorithm, ties by ID so the order is stable). `None` when the
    /// connections fading out make a cycle with the graph's. Only `fading_out` can cause
    /// one: the graph's own connections are checked for cycles when made, and a retiring
    /// node's inputs come from the graph as it was.
    pub(super) fn order(&self, fading_out: bool) -> Option<Vec<Endpoint>> {
        let mut incoming: BTreeMap<Endpoint, usize> = self
            .nodes
            .keys()
            .map(|id| (Endpoint::Live(*id), 0))
            .chain(
                self.retiring
                    .iter()
                    .map(|r| (Endpoint::Retiring(r.slot), 0)),
            )
            .collect();
        let mut edges: BTreeSet<(Endpoint, Endpoint)> = BTreeSet::new();
        for (edge, _) in self.edges(fading_out) {
            if edges.insert((edge.from, edge.to))
                && let Some(count) = incoming.get_mut(&edge.to)
            {
                *count += 1;
            }
        }
        let mut ready: BTreeSet<Endpoint> = incoming
            .iter()
            .filter(|(_, count)| **count == 0)
            .map(|(endpoint, _)| *endpoint)
            .collect();
        let mut order = Vec::with_capacity(incoming.len());
        while let Some(node) = ready.pop_first() {
            order.push(node);
            for (from, to) in &edges {
                if *from != node {
                    continue;
                }
                if let Some(count) = incoming.get_mut(to) {
                    *count -= 1;
                    if *count == 0 {
                        ready.insert(*to);
                    }
                }
            }
        }
        (order.len() == incoming.len()).then_some(order)
    }

    /// The render sequence, the graph latency and each connection's compensation delay.
    ///
    /// Latency compensation: a node's inputs are aligned to the latest of them (its input
    /// latency is the largest output latency among its sources), and each connection is
    /// delayed by the difference. A node's output latency is its input latency plus its
    /// own. The graph's latency is the output node's input latency. Retiring nodes and
    /// connections fading out are aligned as well as they can be without changing the
    /// graph's latency.
    #[expect(
        clippy::expect_used,
        reason = "the order comes from this graph: `commit` keeps it acyclic, and every \
                  retiring endpoint in it has its slot"
    )]
    pub(super) fn build(&self) -> (RenderSequence, u32, BTreeMap<Connection, u32>) {
        // `commit` drops the connections fading out if they would make a cycle; the rest
        // is checked when connected.
        let order = self
            .order(true)
            .expect("commit leaves an acyclic render graph");
        let edges = self.edges(true);
        let index: BTreeMap<Endpoint, usize> =
            order.iter().enumerate().map(|(i, e)| (*e, i)).collect();
        let entry_of = |endpoint: Endpoint| -> &Entry {
            match endpoint {
                Endpoint::Live(id) => &self.nodes[&id],
                Endpoint::Retiring(slot) => &self.retiring_at(slot).expect("ordered").entry,
            }
        };
        let kind_of = |endpoint: Endpoint| match endpoint {
            Endpoint::Live(NodeId::INPUT) => StepKind::Input,
            Endpoint::Live(NodeId::OUTPUT) => StepKind::Output,
            Endpoint::Live(id) => StepKind::Node(
                self.nodes[&id]
                    .slot
                    .expect("every node but the graph's input and output has a slot"),
            ),
            Endpoint::Retiring(slot) => StepKind::Node(slot),
        };
        let node_of = |endpoint: Endpoint| match endpoint {
            Endpoint::Live(id) => id,
            Endpoint::Retiring(slot) => self.retiring_at(slot).expect("ordered").id,
        };
        // No delay line below is longer than this, whatever the nodes report.
        let max_latency = self.config.max_latency;
        let mut input_latency = vec![0_u32; order.len()];
        let mut output_latency = vec![0_u32; order.len()];
        for (position, endpoint) in order.iter().enumerate() {
            // A live node aligns to the graph's connections only, a retiring one to its
            // inputs: connections fading out never change the graph's latency.
            let arrival = edges
                .iter()
                .filter(|(edge, role)| {
                    edge.to == *endpoint
                        && matches!(role, Role::Connection { .. } | Role::RetiringInput)
                })
                .map(|(edge, _)| output_latency[index[&edge.from]])
                .max()
                .unwrap_or(0);
            input_latency[position] = arrival;
            output_latency[position] = arrival
                .saturating_add(entry_of(*endpoint).info.latency)
                .min(max_latency);
        }
        let config = &self.config;
        let block = config.max_block;
        let commit_fade_step = if config.commit_fade > 0 {
            1.0 / config.commit_fade as f32
        } else {
            1.0
        };
        let mut delays = BTreeMap::new();
        let mut steps = Vec::with_capacity(order.len());
        for (position, endpoint) in order.iter().enumerate() {
            let entry = entry_of(*endpoint);
            let layout = entry.info.layout;
            let mut audio_sources: Vec<Vec<AudioSource>> =
                (0..layout.audio_inputs).map(|_| Vec::new()).collect();
            let mut event_sources = Vec::new();
            for (edge, role) in edges.iter().filter(|(edge, _)| edge.to == *endpoint) {
                let from = index[&edge.from];
                let delay = input_latency[position].saturating_sub(output_latency[from]);
                let (gain, target) = match *role {
                    Role::Connection {
                        connection,
                        fades_in,
                    } => {
                        delays.insert(connection, delay);
                        (if fades_in { 0.0 } else { 1.0 }, 1.0)
                    }
                    Role::FadingOut => (1.0, 0.0),
                    Role::RetiringInput => (1.0, 1.0),
                };
                match (edge.from_port, edge.to_port) {
                    (Port::Audio(channel), Port::Audio(to)) => {
                        let Some(sources) = audio_sources.get_mut(to as usize) else {
                            continue;
                        };
                        sources.push(AudioSource {
                            step: from,
                            from: kind_of(edge.from),
                            node: node_of(edge.from),
                            channel: channel as usize,
                            delay: (delay > 0).then(|| DelayLine::new(delay)),
                            gain,
                            target,
                            fade_step: commit_fade_step,
                            adopted: false,
                        })
                    }
                    _ => event_sources.push(EventSource {
                        step: from,
                        from: kind_of(edge.from),
                        node: node_of(edge.from),
                        delay,
                        pending: (delay > 0).then(|| {
                            EventBuffer::with_capacity(config.event_capacity, config.sysex_capacity)
                        }),
                        adopted: false,
                    }),
                }
            }
            let events = |present: bool| {
                if present {
                    EventBuffer::with_capacity(config.event_capacity, config.sysex_capacity)
                } else {
                    EventBuffer::with_capacity(0, 0)
                }
            };
            // The latency the graph compensates for this node, which is also how long its
            // bypass path delays: its own latency, cut short where the total would pass
            // `max_latency`.
            let latency = output_latency[position] - input_latency[position];
            let kind = kind_of(*endpoint);
            let through = layout.audio_inputs.min(layout.audio_outputs);
            let fade = config.bypass_fade > 0 && matches!(kind, StepKind::Node(_));
            steps.push(Step {
                kind,
                node: node_of(*endpoint),
                retiring: matches!(endpoint, Endpoint::Retiring(_)),
                inputs: vec![vec![0.0; block]; layout.audio_inputs as usize],
                outputs: vec![vec![0.0; block]; layout.audio_outputs as usize],
                audio_sources,
                event_sources,
                events_in: events(layout.event_input),
                events_out: events(layout.event_output || layout.event_input),
                bypass: entry.bypass.clone(),
                bypass_audio: if latency > 0 {
                    (0..through).map(|_| DelayLine::new(latency)).collect()
                } else {
                    Vec::new()
                },
                bypass_events: (latency > 0 && layout.event_input && layout.event_output).then(
                    || EventBuffer::with_capacity(config.event_capacity, config.sysex_capacity),
                ),
                latency,
                bypass_mix: if entry.bypass.load(Ordering::Relaxed) {
                    1.0
                } else {
                    0.0
                },
                fade_step: if fade {
                    1.0 / config.bypass_fade as f32
                } else {
                    1.0
                },
                fade_scratch: if fade {
                    vec![vec![0.0; block]; layout.audio_outputs as usize]
                } else {
                    Vec::new()
                },
                reported_latency: entry.reported_latency.clone(),
                adopted: false,
            });
        }
        let latency = input_latency[index[&Endpoint::Live(NodeId::OUTPUT)]];
        (
            RenderSequence {
                steps,
                max_block: block,
                generation: self.generation,
                fading: true,
                dip: None,
            },
            latency,
            delays,
        )
    }
}
