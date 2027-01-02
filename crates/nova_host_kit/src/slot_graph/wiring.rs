//! A [`Routing`] checked, and made into the outer graph's connections.

use std::collections::{BTreeMap, BTreeSet};

use nova_graph::{Connection, Graph, GraphError, NodeId};
use nova_plugin_host::PortShape;

use super::{AudioLink, BusRef, Routing, SlotGraphConfig, SlotGraphError, SlotId, Terminal};
use crate::matrix::{ChannelMatrix, MatrixNode};
use crate::slot::SlotConfig;

/// Checks that every link's ends and buses exist and that the links make no loop.
pub(super) fn check<'a>(
    routing: &Routing,
    config: &'a SlotGraphConfig,
    slot: impl Fn(SlotId) -> Option<&'a SlotConfig>,
) -> Result<(), SlotGraphError> {
    let buses = |bus: BusRef, source: bool| -> Result<&'a [PortShape], SlotGraphError> {
        match (bus.at, source) {
            (Terminal::Input, true) => Ok(&config.inputs),
            (Terminal::Output, false) => Ok(&config.outputs),
            (Terminal::Slot(id), _) => {
                let slot = slot(id).ok_or(SlotGraphError::UnknownSlot(id))?;
                Ok(if source { &slot.outputs } else { &slot.inputs })
            }
            (at, _) => Err(SlotGraphError::WrongEnd(at)),
        }
    };
    let mut edges = BTreeSet::new();
    for link in &routing.audio {
        for (bus, source) in [(link.from, true), (link.to, false)] {
            if bus.bus >= buses(bus, source)?.len() {
                return Err(SlotGraphError::NoSuchBus(bus));
            }
        }
        edges.insert((link.from.at, link.to.at));
    }
    for link in &routing.events {
        for (at, source) in [(link.from, true), (link.to, false)] {
            buses(BusRef { at, bus: 0 }, source)?;
        }
        edges.insert((link.from, link.to));
    }
    if has_loop(&edges) {
        return Err(SlotGraphError::Cycle);
    }
    Ok(())
}

/// Whether the edges between slots close a loop (depth first, colouring each slot).
fn has_loop(edges: &BTreeSet<(Terminal, Terminal)>) -> bool {
    #[derive(Clone, Copy, PartialEq)]
    enum Seen {
        Open,
        Done,
    }
    fn visit(
        at: SlotId,
        edges: &BTreeSet<(Terminal, Terminal)>,
        seen: &mut BTreeMap<SlotId, Seen>,
    ) -> bool {
        match seen.get(&at) {
            Some(Seen::Open) => return true,
            Some(Seen::Done) => return false,
            None => {}
        }
        seen.insert(at, Seen::Open);
        let next = edges.iter().filter_map(|(from, to)| match (from, to) {
            (Terminal::Slot(from), Terminal::Slot(to)) if *from == at => Some(*to),
            _ => None,
        });
        for to in next {
            if visit(to, edges, seen) {
                return true;
            }
        }
        seen.insert(at, Seen::Done);
        false
    }
    let mut seen = BTreeMap::new();
    edges.iter().any(|(from, _)| match from {
        Terminal::Slot(id) => visit(*id, edges, &mut seen),
        _ => false,
    })
}

/// What the routing's terminals are in the graph.
pub(super) struct Ends<'a> {
    pub(super) nodes: &'a BTreeMap<SlotId, NodeId>,
    pub(super) configs: &'a BTreeMap<SlotId, SlotConfig>,
    /// Where links to the graph's output go: its output, or the latency pad before it.
    pub(super) output: NodeId,
}

impl Ends<'_> {
    /// A bus's node, first channel and shape: `source` picks a slot's outputs.
    fn bus(
        &self,
        bus: BusRef,
        config: &SlotGraphConfig,
        source: bool,
    ) -> Option<(NodeId, u32, PortShape)> {
        let (node, buses) = match bus.at {
            Terminal::Input => (NodeId::INPUT, &config.inputs),
            Terminal::Output => (self.output, &config.outputs),
            Terminal::Slot(id) => {
                let slot = self.configs.get(&id)?;
                (
                    *self.nodes.get(&id)?,
                    if source { &slot.outputs } else { &slot.inputs },
                )
            }
        };
        let shape = buses.get(bus.bus)?.clone();
        let first = buses[..bus.bus].iter().map(|shape| shape.channels).sum();
        Some((node, first, shape))
    }

    fn node(&self, at: Terminal) -> Option<NodeId> {
        match at {
            Terminal::Input => Some(NodeId::INPUT),
            Terminal::Output => Some(self.output),
            Terminal::Slot(id) => self.nodes.get(&id).copied(),
        }
    }
}

