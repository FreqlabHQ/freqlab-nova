//! The gain's DSP as a node of a processor graph (`nova::plugin::graph::DspNode`).

use nova::graph::{Connection, Event, EventKind, Graph, GraphConfig, NodeId, NoteTarget};
use nova::plugin::graph::DspNode;
use nova::plugin::testing::run_graph;

const BLOCK: usize = 128;

#[test]
fn a_nova_effect_dsp_processes_audio_and_takes_parameter_events() {
    use nova_gain::nova_generated::{PLUGIN, param_index};
    let (mut graph, mut processor) = Graph::new(GraphConfig::new(48_000.0, BLOCK));
    let gain = graph.add_node(DspNode::<nova_gain::Gain>::new(&PLUGIN, 2));
    assert_eq!(graph.node_info(gain).unwrap().name, "Nova Gain");
    graph.connect_audio(NodeId::INPUT, gain).unwrap();
    graph.connect_audio(gain, NodeId::OUTPUT).unwrap();
    graph
        .connect(Connection::events(NodeId::INPUT, gain))
        .unwrap();
    graph.commit();
    let unity = run_graph(&mut processor, (2, BLOCK), 0.5, 4, &[]);
    assert!(
        (unity[1].last().unwrap() - 0.5).abs() < 1e-4,
        "0 dB by default"
    );
    let quieter = run_graph(
        &mut processor,
        (2, BLOCK),
        0.5,
        200,
        &[Event {
            time: 0,
            kind: EventKind::ParamValue {
                param_id: param_index::GAIN as u32,
                note: NoteTarget::ALL,
                value: -6.0,
            },
        }],
    );
    let last = *quieter[0].last().unwrap();
    assert!(
        (last - 0.5 * 0.501_187).abs() < 1e-3,
        "-6 dB after smoothing: {last}"
    );
}
