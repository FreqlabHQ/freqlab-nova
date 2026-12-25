//! An audio processor graph for Nova hosts and plugins.
//!
//! - [`Graph`] (main thread) holds nodes and connections: audio channel to audio channel,
//!   and event port to event port. Connections are checked against each node's
//!   [`NodeLayout`] and refused if they would make a feedback loop.
//! - [`Graph::commit`] sorts the graph topologically and builds a render sequence with
//!   every buffer and delay line allocated, compensating latency (each node's
//!   inputs are delayed to line up with the latest of them, events included).
//! - [`GraphProcessor`] (audio thread) swaps the new sequence in at the start of its next
//!   block through a lock-free queue and hands the old one back to be freed on the main
//!   thread. Processing never allocates, locks or blocks.
//! - Nodes implement [`Node`]: built-ins in [`nodes`], hosted CLAP plugins
//!   (`nova_plugin_host`), Nova plugin DSPs (`nova_plugin::graph::DspNode`),
//!   `nova_dsp` processors (`nodes::Mono`, feature `dsp`), and graphs themselves.
//! - Any node can be bypassed from the main thread without a commit; a bypassed node
//!   passes its input through, delayed by its latency so the rest of the graph stays
//!   aligned.
//! - Bypass changes and commits can crossfade ([`GraphConfig::with_bypass_fade`],
//!   [`GraphConfig::with_commit_fade`]): with a commit fade, connections fade in and out
//!   and a replaced node crossfades into its replacement.
//!
//! The graph has one input node and one output node ([`NodeId::INPUT`],
//! [`NodeId::OUTPUT`]) carrying the graph's audio channels and events. Channel counts are
//! per node, so mono, stereo and surround nodes mix freely: connections are per channel
//! and every input channel sums whatever is connected to it.

#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod config;
mod delay;
mod event;
mod graph;
mod layout;
mod node;
pub mod nodes;
mod processor;
mod sequence;

pub use config::{DEFAULT_MAX_LATENCY_SECONDS, GraphConfig};
pub use event::{
    DEFAULT_EVENT_CAPACITY, DEFAULT_SYSEX_CAPACITY, Event, EventBuffer, EventKind, Expression,
    NoteTarget, Transport, block_chunks,
};
pub use graph::{Connection, Graph, GraphError, MAX_RESTORED_ID, NodeId, NodeInfo, Pin, Port};
pub use layout::{GraphLayout, LayoutError, LayoutNode, RestoreReport};
pub use node::{ContextParts, Node, NodeLayout, ProcessContext};
pub use processor::GraphProcessor;