/// The connections a routing made, to take out before the next one; and the mixes
/// between buses of different shapes, kept while their link is.
#[derive(Default)]
pub(super) struct Wiring {
    connections: Vec<Connection>,
    adapters: BTreeMap<AudioLink, NodeId>,
}

impl Wiring {
    /// Replaces the last routing's connections with `routing`'s (not committed). Every link
    /// that can be made is; the first error says what couldn't.
    pub(super) fn apply(
        &mut self,
        graph: &mut Graph,
        routing: &Routing,
        config: &SlotGraphConfig,
        ends: &Ends<'_>,
    ) -> Result<(), GraphError> {
        for connection in self.connections.drain(..) {
            graph.disconnect(&connection);
        }
        let mut failed = None;
        let mut used = BTreeSet::new();
        for link in &routing.audio {
            if let Err(error) = self.audio(graph, link, config, ends, &mut used) {
                failed.get_or_insert(error);
            }
        }
        for link in &routing.events {
            let (Some(from), Some(to)) = (ends.node(link.from), ends.node(link.to)) else {
                continue;
            };
            if let Err(error) = self.connect(graph, Connection::events(from, to)) {
                failed.get_or_insert(error);
            }
        }
        let unused: Vec<_> = self
            .adapters
            .keys()
            .filter(|link| !used.contains(*link))
            .copied()
            .collect();
        for link in unused {
            if let Some(node) = self.adapters.remove(&link) {
                // Fades out with the link; only an ID not in the graph fails.
                if let Err(error) = graph.remove_node(node) {
                    log::debug!("slot graph: an unused mix was gone already: {error}");
                }
            }
        }
        failed.map_or(Ok(()), Err)
    }

    fn audio(
        &mut self,
        graph: &mut Graph,
        link: &AudioLink,
        config: &SlotGraphConfig,
        ends: &Ends<'_>,
        used: &mut BTreeSet<AudioLink>,
    ) -> Result<(), GraphError> {
        let (Some(from), Some(to)) = (
            ends.bus(link.from, config, true),
            ends.bus(link.to, config, false),
        ) else {
            // A slot without a node (the graph isn't active): nothing to wire.
            return Ok(());
        };
        let ((from, first_out, out_shape), (to, first_in, in_shape)) = (from, to);
        if out_shape == in_shape {
            for channel in 0..out_shape.channels {
                self.connect(
                    graph,
                    Connection::audio(from, first_out + channel, to, first_in + channel),
                )?;
            }
            return Ok(());
        }
        // Buses of different shapes meet through the default mix between them.
        let adapter = match self.adapters.get(link) {
            Some(node) => *node,
            None => {
                let matrix = match ChannelMatrix::adapt_shape(&out_shape, &in_shape) {
                    Ok(matrix) => matrix,
                    Err(error) => {
                        // Only past the matrix's channel limit, which no slot's buses reach.
                        log::warn!("slot graph: no mix between {link:?}'s buses: {error}");
                        return Ok(());
                    }
                };
                let node = graph.add_node(MatrixNode::new(&matrix).0);
                self.adapters.insert(*link, node);
                node
            }
        };
        used.insert(*link);
        for channel in 0..out_shape.channels {
            self.connect(
                graph,
                Connection::audio(from, first_out + channel, adapter, channel),
            )?;
        }
        for channel in 0..in_shape.channels {
            self.connect(
                graph,
                Connection::audio(adapter, channel, to, first_in + channel),
            )?;
        }
        Ok(())
    }

    /// Connects, once: two links may share a connection (the same bus twice).
    fn connect(&mut self, graph: &mut Graph, connection: Connection) -> Result<(), GraphError> {
        match graph.connect(connection) {
            Ok(()) => {
                self.connections.push(connection);
                Ok(())
            }
            Err(GraphError::AlreadyConnected) => Ok(()),
            Err(error) => Err(error),
        }
    }
}
