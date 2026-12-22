//! What a graph node is: anything that turns input channels and events into output
//! channels and events, block by block, without allocating.

use std::fmt;

use crate::event::{EventBuffer, Transport};

/// A node's audio channels and event ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NodeLayout {
    /// Audio input channels.
    pub audio_inputs: u32,
    /// Audio output channels.
    pub audio_outputs: u32,
    /// Accepts events (notes, MIDI, parameter changes).
    pub event_input: bool,
    /// Produces events.
    pub event_output: bool,
}

impl NodeLayout {
    /// An audio effect: `inputs` channels in, `outputs` out, no events.
    pub const fn audio(inputs: u32, outputs: u32) -> Self {
        Self {
            audio_inputs: inputs,
            audio_outputs: outputs,
            event_input: false,
            event_output: false,
        }
    }

    /// An instrument: events in, `outputs` channels out.
    pub const fn instrument(outputs: u32) -> Self {
        Self {
            audio_inputs: 0,
            audio_outputs: outputs,
            event_input: true,
            event_output: false,
        }
    }

    /// The same layout, also taking and producing events.
    pub const fn with_events(mut self) -> Self {
        self.event_input = true;
        self.event_output = true;
        self
    }
}

/// One block of work for a node.
///
/// Inputs hold the summed (and latency-aligned) audio of every connection into each input
/// channel; outputs start silent. Both are exactly [`frames`](Self::frames) long.
pub struct ProcessContext<'a> {
    pub(crate) frames: usize,
    pub(crate) inputs: &'a [Vec<f32>],
    pub(crate) outputs: &'a mut [Vec<f32>],
    pub(crate) events_in: &'a EventBuffer,
    pub(crate) events_out: &'a mut EventBuffer,
    pub(crate) transport: Option<&'a Transport>,
}

impl fmt::Debug for ProcessContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProcessContext")
            .field("frames", &self.frames)
            .field("inputs", &self.inputs.len())
            .field("outputs", &self.outputs.len())
            .field("events_in", &self.events_in.len())
            .field("events_out", &self.events_out.len())
            .field("transport", &self.transport)
            .finish()
    }
}

impl<'a> ProcessContext<'a> {
    /// A context over caller-owned buffers, for driving a node outside a graph (tests,
    /// offline tools). Every buffer must hold at least `frames` samples.
    pub fn new(
        frames: usize,
        inputs: &'a [Vec<f32>],
        outputs: &'a mut [Vec<f32>],
        events_in: &'a EventBuffer,
        events_out: &'a mut EventBuffer,
        transport: Option<&'a Transport>,
    ) -> Self {
        let frames = inputs
            .iter()
            .chain(outputs.iter())
            .map(Vec::len)
            .fold(frames, usize::min);
        Self {
            frames,
            inputs,
            outputs,
            events_in,
            events_out,
            transport,
        }
    }

