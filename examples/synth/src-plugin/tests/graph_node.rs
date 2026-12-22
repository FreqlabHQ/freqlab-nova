//! The synth's DSP as a node of a processor graph (`nova::plugin::graph::DspNode`).

use nova::graph::{Connection, Event, EventKind, Graph, GraphConfig, NodeId};
use nova::plugin::graph::DspNode;
use nova::plugin::testing::run_graph;

const BLOCK: usize = 128;

#[test]
fn a_nova_instrument_dsp_plays_notes_from_the_graph_input() {
    use nova_synth::nova_generated::PLUGIN;
    let (mut graph, mut processor) = Graph::new(GraphConfig::new(48_000.0, BLOCK));
    let synth = graph.add_node(DspNode::<nova_synth::NovaSynth>::new(&PLUGIN, 2));
    let layout = graph.node_info(synth).unwrap().layout;
    assert_eq!((layout.audio_inputs, layout.audio_outputs), (0, 2));
    graph.connect_audio(synth, NodeId::OUTPUT).unwrap();
    graph
        .connect(Connection::events(NodeId::INPUT, synth))
        .unwrap();
    graph.commit();
    let silent = run_graph(&mut processor, (2, BLOCK), 0.0, 2, &[]);
    assert!(silent[0].iter().all(|x| *x == 0.0));
    // MIDI 1.0 note-on: middle C at velocity 100.
    let played = run_graph(
        &mut processor,
        (2, BLOCK),
        0.0,
        8,
        &[Event {
            time: 0,
            kind: EventKind::Midi {
                port: 0,
                data: [0x90, 60, 100],
            },
        }],
    );
    let peak = nova::plugin::testing::peak(&played[0]);
    assert!(peak > 0.01, "the synth sounds: peak {peak}");
}
