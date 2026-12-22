//! `nova_dsp` processors as graph nodes: `cargo test -p nova_graph --features dsp`.
#![cfg(feature = "dsp")]

use nova_graph::nodes::Mono;
use nova_graph::{EventBuffer, Graph, GraphConfig, NodeId};

#[test]
fn nova_dsp_processors_run_per_channel() {
    use nova_dsp::chain::Gain;
    const BLOCK: usize = 128;
    let (mut graph, mut processor) = Graph::new(GraphConfig::new(48_000.0, BLOCK));
    let node = graph.add_node(Mono::new(2, (Gain(0.5), Gain(0.5))).with_latency(0));
    graph.connect_audio(NodeId::INPUT, node).unwrap();
    graph.connect_audio(node, NodeId::OUTPUT).unwrap();
    graph.commit();
    let input = vec![vec![1.0; BLOCK]; 2];
    let mut output = vec![vec![0.0; BLOCK]; 2];
    let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
    processor.process_block(
        BLOCK,
        &input,
        &mut output,
        (&events_in, &mut events_out),
        None,
    );
    assert!(output.iter().flatten().all(|x| *x == 0.25));
}
