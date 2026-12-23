//! Saving and restoring a graph's layout: its nodes (by ID, with a description the
//! application gives each), their bypass, and the connections, in a small text format with
//! no dependencies.

use std::fmt;

use crate::graph::{Connection, Graph, GraphError, NodeId, Pin, Port};
use crate::node::Node;

/// A graph's layout, as [`Graph::layout`] saves it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GraphLayout {
    /// Every node but the graph's input and output, in ID order.
    pub nodes: Vec<LayoutNode>,
    /// Every connection, those to and from the graph's input and output included.
    pub connections: Vec<Connection>,
}

/// One node of a [`GraphLayout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutNode {
    /// The node's ID, restored as is.
    pub id: NodeId,
    /// What the application needs to make the node again (a plugin's ID and where its
    /// state is kept, say). One line of text after escaping; anything goes.
    pub description: String,
    /// Whether the node was bypassed.
    pub bypassed: bool,
}

/// Why a layout's text couldn't be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutError {
    /// The line (1-based) where reading stopped.
    pub line: usize,
    /// What was wrong with it.
    pub message: String,
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "graph layout line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for LayoutError {}

/// What [`Graph::restore_layout`] couldn't bring back.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RestoreReport {
    /// Nodes the application made nothing for.
    pub missing_nodes: Vec<NodeId>,
    /// Nodes the graph refused under their saved ID (reserved, out of range, or saved
    /// twice).
    pub refused_nodes: Vec<(NodeId, GraphError)>,
    /// Connections the graph refused (a node is missing, or has fewer channels now).
    pub refused_connections: Vec<(Connection, GraphError)>,
}

impl RestoreReport {
    /// Whether everything came back.
    pub fn is_complete(&self) -> bool {
        self.missing_nodes.is_empty()
            && self.refused_nodes.is_empty()
            && self.refused_connections.is_empty()
    }
}

const HEADER: &str = "nova-graph-layout 1";

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn unescape(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            _ => return None,
        }
    }
    Some(out)
}

impl GraphLayout {
    /// The layout as text, one line per node and connection:
    ///
    /// ```text
    /// nova-graph-layout 1
    /// node 2 on Reverb
    /// node 3 bypassed Delay
    /// audio 0 0 2 0
    /// events 0 2
    /// ```
    pub fn to_text(&self) -> String {
        let mut text = String::from(HEADER);
        text.push('\n');
        for node in &self.nodes {
            text.push_str(&format!(
                "node {} {} {}\n",
                node.id.get(),
                if node.bypassed { "bypassed" } else { "on" },
                escape(&node.description)
            ));
        }
        for connection in &self.connections {
            let (from, to) = (connection.source, connection.destination);
            match (from.port, to.port) {
                (Port::Audio(a), Port::Audio(b)) => text.push_str(&format!(
                    "audio {} {a} {} {b}\n",
                    from.node.get(),
                    to.node.get()
                )),
                _ => text.push_str(&format!("events {} {}\n", from.node.get(), to.node.get())),
            }
        }
        text
    }

