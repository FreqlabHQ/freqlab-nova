use crate::event::{DEFAULT_EVENT_CAPACITY, DEFAULT_SYSEX_CAPACITY};

/// The graph's format and sizes. Buffers are allocated for these up front.
///
/// Made with [`GraphConfig::new`] and the `with_` methods.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct GraphConfig {
    /// Sample rate in Hz.
    pub sample_rate: f64,
    /// The longest block nodes see; longer blocks are processed in pieces.
    pub max_block: usize,
    /// Audio channels into the graph (the input node's outputs).
    pub inputs: u32,
    /// Audio channels out of the graph (the output node's inputs).
    pub outputs: u32,
    /// Events each event buffer holds per block; more are dropped.
    pub event_capacity: usize,
    /// SysEx bytes each event buffer holds per block; messages that don't fit are dropped.
    pub sysex_capacity: usize,
    /// Nodes the audio side has room for before the main thread sends it a bigger table.
    pub node_capacity: usize,
    /// Commands (node additions and removals, rebuilt sequences) in flight between the two
    /// threads; more wait on the main thread until the audio thread catches up.
    pub queue_capacity: usize,
    /// Frames a bypass change crossfades over (0: switches at once).
    pub bypass_fade: usize,
    /// Frames a commit fades audio connections over (0: switches at once).
    /// See [`GraphConfig::with_commit_fade`].
    pub commit_fade: usize,
    /// The longest latency, in samples, the graph compensates for: a node that reports
    /// more, or a chain that adds up to more, is aligned only that far. Every delay line
    /// the graph allocates is at most this long, whatever a node claims.
    pub max_latency: u32,
}

/// [`GraphConfig::max_latency`] unless set otherwise: this long at the graph's rate.
pub const DEFAULT_MAX_LATENCY_SECONDS: f64 = 60.0;

impl GraphConfig {
    /// Stereo in and out, with default capacities.
    pub fn new(sample_rate: f64, max_block: usize) -> Self {
        Self {
            sample_rate,
            max_block: max_block.max(1),
            inputs: 2,
            outputs: 2,
            event_capacity: DEFAULT_EVENT_CAPACITY,
            sysex_capacity: DEFAULT_SYSEX_CAPACITY,
            node_capacity: 64,
            queue_capacity: 256,
            bypass_fade: 0,
            commit_fade: 0,
            max_latency: (DEFAULT_MAX_LATENCY_SECONDS * sample_rate.max(0.0)) as u32,
        }
    }

    /// With latency compensated up to `samples` (see [`GraphConfig::max_latency`]).
    pub fn with_max_latency(mut self, samples: u32) -> Self {
        self.max_latency = samples;
        self
    }

    /// With bypass changes crossfaded over `frames` frames instead of switched at once
    /// (a node keeps processing until the fade to its bypass path has finished).
    pub fn with_bypass_fade(mut self, frames: usize) -> Self {
        self.bypass_fade = frames;
        self
    }

    /// With commits fading audio over `frames` frames instead of switching at once: audio
    /// connections a commit adds fade in, those it removes fade out, and a removed node
    /// keeps running until its outputs have faded out. A
    /// [`Graph::replace_node`](crate::Graph::replace_node) therefore crossfades from the old
    /// node to the new one (both run during the fade, each with its own state). Event
    /// connections still switch at once. A removed node is dropped at the first commit (or
    /// [`Graph::poll`](crate::Graph::poll)) after its fade has finished.
    pub fn with_commit_fade(mut self, frames: usize) -> Self {
        self.commit_fade = frames;
        self
    }

    /// With room for `nodes` nodes on the audio side before its table is replaced by a
    /// bigger one (see [`GraphConfig::node_capacity`]).
    pub fn with_node_capacity(mut self, nodes: usize) -> Self {
        self.node_capacity = nodes;
        self
    }

    /// With room for `commands` commands in flight between the two threads (see
    /// [`GraphConfig::queue_capacity`]).
    pub fn with_queue_capacity(mut self, commands: usize) -> Self {
        self.queue_capacity = commands;
        self
    }

    /// With event buffers that hold `events` events and `sysex_bytes` bytes of SysEx per
    /// block.
    pub fn with_event_capacity(mut self, events: usize, sysex_bytes: usize) -> Self {
        self.event_capacity = events;
        self.sysex_capacity = sysex_bytes;
        self
    }

    /// With `inputs` and `outputs` audio channels.
    pub fn with_channels(mut self, inputs: u32, outputs: u32) -> Self {
        self.inputs = inputs;
        self.outputs = outputs;
        self
    }
}
