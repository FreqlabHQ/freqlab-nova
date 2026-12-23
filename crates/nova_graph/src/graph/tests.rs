use super::*;
use crate::nodes::{Delay as DelayNode, Gain};

fn graph() -> Graph {
    Graph::new(GraphConfig::new(48_000.0, 64)).0
}

#[test]
fn connections_are_checked_against_layouts_and_kinds() {
    let mut graph = graph();
    let gain = graph.add_node(Gain::new(2, 1.0));
    assert_eq!(
        graph.connect(Connection::audio(gain, 2, NodeId::OUTPUT, 0)),
        Err(GraphError::NoSuchChannel {
            node: gain,
            channel: 2,
            input: false
        })
    );
    assert_eq!(
        graph.connect(Connection::audio(NodeId::INPUT, 0, gain, 5)),
        Err(GraphError::NoSuchChannel {
            node: gain,
            channel: 5,
            input: true
        })
    );
    assert_eq!(
        graph.connect(Connection::events(NodeId::INPUT, gain)),
        Err(GraphError::NoEventPort {
            node: gain,
            input: true
        })
    );
    let mixed = Connection {
        source: Pin {
            node: NodeId::INPUT,
            port: Port::Events,
        },
        destination: Pin {
            node: gain,
            port: Port::Audio(0),
        },
    };
    assert_eq!(graph.connect(mixed), Err(GraphError::KindMismatch));
    assert_eq!(
        graph.connect(Connection::audio(NodeId(99), 0, gain, 0)),
        Err(GraphError::UnknownNode(NodeId(99)))
    );
    let ok = Connection::audio(NodeId::INPUT, 0, gain, 1);
    assert_eq!(graph.connect(ok), Ok(()));
    assert_eq!(graph.connect(ok), Err(GraphError::AlreadyConnected));
    assert!(graph.is_connected(&ok));
    assert_eq!(
        graph.remove_node(NodeId::OUTPUT),
        Err(GraphError::ReservedNode)
    );
}

#[test]
fn feedback_loops_are_refused_directly_and_through_other_nodes() {
    let mut graph = graph();
    let a = graph.add_node(Gain::new(1, 1.0));
    let b = graph.add_node(Gain::new(1, 1.0));
    let c = graph.add_node(Gain::new(1, 1.0));
    graph.connect(Connection::audio(a, 0, b, 0)).unwrap();
    graph.connect(Connection::audio(b, 0, c, 0)).unwrap();
    assert_eq!(
        graph.connect(Connection::audio(a, 0, a, 0)),
        Err(GraphError::Cycle)
    );
    assert_eq!(
        graph.connect(Connection::audio(c, 0, a, 0)),
        Err(GraphError::Cycle)
    );
    assert!(graph.is_an_input_to(a, c));
    assert!(!graph.is_an_input_to(c, a));
    // Removing the middle node breaks the path, and the loop becomes legal.
    graph.remove_node(b).unwrap();
    assert_eq!(graph.connections().count(), 0);
    assert_eq!(graph.connect(Connection::audio(c, 0, a, 0)), Ok(()));
}

#[test]
fn nodes_are_ordered_after_their_sources_whatever_order_they_were_added_in() {
    let mut graph = graph();
    let last = graph.add_node(Gain::new(1, 1.0));
    let middle = graph.add_node(Gain::new(1, 1.0));
    let first = graph.add_node(Gain::new(1, 1.0));
    graph
        .connect(Connection::audio(NodeId::INPUT, 0, first, 0))
        .unwrap();
    graph
        .connect(Connection::audio(first, 0, middle, 0))
        .unwrap();
    graph
        .connect(Connection::audio(middle, 0, last, 0))
        .unwrap();
    graph
        .connect(Connection::audio(last, 0, NodeId::OUTPUT, 0))
        .unwrap();
    graph.connect(Connection::audio(first, 0, last, 0)).unwrap();
    let order: Vec<NodeId> = graph
        .order(false)
        .unwrap()
        .into_iter()
        .map(|endpoint| match endpoint {
            super::Endpoint::Live(id) => id,
            super::Endpoint::Retiring(_) => unreachable!(),
        })
        .collect();
    let at = |id| order.iter().position(|n| *n == id).unwrap();
    assert!(at(NodeId::INPUT) < at(first));
    assert!(at(first) < at(middle));
    assert!(at(middle) < at(last));
    assert!(at(last) < at(NodeId::OUTPUT));
}

#[test]
fn parallel_paths_with_different_latencies_get_compensating_delays() {
    // input ─┬─ delay 10 ── delay 5 ─┬─ output
    //        ├─ delay 3 ─────────────┤
    //        └───────────────────────┘
    let mut graph = graph();
    let ten = graph.add_node(DelayNode::new(1, 10));
    let five = graph.add_node(DelayNode::new(1, 5));
    let three = graph.add_node(DelayNode::new(1, 3));
    let long_in = Connection::audio(NodeId::INPUT, 0, ten, 0);
    let long_mid = Connection::audio(ten, 0, five, 0);
    let long_out = Connection::audio(five, 0, NodeId::OUTPUT, 0);
    let short_in = Connection::audio(NodeId::INPUT, 0, three, 0);
    let short_out = Connection::audio(three, 0, NodeId::OUTPUT, 0);
    let dry = Connection::audio(NodeId::INPUT, 0, NodeId::OUTPUT, 0);
    for connection in [long_in, long_mid, long_out, short_in, short_out, dry] {
        graph.connect(connection).unwrap();
    }
    assert_eq!(graph.commit(), 15);
    assert_eq!(graph.connection_delay(&long_out), Some(0));
    assert_eq!(graph.connection_delay(&short_out), Some(12));
    assert_eq!(graph.connection_delay(&dry), Some(15));
    assert_eq!(graph.connection_delay(&long_in), Some(0));
    // A latency change is compensated from the next commit.
    graph.set_latency(three, 20).unwrap();
    assert!(graph.has_uncommitted_changes());
    assert_eq!(graph.commit(), 20);
    assert_eq!(graph.connection_delay(&long_out), Some(5));
    assert_eq!(graph.connection_delay(&short_out), Some(0));
}

#[test]
fn removed_slots_are_reused_only_after_the_commit_that_frees_them() {
    let mut graph = Graph::new(GraphConfig {
        node_capacity: 2,
        ..GraphConfig::new(48_000.0, 64)
    })
    .0;
    let a = graph.add_node(Gain::new(1, 1.0));
    let b = graph.add_node(Gain::new(1, 1.0));
    let slot_a = graph.nodes[&a].slot.expect("an added node has a slot");
    graph.remove_node(a).unwrap();
    // Not committed yet: the slot is still in use on the audio side, so the table grows.
    let c = graph.add_node(Gain::new(1, 1.0));
    assert_ne!(graph.nodes[&c].slot, Some(slot_a));
    graph.commit();
    let d = graph.add_node(Gain::new(1, 1.0));
    assert!(graph.contains(b) && graph.contains(d));
    assert_eq!(graph.nodes[&d].slot, Some(slot_a));
}
