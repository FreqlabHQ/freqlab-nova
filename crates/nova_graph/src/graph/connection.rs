//! Node IDs, ports, pins and the connections between them.

use std::fmt;

/// A node's identity in its graph. IDs are never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub(crate) u32);

impl NodeId {
    /// The graph's input: its audio inputs as output channels, and its input events.
    pub const INPUT: NodeId = NodeId(0);
    /// The graph's output: its input channels become the graph's outputs, and the events
    /// sent to it the graph's output events.
    pub const OUTPUT: NodeId = NodeId(1);

    /// The number behind the ID (stable for the graph's life, e.g. for saving a layout).
    pub const fn get(self) -> u32 {
        self.0
    }

    /// Whether this is the graph's own input or output node.
    pub(crate) const fn is_io(self) -> bool {
        self.0 <= Self::OUTPUT.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::INPUT => f.write_str("input"),
            Self::OUTPUT => f.write_str("output"),
            Self(id) => write!(f, "node {id}"),
        }
    }
}

/// One end of a connection: an audio channel or the event port of a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Port {
    /// An audio channel, counted from 0.
    Audio(u32),
    /// The node's event port.
    Events,
}

/// A port on a node: one end of a [`Connection`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pin {
    /// The node.
    pub node: NodeId,
    /// Which of its ports; an output or an input by its place in the connection.
    pub port: Port,
}

/// A connection from an output pin to an input pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Connection {
    /// The output pin the signal leaves.
    pub source: Pin,
    /// The input pin it arrives at.
    pub destination: Pin,
}

impl Connection {
    /// Output channel `from_channel` of `from` into input channel `to_channel` of `to`.
    pub const fn audio(from: NodeId, from_channel: u32, to: NodeId, to_channel: u32) -> Self {
        Self {
            source: Pin {
                node: from,
                port: Port::Audio(from_channel),
            },
            destination: Pin {
                node: to,
                port: Port::Audio(to_channel),
            },
        }
    }

    /// The events `from` produces into `to`.
    pub const fn events(from: NodeId, to: NodeId) -> Self {
        Self {
            source: Pin {
                node: from,
                port: Port::Events,
            },
            destination: Pin {
                node: to,
                port: Port::Events,
            },
        }
    }
}
