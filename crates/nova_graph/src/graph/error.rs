use std::fmt;

use super::NodeId;

/// Why a graph change was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum GraphError {
    /// No node with this ID is in the graph.
    UnknownNode(NodeId),
    /// The node has no such audio channel (`input` says which side).
    NoSuchChannel {
        /// The node.
        node: NodeId,
        /// The channel asked for.
        channel: u32,
        /// True for an input channel, false for an output.
        input: bool,
    },
    /// The node has no event port on that side.
    NoEventPort {
        /// The node.
        node: NodeId,
        /// True for the input side, false for the output.
        input: bool,
    },
    /// An audio pin connected to an event pin.
    KindMismatch,
    /// The connection would make a feedback loop.
    Cycle,
    /// The connection exists already.
    AlreadyConnected,
    /// The graph's own input and output nodes can't be removed.
    ReservedNode,
    /// [`Graph::prepare`](super::Graph::prepare) was given another graph's processor.
    ForeignProcessor,
    /// [`Graph::add_boxed_with_id`](super::Graph::add_boxed_with_id) was given an ID already
    /// in the graph.
    IdInUse(NodeId),
    /// [`Graph::add_boxed_with_id`](super::Graph::add_boxed_with_id) was given an ID above
    /// [`MAX_RESTORED_ID`].
    IdOutOfRange(NodeId),
}

/// The largest ID a node can be restored under, leaving room for the IDs handed out
/// after it.
pub const MAX_RESTORED_ID: u32 = i32::MAX as u32;

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownNode(node) => write!(f, "{node} isn't in the graph"),
            Self::NoSuchChannel {
                node,
                channel,
                input,
            } => write!(
                f,
                "{node} has no {} channel {channel}",
                if *input { "input" } else { "output" }
            ),
            Self::NoEventPort { node, input } => write!(
                f,
                "{node} has no event {}",
                if *input { "input" } else { "output" }
            ),
            Self::KindMismatch => f.write_str("audio can only connect to audio, events to events"),
            Self::Cycle => f.write_str("the connection would create a feedback loop"),
            Self::AlreadyConnected => f.write_str("already connected"),
            Self::ReservedNode => f.write_str("the graph's input and output can't be removed"),
            Self::ForeignProcessor => f.write_str("that processor belongs to another graph"),
            Self::IdInUse(node) => write!(f, "{node} is already in the graph"),
            Self::IdOutOfRange(node) => {
                write!(
                    f,
                    "{node} is above the largest restorable ID ({MAX_RESTORED_ID})"
                )
            }
        }
    }
}

impl std::error::Error for GraphError {}