    /// Reads text [`to_text`](Self::to_text) wrote. Blank lines are skipped.
    ///
    /// # Errors
    ///
    /// A [`LayoutError`] naming the first bad line: a missing or unknown header (another
    /// format, or a newer version), an unknown line kind, a wrong count of numbers, a
    /// node ID that is 0, 1, above [`MAX_RESTORED_ID`](crate::MAX_RESTORED_ID) or given
    /// twice, a bypass word other than `on` or `bypassed`, or a bad escape in a
    /// description. Connections aren't checked against the nodes here.
    pub fn from_text(text: &str) -> Result<Self, LayoutError> {
        let mut lines = text.lines().enumerate();
        let error = |line: usize, message: &str| LayoutError {
            line: line + 1,
            message: message.into(),
        };
        match lines.next() {
            Some((_, first)) if first.trim_end() == HEADER => {}
            _ => return Err(error(0, "not a Nova graph layout (or a newer version)")),
        }
        let mut layout = GraphLayout::default();
        for (number, line) in lines {
            let line = line.trim_end_matches('\r');
            if line.trim().is_empty() {
                continue;
            }
            let (kind, rest) = line.split_once(' ').unwrap_or((line, ""));
            let numbers = |count: usize| -> Result<Vec<u32>, LayoutError> {
                let values: Vec<u32> = rest
                    .split_whitespace()
                    .map(str::parse)
                    .collect::<Result<_, _>>()
                    .map_err(|_| error(number, "expected numbers"))?;
                if values.len() == count {
                    Ok(values)
                } else {
                    Err(error(number, &format!("expected {count} numbers")))
                }
            };
            match kind {
                "node" => {
                    let mut parts = rest.splitn(3, ' ');
                    let id = parts
                        .next()
                        .and_then(|id| id.parse().ok())
                        .ok_or_else(|| error(number, "expected a node ID"))?;
                    if id <= NodeId::OUTPUT.get() {
                        return Err(error(number, "nodes 0 and 1 are the graph's own"));
                    }
                    if id > crate::MAX_RESTORED_ID {
                        return Err(error(number, "node ID too large"));
                    }
                    let bypassed = match parts.next() {
                        Some("on") => false,
                        Some("bypassed") => true,
                        _ => return Err(error(number, "expected `on` or `bypassed`")),
                    };
                    let description = unescape(parts.next().unwrap_or(""))
                        .ok_or_else(|| error(number, "a bad escape in the description"))?;
                    if layout.nodes.iter().any(|node| node.id.get() == id) {
                        return Err(error(number, "a node ID twice"));
                    }
                    layout.nodes.push(LayoutNode {
                        id: NodeId(id),
                        description,
                        bypassed,
                    });
                }
                "audio" => {
                    let v = numbers(4)?;
                    layout.connections.push(Connection::audio(
                        NodeId(v[0]),
                        v[1],
                        NodeId(v[2]),
                        v[3],
                    ));
                }
                "events" => {
                    let v = numbers(2)?;
                    layout.connections.push(Connection {
                        source: Pin {
                            node: NodeId(v[0]),
                            port: Port::Events,
                        },
                        destination: Pin {
                            node: NodeId(v[1]),
                            port: Port::Events,
                        },
                    });
                }
                _ => return Err(error(number, "expected `node`, `audio` or `events`")),
            }
        }
        Ok(layout)
    }
}

impl Graph {
    /// The graph's layout: every node but the graph's input and output, with the
    /// description `describe` gives it, its bypass, and every connection.
    pub fn layout(
        &self,
        mut describe: impl FnMut(NodeId, &crate::NodeInfo) -> String,
    ) -> GraphLayout {
        GraphLayout {
            nodes: self
                .nodes()
                .filter(|(id, _)| !id.is_io())
                .map(|(id, info)| LayoutNode {
                    id,
                    description: describe(id, info),
                    bypassed: self.is_bypassed(id),
                })
                .collect(),
            connections: self.connections().copied().collect(),
        }
    }

    /// Replaces the graph's nodes and connections with a saved layout: `make` builds each
    /// node from its description (`None` leaves it out) and the node is added under its
    /// saved ID; then the connections are made and bypass set. Commit afterwards. What
    /// couldn't come back is reported, not an error: a plugin may be missing, or have fewer
    /// channels now.
    pub fn restore_layout(
        &mut self,
        layout: &GraphLayout,
        mut make: impl FnMut(&LayoutNode) -> Option<Box<dyn Node>>,
    ) -> RestoreReport {
        self.clear();
        let mut report = RestoreReport::default();
        for saved in &layout.nodes {
            match make(saved) {
                Some(node) => {
                    if let Err(error) = self.add_boxed_with_id(saved.id, node) {
                        report.refused_nodes.push((saved.id, error));
                    }
                }
                None => report.missing_nodes.push(saved.id),
            }
        }
        for connection in &layout.connections {
            if let Err(error) = self.connect(*connection) {
                report.refused_connections.push((*connection, error));
            }
        }
        for saved in &layout.nodes {
            if saved.bypassed {
                self.set_bypassed(saved.id, true);
            }
        }
        report
    }
}