    /// Frames in this block: at most the graph's `max_block`.
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Input channels available (the node's audio inputs).
    pub fn input_count(&self) -> usize {
        self.inputs.len()
    }

    /// Output channels available (the node's audio outputs).
    pub fn output_count(&self) -> usize {
        self.outputs.len()
    }

    /// Input channel `channel`; empty when the node has no such channel.
    pub fn input(&self, channel: usize) -> &[f32] {
        self.inputs
            .get(channel)
            .map_or(&[], |samples| &samples[..self.frames])
    }

    /// Output channel `channel`; empty when the node has no such channel.
    pub fn output(&mut self, channel: usize) -> &mut [f32] {
        let frames = self.frames;
        self.outputs
            .get_mut(channel)
            .map_or(&mut [], |samples| &mut samples[..frames])
    }

    /// Input channel `input` and output channel `output` together (for processing one
    /// into the other).
    pub fn io(&mut self, input: usize, output: usize) -> (&[f32], &mut [f32]) {
        let frames = self.frames;
        let input = self
            .inputs
            .get(input)
            .map_or(&[][..], |samples| &samples[..frames]);
        let output = self
            .outputs
            .get_mut(output)
            .map_or(&mut [][..], |samples| &mut samples[..frames]);
        (input, output)
    }

    /// Every input channel (each at least `frames` long; slice to [`frames`](Self::frames)).
    pub fn inputs(&self) -> &[Vec<f32>] {
        self.inputs
    }

    /// Every output channel (each at least `frames` long; slice to [`frames`](Self::frames)).
    pub fn outputs(&mut self) -> &mut [Vec<f32>] {
        self.outputs
    }

    /// Events for this block, in time order.
    pub fn events_in(&self) -> &EventBuffer {
        self.events_in
    }

    /// Where the node's own events go (times within this block).
    pub fn events_out(&mut self) -> &mut EventBuffer {
        self.events_out
    }

    /// Both event buffers at once (to pass events through).
    pub fn events(&mut self) -> (&EventBuffer, &mut EventBuffer) {
        (self.events_in, self.events_out)
    }

    /// The host's transport for this block, if it gave one.
    pub fn transport(&self) -> Option<&Transport> {
        self.transport
    }

    /// Every part at once, for code that reads inputs and events while writing outputs
    /// and events (a hosted plugin handing them all to one process call).
    pub fn parts(&mut self) -> ContextParts<'_> {
        ContextParts {
            frames: self.frames,
            inputs: self.inputs,
            outputs: self.outputs,
            events_in: self.events_in,
            events_out: self.events_out,
            transport: self.transport,
        }
    }
}

/// A [`ProcessContext`] taken apart ([`ProcessContext::parts`]). Buffers are at least
/// `frames` long.
pub struct ContextParts<'a> {
    /// Frames in this block.
    pub frames: usize,
    /// Input channels, as [`ProcessContext::inputs`].
    pub inputs: &'a [Vec<f32>],
    /// Output channels, as [`ProcessContext::outputs`].
    pub outputs: &'a mut [Vec<f32>],
    /// Events for this block, in time order.
    pub events_in: &'a EventBuffer,
    /// Where the node's own events go.
    pub events_out: &'a mut EventBuffer,
    /// The host's transport, if it gave one.
    pub transport: Option<&'a Transport>,
}

impl fmt::Debug for ContextParts<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextParts")
            .field("frames", &self.frames)
            .field("inputs", &self.inputs.len())
            .field("outputs", &self.outputs.len())
            .field("events_in", &self.events_in.len())
            .field("events_out", &self.events_out.len())
            .field("transport", &self.transport)
            .finish()
    }
}

/// A node's processing, which runs on the audio thread.
///
/// The graph calls [`prepare`](Node::prepare) on the main thread when the node is added
/// (and again when the graph's format changes), then moves the node to the audio thread.
/// From then on only [`process`](Node::process) and [`reset`](Node::reset) run, and they
/// must not allocate, lock or block. Talk to a node from the main thread through handles
/// it shares (atomics, lock-free queues), as a hosted plugin does.
pub trait Node: Send + 'static {
    /// Channel counts and event ports. Read on the main thread when the node is added.
    fn layout(&self) -> NodeLayout;

    /// Latency in samples, which the graph compensates. Read when the node is added, and
    /// on the audio thread after every block (so it must be cheap and must not allocate or
    /// lock): a change is picked up at the next [`Graph::commit`](crate::Graph::commit)
    /// ([`Graph::latency_changed`](crate::Graph::latency_changed) says when). The main
    /// thread can also tell the graph with [`Graph::set_latency`](crate::Graph::set_latency).
    fn latency(&self) -> u32 {
        0
    }

    /// A short name, for diagnostics.
    fn name(&self) -> &str {
        "node"
    }

    /// Prepares for `sample_rate` and blocks of at most `max_block` frames. May allocate.
    fn prepare(&mut self, sample_rate: f64, max_block: usize) {
        let _ = (sample_rate, max_block);
    }

    /// Processes one block.
    fn process(&mut self, context: &mut ProcessContext<'_>);

    /// Clears state (delay lines, voices), as on a transport jump.
    fn reset(&mut self) {}
}
