//! Building a plugin's chain: its node between the matrices, behind its note gate, the
//! latency pad, the output policy and the sink.

use std::sync::Arc;

use nova_graph::nodes::Delay;
use nova_graph::{Connection, Graph, NodeId};

use super::notes::{NoteGate, NoteGateHandle};
use super::{
    Active, Chain, Current, FailedChain, LatencyMode, QuietMeter, Slot, StartError, bus_list,
};
use crate::diagnostics::MeteredNode;
use crate::dialect::{DialectAdapter, needs_adapter};
use crate::matrix::{ChannelMatrix, MatrixHandle, MatrixNode};

impl Slot {
    /// Wires the plugin's node between the matrices, the latency pad and the sink; on
    /// failure, takes out what it added.
    pub(super) fn build_chain(
        &self,
        active: &mut Active,
        current: &mut Current,
        node: Box<dyn nova_graph::Node>,
    ) -> Result<Chain, FailedChain> {
        let mut nodes = Vec::new();
        match self.wire_chain(active, current, node, &mut nodes) {
            Ok(Wired {
                input,
                output,
                mix,
                policy,
                quiet,
                notes,
            }) => Ok(Chain {
                nodes,
                policy,
                input,
                output: Some(output),
                mix,
                quiet,
                notes,
            }),
            Err(error) => {
                // The plugin's node is the chain's first.
                let node = nodes.first().copied();
                active.remove_nodes(nodes);
                Err(FailedChain { error, node })
            }
        }
    }

    fn wire_chain(
        &self,
        active: &mut Active,
        current: &mut Current,
        node: Box<dyn nova_graph::Node>,
        nodes: &mut Vec<NodeId>,
    ) -> Result<Wired, StartError> {
        let layout = node.layout();
        current.inputs = bus_list(&current.inputs, layout.audio_inputs);
        current.outputs = bus_list(&current.outputs, layout.audio_outputs);
        current.events = layout.event_input;
        let latency = node.latency();
        let graph = &mut active.graph;
        let wire = |graph: &mut Graph, from: NodeId, to: NodeId, channels: u32| {
            for channel in 0..channels {
                graph.connect(Connection::audio(from, channel, to, channel))?;
            }
            Ok::<(), StartError>(())
        };
        let quiet = Arc::new(QuietMeter::default());
        let plugin = graph.add_boxed(Box::new(
            MeteredNode::new(node, self.meter.clone()).with_quiet(quiet.clone()),
        ));
        nodes.push(plugin);
        let mut input = None;
        if layout.audio_inputs > 0 && self.config.input_channels() > 0 {
            let matrix = self
                .input_matrix
                .clone()
                .filter(|m| m.outputs() as u32 == layout.audio_inputs)
                .map_or_else(
                    || ChannelMatrix::for_shapes(&self.config.inputs, &current.inputs),
                    Ok,
                )?;
            let (matrix_node, handle) = MatrixNode::new(&matrix);
            let id = graph.add_node(matrix_node);
            nodes.push(id);
            wire(graph, NodeId::INPUT, id, self.config.input_channels())?;
            wire(graph, id, plugin, layout.audio_inputs)?;
            input = Some(handle);
        }
        let mut notes = None;
        if layout.event_input {
            // Notes reach the plugin through its gate, in a dialect it takes.
            let (gate, handle) = NoteGate::new();
            let gate = graph.add_node(gate);
            nodes.push(gate);
            graph.connect(Connection::events(NodeId::INPUT, gate))?;
            notes = Some((gate, handle));
            let from = if needs_adapter(current.dialects_in) {
                let adapter = graph.add_node(DialectAdapter::new(current.dialects_in));
                nodes.push(adapter);
                graph.connect(Connection::events(gate, adapter))?;
                adapter
            } else {
                gate
            };
            graph.connect(Connection::events(from, plugin))?;
        }
        let matrix = self
            .output_matrix
            .clone()
            .filter(|m| m.inputs() as u32 == layout.audio_outputs)
            .map_or_else(
                || ChannelMatrix::for_shapes(&current.outputs, &self.config.outputs),
                Ok,
            )?;
        let (matrix_node, output) = MatrixNode::new(&matrix);
        let out = graph.add_node(matrix_node);
        nodes.push(out);
        wire(graph, plugin, out, layout.audio_outputs)?;
        let mut last = out;
        let channels = self.config.output_channels();
        // The dry/wet mix: the main input comes in beside the plugin's output, delayed by
        // the graph to line up with it.
        let mut mix = None;
        if let Some(matrix) = self.mix_matrix() {
            let (mix_node, handle) = MatrixNode::new(&matrix);
            let id = graph.add_node(mix_node);
            nodes.push(id);
            wire(graph, last, id, channels)?;
            let dry = matrix.inputs() as u32 - channels;
            for channel in 0..dry {
                graph.connect(Connection::audio(
                    NodeId::INPUT,
                    channel,
                    id,
                    channels + channel,
                ))?;
            }
            last = id;
            mix = Some(handle);
        }
        if let LatencyMode::Fixed { samples } = self.config.latency
            && samples > latency
        {
            let pad = graph.add_node(Delay::new(channels, samples - latency));
            nodes.push(pad);
            wire(graph, last, pad, channels)?;
            last = pad;
        }
        // The chain's only way out: through the product's output policy when there is one,
        // made for this plugin and removed with it, so no swap can skip it.
        let policy = self
            .policy
            .as_ref()
            .and_then(|policy| policy.node(channels, current.plugin.description()));
        let gate = notes.as_ref().map(|(gate, _)| *gate);
        for &node in nodes.iter().filter(|&&node| Some(node) != gate) {
            graph.set_bypassed(node, self.chain_bypassed());
        }
        let policy_takes_events = policy
            .as_ref()
            .is_some_and(|node| node.layout().event_input && node.layout().event_output);
        let policy = policy.map(|node| graph.add_boxed(node));
        if let Some(id) = policy {
            nodes.push(id);
            wire(graph, last, id, channels)?;
            last = id;
        }
        wire(graph, last, NodeId::OUTPUT, channels)?;
        // What the plugin sends (notes, MIDI) goes on to the host: through the policy when
        // there is one, so nothing leaves the chain around it (a policy that takes no
        // events lets none out).
        if layout.event_output {
            let events_to = match policy {
                Some(_) if !policy_takes_events => None,
                Some(id) => Some((id, true)),
                None => Some((NodeId::OUTPUT, false)),
            };
            if let Some((to, through_policy)) = events_to {
                graph.connect(Connection::events(plugin, to))?;
                if through_policy {
                    graph.connect(Connection::events(to, NodeId::OUTPUT))?;
                }
            }
        }
        Ok(Wired {
            input,
            output,
            mix,
            policy,
            quiet,
            notes,
        })
    }
}

/// What wiring a chain made beside its nodes.
struct Wired {
    input: Option<MatrixHandle>,
    output: MatrixHandle,
    mix: Option<MatrixHandle>,
    policy: Option<NodeId>,
    quiet: Arc<QuietMeter>,
    notes: Option<(NodeId, NoteGateHandle)>,
}
