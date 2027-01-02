//! Graphs processing audio and events: latency compensation, mixed channel counts,
//! bypass, long blocks, nesting, format changes, and the lock-free hand-over of rebuilt
//! sequences while an audio thread runs (which must never allocate).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use nova_alloc_check::{CheckingAllocator, assert_no_alloc};
use nova_graph::nodes::{Delay, FnNode, Gain};
use nova_graph::{
    Connection, Event, EventBuffer, EventKind, Graph, GraphConfig, GraphProcessor, Node, NodeId,
    NodeLayout, NoteTarget, ProcessContext,
};

#[global_allocator]
static ALLOCATOR: CheckingAllocator = CheckingAllocator;

const BLOCK: usize = 64;

fn graph(inputs: u32, outputs: u32) -> (Graph, GraphProcessor) {
    Graph::new(GraphConfig::new(48_000.0, BLOCK).with_channels(inputs, outputs))
}

/// Runs `frames` of `input` (channel-major) through the processor in blocks of `block`,
/// without allocating inside the processing, and returns the output channels and every
/// output event with its absolute time.
fn render(
    processor: &mut GraphProcessor,
    input: &[Vec<f32>],
    outputs: usize,
    frames: usize,
    block: usize,
    events: &[Event],
) -> (Vec<Vec<f32>>, Vec<(u32, EventKind)>) {
    let mut out = vec![vec![0.0; frames]; outputs];
    let mut out_events = Vec::new();
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    let mut block_in: Vec<Vec<f32>> = input.iter().map(|_| vec![0.0; block]).collect();
    let mut block_out = vec![vec![0.0; block]; outputs];
    let mut start = 0;
    while start < frames {
        let len = block.min(frames - start);
        for (to, from) in block_in.iter_mut().zip(input) {
            to[..len].copy_from_slice(&from[start..start + len]);
        }
        events_in.clear();
        for event in events {
            let time = event.time as usize;
            if (start..start + len).contains(&time) {
                events_in.push(Event {
                    time: (time - start) as u32,
                    kind: event.kind,
                });
            }
        }
        events_out.clear();
        assert_no_alloc(|| {
            processor.process_block(
                len,
                &block_in,
                &mut block_out,
                (&events_in, &mut events_out),
                None,
            )
        });
        for (to, from) in out.iter_mut().zip(&block_out) {
            to[start..start + len].copy_from_slice(&from[..len]);
        }
        for event in &events_out {
            out_events.push((event.time + start as u32, event.kind));
        }
        start += len;
    }
    (out, out_events)
}

fn impulse(frames: usize, at: usize) -> Vec<f32> {
    let mut samples = vec![0.0; frames];
    samples[at] = 1.0;
    samples
}

fn nonzero(samples: &[f32]) -> Vec<(usize, f32)> {
    samples
        .iter()
        .enumerate()
        .filter(|(_, x)| x.abs() > 1e-6)
        .map(|(i, x)| (i, *x))
        .collect()
}

fn note(time: u32, key: i16) -> Event {
    Event {
        time,
        kind: EventKind::NoteOn {
            note: NoteTarget::key(key),
            velocity: 1.0,
        },
    }
}

#[test]
fn parallel_paths_line_up_at_the_output_whatever_their_latency() {
    // input ─┬─ delay 37 ── delay 50 ─┬─ output   (87 samples)
    //        ├─ delay 20 × 0.5 ───────┤          (20, compensated by 67)
    //        └─ dry × 0.25 ───────────┘          (0, compensated by 87)
    let (mut graph, mut processor) = graph(1, 1);
    let a = graph.add_node(Delay::new(1, 37));
    let b = graph.add_node(Delay::new(1, 50));
    let c = graph.add_node(Delay::new(1, 20));
    let half = graph.add_node(Gain::new(1, 0.5));
    let quarter = graph.add_node(Gain::new(1, 0.25));
    for (from, to) in [
        (NodeId::INPUT, a),
        (a, b),
        (b, NodeId::OUTPUT),
        (NodeId::INPUT, c),
        (c, half),
        (half, NodeId::OUTPUT),
        (NodeId::INPUT, quarter),
        (quarter, NodeId::OUTPUT),
    ] {
        graph.connect_audio(from, to).unwrap();
    }
    assert_eq!(graph.commit(), 87);
    // Blocks that don't divide the delays, so the delay lines wrap mid-block.
    let (out, _) = render(&mut processor, &[impulse(400, 5)], 1, 400, 48, &[]);
    assert_eq!(nonzero(&out[0]), [(92, 1.75)]);
    assert_eq!(processor.latency(), 87);
}

#[test]
fn clearing_a_graph_wired_straight_through_silences_it() {
    let (mut graph, mut processor) = graph(1, 1);
    graph
        .connect(Connection::audio(NodeId::INPUT, 0, NodeId::OUTPUT, 0))
        .unwrap();
    graph.commit();
    let input = vec![vec![1.0; BLOCK]];
    let (out, _) = render(&mut processor, &input, 1, BLOCK, BLOCK, &[]);
    assert_eq!(out[0], input[0]);
    graph.clear();
    graph.commit();
    let (out, _) = render(&mut processor, &input, 1, BLOCK, BLOCK, &[]);
    assert_eq!(nonzero(&out[0]), vec![]);
}

/// A node that claims a latency (here far more than any real one, as a broken plugin
/// might) without delaying anything.
struct Claims(u32);

impl Node for Claims {
    fn layout(&self) -> NodeLayout {
        NodeLayout::audio(1, 1)
    }

    fn latency(&self) -> u32 {
        self.0
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        let (input, output) = context.io(0, 0);
        output.copy_from_slice(input);
    }
}

#[test]
fn a_latency_past_the_limit_is_compensated_only_up_to_it() {
    let config = GraphConfig::new(48_000.0, BLOCK)
        .with_channels(1, 1)
        .with_max_latency(100);
    let (mut graph, mut processor) = Graph::new(config);
    let liar = graph.add_node(Claims(u32::MAX));
    let also = graph.add_node(Claims(u32::MAX - 7));
    graph.connect_audio(NodeId::INPUT, liar).unwrap();
    graph.connect_audio(liar, also).unwrap();
    graph.connect_audio(also, NodeId::OUTPUT).unwrap();
    // The dry path beside them gets the compensation: 100 samples, not four billion.
    graph
        .connect(Connection::audio(NodeId::INPUT, 0, NodeId::OUTPUT, 0))
        .unwrap();
    assert_eq!(graph.commit(), 100);
    let (out, _) = render(&mut processor, &[impulse(256, 0)], 1, 256, BLOCK, &[]);
    assert_eq!(nonzero(&out[0]), vec![(0, 1.0), (100, 1.0)]);
    // Bypassed, the nodes delay by what the graph compensates for them.
    assert!(graph.set_bypassed(liar, true) && graph.set_bypassed(also, true));
    let (out, _) = render(&mut processor, &[impulse(256, 0)], 1, 256, BLOCK, &[]);
    assert_eq!(nonzero(&out[0]), vec![(100, 2.0)]);
}

#[test]
fn events_are_delayed_with_the_audio_they_belong_to() {
    // Notes reach the output both through a 30-sample lookahead node and directly: the
    // direct path is delayed by 30 so they arrive together, also across a block boundary.
    let (mut graph, mut processor) = graph(1, 1);
    let lookahead = graph.add_node(Delay::new(1, 30));
    graph.connect_audio(NodeId::INPUT, lookahead).unwrap();
    graph.connect_audio(lookahead, NodeId::OUTPUT).unwrap();
    graph
        .connect(Connection::events(NodeId::INPUT, NodeId::OUTPUT))
        .unwrap();
    let through = Connection::events(NodeId::INPUT, lookahead);
    graph.connect(through).unwrap();
    graph
        .connect(Connection::events(lookahead, NodeId::OUTPUT))
        .unwrap();
    assert_eq!(graph.commit(), 30);
    assert_eq!(
        graph.connection_delay(&Connection::events(NodeId::INPUT, NodeId::OUTPUT)),
        Some(30)
    );
    let (out, events) = render(
        &mut processor,
        &[impulse(200, 50)],
        1,
        200,
        BLOCK,
        &[note(50, 60)],
    );
    assert_eq!(nonzero(&out[0]), [(80, 1.0)]);
    let times: Vec<u32> = events.iter().map(|(time, _)| *time).collect();
    assert_eq!(
        times,
        [80, 80],
        "both copies of the note arrive with the audio"
    );
}

#[test]
fn mono_stereo_and_surround_nodes_mix_by_channel() {
    // A mono source fans out to both channels of a stereo gain; a 6-channel node's
    // channels 0 and 4 sum into the output's left channel.
    let (mut graph, mut processor) = graph(1, 2);
    let stereo = graph.add_node(Gain::new(2, 1.0));
    let surround = graph.add_node(FnNode::new(NodeLayout::audio(0, 6), |context| {
        for channel in 0..6 {
            context.output(channel).fill(channel as f32 * 0.1);
        }
    }));
    graph
        .connect(Connection::audio(NodeId::INPUT, 0, stereo, 0))
        .unwrap();
    graph
        .connect(Connection::audio(NodeId::INPUT, 0, stereo, 1))
        .unwrap();
    graph.connect_audio(stereo, NodeId::OUTPUT).unwrap();
    graph
        .connect(Connection::audio(surround, 0, NodeId::OUTPUT, 0))
        .unwrap();
    graph
        .connect(Connection::audio(surround, 4, NodeId::OUTPUT, 0))
        .unwrap();
    graph.commit();
    let (out, _) = render(&mut processor, &[vec![1.0; 16]], 2, 16, BLOCK, &[]);
    assert!(
        out[0].iter().all(|x| (x - 1.4).abs() < 1e-6),
        "{:?}",
        out[0]
    );
    assert!(out[1].iter().all(|x| *x == 1.0));
}

#[test]
fn a_bypassed_node_passes_its_input_on_time_and_bypass_needs_no_commit() {
    let (mut graph, mut processor) = graph(1, 1);
    let quiet = graph.add_node(Gain::new(1, 0.0));
    let lookahead = graph.add_node(Delay::new(1, 10));
    graph.connect_audio(NodeId::INPUT, quiet).unwrap();
    graph.connect_audio(quiet, lookahead).unwrap();
    graph.connect_audio(lookahead, NodeId::OUTPUT).unwrap();
    graph.commit();
    let (out, _) = render(&mut processor, &[impulse(64, 3)], 1, 64, BLOCK, &[]);
    assert!(nonzero(&out[0]).is_empty(), "gain 0 silences");
    assert!(graph.set_bypassed(quiet, true));
    assert!(graph.is_bypassed(quiet));
    let (out, _) = render(&mut processor, &[impulse(64, 3)], 1, 64, BLOCK, &[]);
    assert_eq!(nonzero(&out[0]), [(13, 1.0)]);
    // A bypassed node with latency still delays by it, so the graph's timing holds.
    graph.set_bypassed(lookahead, true);
    let (out, _) = render(&mut processor, &[impulse(64, 3)], 1, 64, BLOCK, &[]);
    assert_eq!(nonzero(&out[0]), [(13, 1.0)]);
}

#[test]
fn blocks_longer_than_the_maximum_are_processed_in_pieces_with_their_events() {
    let (mut graph, mut processor) = graph(1, 1);
    let lookahead = graph.add_node(Delay::new(1, 5));
    graph.connect_audio(NodeId::INPUT, lookahead).unwrap();
    graph.connect_audio(lookahead, NodeId::OUTPUT).unwrap();
    graph
        .connect(Connection::events(NodeId::INPUT, lookahead))
        .unwrap();
    graph
        .connect(Connection::events(lookahead, NodeId::OUTPUT))
        .unwrap();
    graph.commit();
    // One 300-frame block against a 64-frame maximum.
    let (out, events) = render(
        &mut processor,
        &[impulse(300, 200)],
        1,
        300,
        300,
        &[note(10, 1), note(130, 2), note(290, 3)],
    );
    assert_eq!(nonzero(&out[0]), [(205, 1.0)]);
    let times: Vec<u32> = events.iter().map(|(time, _)| *time).collect();
    assert_eq!(times, [15, 135, 295]);
}

#[test]
fn a_graph_runs_as_a_node_of_another_graph() {
    let (mut inner, inner_processor) = graph(2, 2);
    let gain = inner.add_node(Gain::new(2, 0.5));
    let lookahead = inner.add_node(Delay::new(2, 7));
    inner.connect_audio(NodeId::INPUT, gain).unwrap();
    inner.connect_audio(gain, lookahead).unwrap();
    inner.connect_audio(lookahead, NodeId::OUTPUT).unwrap();
    assert_eq!(inner.commit(), 7);

    let (mut outer, mut processor) = graph(2, 2);
    let nested = outer.add_node(inner_processor);
    assert_eq!(outer.node_info(nested).unwrap().latency, 7);
    outer.connect_audio(NodeId::INPUT, nested).unwrap();
    outer.connect_audio(nested, NodeId::OUTPUT).unwrap();
    outer
        .connect(Connection::audio(NodeId::INPUT, 0, NodeId::OUTPUT, 1))
        .unwrap();
    assert_eq!(outer.commit(), 7);
    let (out, _) = render(
        &mut processor,
        &[impulse(64, 0), vec![0.0; 64]],
        2,
        64,
        BLOCK,
        &[],
    );
    assert_eq!(nonzero(&out[0]), [(7, 0.5)]);
    assert_eq!(nonzero(&out[1]), [(7, 1.0)], "the dry path is compensated");
}

#[test]
fn prepare_changes_the_format_with_the_audio_stopped() {
    let (mut graph, mut processor) = graph(1, 1);
    let seen = Arc::new(AtomicUsize::new(0));
    let probe = {
        let seen = seen.clone();
        struct Probe(Arc<AtomicUsize>);
        impl Node for Probe {
            fn layout(&self) -> NodeLayout {
                NodeLayout::audio(1, 1)
            }
            fn prepare(&mut self, sample_rate: f64, max_block: usize) {
                self.0
                    .store(sample_rate as usize + max_block, Ordering::Relaxed);
            }
            fn process(&mut self, context: &mut ProcessContext<'_>) {
                let (input, output) = context.io(0, 0);
                output.copy_from_slice(input);
            }
        }
        Probe(seen)
    };
    let id = graph.add_node(probe);
    assert_eq!(seen.load(Ordering::Relaxed), 48_000 + BLOCK);
    graph.connect_audio(NodeId::INPUT, id).unwrap();
    graph.connect_audio(id, NodeId::OUTPUT).unwrap();
    graph.commit();
    graph.prepare(&mut processor, 96_000.0, 512).unwrap();
    assert_eq!(seen.load(Ordering::Relaxed), 96_000 + 512);
    assert_eq!(graph.config().max_block, 512);
    // 512-frame blocks now run in one piece.
    let (out, _) = render(&mut processor, &[impulse(512, 500)], 1, 512, 512, &[]);
    assert_eq!(nonzero(&out[0]), [(500, 1.0)]);
    // Another graph's processor is refused.
    let (_, mut other) = Graph::new(GraphConfig::new(48_000.0, 64));
    assert_eq!(
        graph.prepare(&mut other, 48_000.0, 64),
        Err(nova_graph::GraphError::ForeignProcessor)
    );
}

/// A node that records whether it was dropped on the audio thread.
struct Tracked {
    on_audio_thread: Arc<AtomicBool>,
    dropped_on_audio: Arc<AtomicBool>,
}

impl Node for Tracked {
    fn layout(&self) -> NodeLayout {
        NodeLayout::audio(1, 1)
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        AUDIO_THREAD.with(|flag| {
            if flag.load(Ordering::Relaxed) {
                self.on_audio_thread.store(true, Ordering::Relaxed);
            }
        });
        let (input, output) = context.io(0, 0);
        output.copy_from_slice(input);
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        if AUDIO_THREAD.with(|flag| flag.load(Ordering::Relaxed)) {
            self.dropped_on_audio.store(true, Ordering::Relaxed);
        }
    }
}

thread_local! {
    static AUDIO_THREAD: AtomicBool = const { AtomicBool::new(false) };
}

#[test]
fn edits_reach_a_running_audio_thread_without_it_allocating_or_freeing() {
    let (mut graph, mut processor) = Graph::new(
        GraphConfig::new(48_000.0, BLOCK)
            .with_channels(1, 1)
            .with_node_capacity(2)
            .with_queue_capacity(8),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let blocks = Arc::new(AtomicUsize::new(0));
    let audio = {
        let (stop, blocks) = (stop.clone(), blocks.clone());
        std::thread::spawn(move || {
            AUDIO_THREAD.with(|flag| flag.store(true, Ordering::Relaxed));
            let input = vec![vec![1.0_f32; BLOCK]];
            let mut output = vec![vec![0.0_f32; BLOCK]];
            let events_in = EventBuffer::default();
            let mut events_out = EventBuffer::default();
            while !stop.load(Ordering::Relaxed) {
                // Any allocation or free in here aborts the test process.
                assert_no_alloc(|| {
                    processor.process_block(
                        BLOCK,
                        &input,
                        &mut output,
                        (&events_in, &mut events_out),
                        None,
                    )
                });
                blocks.fetch_add(1, Ordering::Relaxed);
                std::thread::yield_now();
            }
            AUDIO_THREAD.with(|flag| flag.store(false, Ordering::Relaxed));
            processor
        })
    };
    let ran = Arc::new(AtomicBool::new(false));
    let dropped_on_audio = Arc::new(AtomicBool::new(false));
    let mut live = Vec::new();
    for round in 0..200 {
        let id = graph.add_node(Tracked {
            on_audio_thread: ran.clone(),
            dropped_on_audio: dropped_on_audio.clone(),
        });
        graph.connect_audio(NodeId::INPUT, id).unwrap();
        graph.connect_audio(id, NodeId::OUTPUT).unwrap();
        live.push(id);
        if round % 3 == 2 {
            // Grow past the table, then shrink back: tables, nodes and sequences all go
            // back and forth.
            for id in live.drain(..2) {
                graph.remove_node(id).unwrap();
            }
        }
        graph.commit();
        if round % 10 == 0 {
            let target = blocks.load(Ordering::Relaxed) + 2;
            while blocks.load(Ordering::Relaxed) < target {
                std::thread::yield_now();
            }
        }
    }
    let target = blocks.load(Ordering::Relaxed) + 4;
    while blocks.load(Ordering::Relaxed) < target || graph.pending_commands() > 0 {
        graph.poll();
        std::thread::yield_now();
    }
    stop.store(true, Ordering::Relaxed);
    let processor = audio.join().unwrap();
    graph.poll();
    assert!(ran.load(Ordering::Relaxed), "nodes ran on the audio thread");
    assert!(
        !dropped_on_audio.load(Ordering::Relaxed),
        "removed nodes are dropped on the main thread"
    );
    drop(processor);
}

#[test]
fn reset_clears_delay_lines_on_the_audio_thread() {
    let (mut graph, mut processor) = graph(1, 1);
    let lookahead = graph.add_node(Delay::new(1, 40));
    graph.connect_audio(NodeId::INPUT, lookahead).unwrap();
    graph.connect_audio(lookahead, NodeId::OUTPUT).unwrap();
    graph
        .connect(Connection::audio(NodeId::INPUT, 0, NodeId::OUTPUT, 0))
        .unwrap();
    graph.commit();
    // The impulse is inside both delay lines when the reset arrives.
    render(&mut processor, &[impulse(32, 10)], 1, 32, 32, &[]);
    graph.reset();
    let (out, _) = render(&mut processor, &[vec![0.0; 64]], 1, 64, BLOCK, &[]);
    assert!(nonzero(&out[0]).is_empty());
}

#[test]
fn a_bypass_crossfades_over_the_frames_the_graph_was_given() {
    let (mut graph, mut processor) = Graph::new(
        GraphConfig::new(48_000.0, BLOCK)
            .with_channels(1, 1)
            .with_bypass_fade(32),
    );
    let quiet = graph.add_node(Gain::new(1, 0.0));
    graph.connect_audio(NodeId::INPUT, quiet).unwrap();
    graph.connect_audio(quiet, NodeId::OUTPUT).unwrap();
    graph.commit();
    let ones = vec![vec![1.0_f32; 96]];
    let (out, _) = render(&mut processor, &ones, 1, 96, BLOCK, &[]);
    assert!(nonzero(&out[0]).is_empty(), "gain 0 silences");
    graph.set_bypassed(quiet, true);
    // 96 frames in blocks of 40: the fade spans a block boundary.
    let (out, _) = render(&mut processor, &ones, 1, 96, 40, &[]);
    for (i, x) in out[0][..32].iter().enumerate() {
        assert!((x - (i + 1) as f32 / 32.0).abs() < 1e-5, "{i}: {x}");
    }
    assert!(
        out[0][32..].iter().all(|x| *x == 1.0),
        "bypassed after the fade"
    );
    graph.set_bypassed(quiet, false);
    let (out, _) = render(&mut processor, &ones, 1, 96, BLOCK, &[]);
    for (i, x) in out[0][..32].iter().enumerate() {
        assert!((x - (31 - i) as f32 / 32.0).abs() < 1e-5, "{i}: {x}");
    }
    assert!(nonzero(&out[0][32..]).is_empty());
    // A rebuild in the middle of nothing doesn't fade: the state carries over.
    graph.add_node(Gain::new(1, 1.0));
    graph.commit();
    let (out, _) = render(&mut processor, &ones, 1, 64, BLOCK, &[]);
    assert!(nonzero(&out[0]).is_empty());
}

#[test]
fn audio_in_flight_in_delay_lines_survives_a_commit() {
    let (mut graph, mut processor) = graph(1, 1);
    let lookahead = graph.add_node(Delay::new(1, 40));
    graph.connect_audio(NodeId::INPUT, lookahead).unwrap();
    graph.connect_audio(lookahead, NodeId::OUTPUT).unwrap();
    graph
        .connect(Connection::audio(NodeId::INPUT, 0, NodeId::OUTPUT, 0))
        .unwrap();
    graph.commit();
    // The impulse is in the node and in the dry path's compensation line...
    render(&mut processor, &[impulse(32, 10)], 1, 32, 32, &[]);
    // ...when an unrelated edit rebuilds the sequence.
    let other = graph.add_node(Gain::new(1, 1.0));
    graph.connect_audio(NodeId::INPUT, other).unwrap();
    graph.commit();
    let (out, _) = render(&mut processor, &[vec![0.0; 64]], 1, 64, BLOCK, &[]);
    assert_eq!(nonzero(&out[0]), [(18, 2.0)], "both paths arrive together");
}

/// Passes audio through and claims whatever latency its handle holds, as a hosted plugin
/// whose latency changed would report it.
struct Reporting {
    latency: Arc<std::sync::atomic::AtomicU32>,
}

impl Node for Reporting {
    fn layout(&self) -> NodeLayout {
        NodeLayout::audio(1, 1)
    }

    fn latency(&self) -> u32 {
        self.latency.load(Ordering::Relaxed)
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        let (input, output) = context.io(0, 0);
        output.copy_from_slice(input);
    }
}

#[test]
fn a_latency_a_node_reports_while_running_is_compensated_at_the_next_commit() {
    let (mut graph, mut processor) = graph(1, 1);
    let latency = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let node = graph.add_node(Reporting {
        latency: latency.clone(),
    });
    graph.connect_audio(NodeId::INPUT, node).unwrap();
    graph.connect_audio(node, NodeId::OUTPUT).unwrap();
    let dry = Connection::audio(NodeId::INPUT, 0, NodeId::OUTPUT, 0);
    graph.connect(dry).unwrap();
    assert_eq!(graph.commit(), 0);
    render(&mut processor, &[vec![0.0; 64]], 1, 64, BLOCK, &[]);
    assert!(!graph.latency_changed());
    latency.store(16, Ordering::Relaxed);
    assert!(
        !graph.latency_changed(),
        "only once the audio thread has seen it"
    );
    render(&mut processor, &[vec![0.0; 64]], 1, 64, BLOCK, &[]);
    assert!(graph.latency_changed());
    assert_eq!(graph.commit(), 16);
    assert_eq!(graph.connection_delay(&dry), Some(16));
    assert_eq!(graph.node_info(node).unwrap().latency, 16);
    // The main thread's own figure stands until the node reports a new one.
    graph.set_latency(node, 5).unwrap();
    assert_eq!(graph.commit(), 5);
    render(&mut processor, &[vec![0.0; 64]], 1, 64, BLOCK, &[]);
    assert!(!graph.latency_changed());
    assert_eq!(graph.commit(), 5);
}

#[test]
fn a_layout_is_saved_as_text_and_restored_with_its_ids_bypass_and_connections() {
    use nova_graph::{GraphError, GraphLayout};
    let (mut graph, _processor) = graph(2, 2);
    let first = graph.add_node(Gain::new(2, 0.5));
    let gone = graph.add_node(Gain::new(2, 1.0));
    let second = graph.add_node(Delay::new(2, 8));
    graph.remove_node(gone).unwrap();
    graph.connect_audio(NodeId::INPUT, first).unwrap();
    graph.connect_audio(first, second).unwrap();
    graph
        .connect(Connection::audio(second, 1, NodeId::OUTPUT, 0))
        .unwrap();
    graph.set_bypassed(second, true);
    let layout = graph.layout(|id, info| format!("{}\nfor {id}", info.name));
    let text = layout.to_text();
    assert!(text.starts_with("nova-graph-layout 1\n"), "{text}");
    assert_eq!(GraphLayout::from_text(&text).unwrap(), layout);

    let (mut restored, _processor) = Graph::new(GraphConfig::new(48_000.0, BLOCK));
    let report = restored.restore_layout(&GraphLayout::from_text(&text).unwrap(), |node| {
        Some(if node.description.starts_with("gain") {
            Box::new(Gain::new(2, 0.5)) as Box<dyn Node>
        } else {
            Box::new(Delay::new(2, 8))
        })
    });
    assert!(report.is_complete(), "{report:?}");
    assert!(restored.contains(first) && restored.contains(second));
    assert!(!restored.contains(gone));
    assert!(restored.is_bypassed(second) && !restored.is_bypassed(first));
    let connections: Vec<Connection> = restored.connections().copied().collect();
    assert_eq!(connections, layout.connections);
    assert_eq!(restored.commit(), 8);
    // New nodes don't take a restored ID.
    let next = restored.add_node(Gain::new(2, 1.0));
    assert!(next.get() > second.get());
    assert_eq!(
        restored.add_boxed_with_id(first, Box::new(Gain::new(2, 1.0))),
        Err(GraphError::IdInUse(first))
    );

    // Leaving a node out reports it and the connections that needed it.
    let (mut partial, _processor) = Graph::new(GraphConfig::new(48_000.0, BLOCK));
    let report = partial.restore_layout(&layout, |node| {
        (node.id == first).then(|| Box::new(Gain::new(2, 0.5)) as Box<dyn Node>)
    });
    assert_eq!(report.missing_nodes, [second]);
    assert!(report.refused_nodes.is_empty());
    assert_eq!(report.refused_connections.len(), 3);
    assert!(
        report
            .refused_connections
            .iter()
            .all(|(_, error)| *error == GraphError::UnknownNode(second))
    );

    // A layout made in code can name a node the graph won't take: it is reported with
    // the reason, apart from the nodes the application made nothing for.
    let mut twice = layout.clone();
    twice.nodes.push(nova_graph::LayoutNode {
        id: NodeId::OUTPUT,
        description: "gain".into(),
        bypassed: false,
    });
    twice.nodes.push(twice.nodes[0].clone());
    let (mut refusing, _processor) = Graph::new(GraphConfig::new(48_000.0, BLOCK));
    let report = refusing.restore_layout(&twice, |_| {
        Some(Box::new(Gain::new(2, 0.5)) as Box<dyn Node>)
    });
    assert!(report.missing_nodes.is_empty());
    assert_eq!(
        report.refused_nodes,
        [
            (NodeId::OUTPUT, GraphError::ReservedNode),
            (first, GraphError::IdInUse(first)),
        ]
    );
    assert!(!report.is_complete());

    for bad in [
        "",
        "something else\n",
        "nova-graph-layout 1\nnode 1 on x\n",
        "nova-graph-layout 1\nnode 2 maybe x\n",
        "nova-graph-layout 1\naudio 0 0 2\n",
        "nova-graph-layout 1\nnode 2 on \\q\n",
        "nova-graph-layout 1\nnode 2 on a\nnode 2 on b\n",
        "nova-graph-layout 1\nwires 0 1\n",
        // IDs past the restorable range would leave nothing for later nodes.
        "nova-graph-layout 1\nnode 4294967295 on x\n",
        "nova-graph-layout 1\nnode 2147483648 on x\n",
    ] {
        assert!(GraphLayout::from_text(bad).is_err(), "{bad:?}");
    }
    let error = GraphLayout::from_text("nova-graph-layout 1\n\naudio x\n").unwrap_err();
    assert_eq!(error.line, 3);
    // The largest restorable ID still leaves room for the next node.
    let edge = format!(
        "nova-graph-layout 1\nnode {} on gain\n",
        nova_graph::MAX_RESTORED_ID
    );
    let (mut edged, _processor) = Graph::new(GraphConfig::new(48_000.0, BLOCK));
    let report = edged.restore_layout(&GraphLayout::from_text(&edge).unwrap(), |_| {
        Some(Box::new(Gain::new(2, 1.0)) as Box<dyn Node>)
    });
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(
        edged.add_node(Gain::new(2, 1.0)).get(),
        nova_graph::MAX_RESTORED_ID + 1
    );
}

#[test]
fn a_node_is_replaced_in_place_keeping_its_id_connections_and_bypass() {
    let (mut graph, mut processor) = graph(1, 1);
    let old = graph.add_node(Gain::new(1, 0.5));
    graph.connect_audio(NodeId::INPUT, old).unwrap();
    graph.connect_audio(old, NodeId::OUTPUT).unwrap();
    graph.commit();
    let (out, _) = render(&mut processor, &[vec![1.0; 64]], 1, 64, BLOCK, &[]);
    assert_eq!(out[0][63], 0.5);
    // A new node with latency: the same ID, still connected, compensated at the commit.
    let refused = graph.replace_node(old, Box::new(Delay::new(1, 3))).unwrap();
    assert!(refused.is_empty());
    assert_eq!(graph.node_info(old).unwrap().latency, 3);
    assert_eq!(graph.commit(), 3);
    let (out, _) = render(&mut processor, &[impulse(64, 0)], 1, 64, BLOCK, &[]);
    assert_eq!(nonzero(&out[0]), [(3, 1.0)]);
    // A narrower node keeps what fits.
    let (mut stereo, _processor) =
        Graph::new(GraphConfig::new(48_000.0, BLOCK).with_channels(2, 2));
    let wide = stereo.add_node(Gain::new(2, 1.0));
    stereo.connect_audio(NodeId::INPUT, wide).unwrap();
    stereo.set_bypassed(wide, true);
    let refused = stereo
        .replace_node(wide, Box::new(Gain::new(1, 1.0)))
        .unwrap();
    assert_eq!(refused.len(), 1);
    assert!(stereo.is_bypassed(wide));
    assert!(
        stereo
            .replace_node(NodeId::INPUT, Box::new(Gain::new(1, 1.0)))
            .is_err()
    );
}

/// Scales its input and counts its process calls and live instances.
struct Counted {
    gain: f32,
    calls: Arc<AtomicUsize>,
    _alive: Arc<()>,
}

impl Node for Counted {
    fn layout(&self) -> NodeLayout {
        NodeLayout::audio(1, 1)
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let (input, output) = context.io(0, 0);
        for (y, x) in output.iter_mut().zip(input) {
            *y = x * self.gain;
        }
    }
}

fn faded(from: f32, to: f32, frames: usize) -> impl Fn(usize) -> f32 {
    move |i| {
        let mix = ((i + 1) as f32 / frames as f32).min(1.0);
        from * (1.0 - mix) + to * mix
    }
}

#[test]
fn a_commit_fade_crossfades_a_replaced_node_and_drops_it_after_the_fade() {
    let (mut graph, mut processor) = Graph::new(
        GraphConfig::new(48_000.0, BLOCK)
            .with_channels(1, 1)
            .with_commit_fade(32),
    );
    let (calls, alive) = (Arc::new(AtomicUsize::new(0)), Arc::new(()));
    let node = graph.add_node(Counted {
        gain: 0.5,
        calls: calls.clone(),
        _alive: alive.clone(),
    });
    graph.connect_audio(NodeId::INPUT, node).unwrap();
    graph.connect_audio(node, NodeId::OUTPUT).unwrap();
    graph.commit();
    let ones = vec![vec![1.0_f32; 64]];
    let (out, _) = render(&mut processor, &ones, 1, 64, BLOCK, &[]);
    // The first commit fades the new node in too (at its output only).
    let expected = faded(0.0, 0.5, 32);
    for (i, x) in out[0].iter().enumerate() {
        assert!((x - expected(i)).abs() < 1e-5, "{i}: {x}");
    }
    graph
        .replace_node(node, Box::new(Gain::new(1, 1.0)))
        .unwrap();
    graph.commit();
    // 64 frames in blocks of 20: the crossfade spans block boundaries.
    let (out, _) = render(&mut processor, &ones, 1, 64, 20, &[]);
    let expected = faded(0.5, 1.0, 32);
    for (i, x) in out[0].iter().enumerate() {
        assert!((x - expected(i)).abs() < 1e-5, "{i}: {x}");
    }
    // Faded out: the old node no longer runs, and the next poll drops it.
    let before = calls.load(Ordering::Relaxed);
    let (out, _) = render(&mut processor, &ones, 1, 64, BLOCK, &[]);
    assert!(out[0].iter().all(|x| *x == 1.0));
    assert_eq!(calls.load(Ordering::Relaxed), before);
    assert_eq!(Arc::strong_count(&alive), 2);
    graph.poll();
    assert!(graph.is_leaving(node), "the audio thread still holds it");
    render(&mut processor, &ones, 1, 64, BLOCK, &[]);
    graph.poll();
    assert_eq!(Arc::strong_count(&alive), 1, "dropped on the main thread");
    assert!(!graph.is_leaving(node));
    assert_eq!(graph.nodes().count(), 3);
}

#[test]
fn a_removed_node_is_leaving_until_the_audio_thread_hands_it_back() {
    for fade in [0, 16] {
        let (mut graph, mut processor) = Graph::new(
            GraphConfig::new(48_000.0, BLOCK)
                .with_channels(1, 1)
                .with_commit_fade(fade),
        );
        let node = graph.add_node(Gain::new(1, 0.5));
        graph.connect_audio(NodeId::INPUT, node).unwrap();
        graph.connect_audio(node, NodeId::OUTPUT).unwrap();
        graph.commit();
        let ones = vec![vec![1.0_f32; 64]];
        render(&mut processor, &ones, 1, 64, BLOCK, &[]);
        assert!(!graph.is_leaving(node), "fade {fade}: it is in the graph");

        graph.remove_node(node).unwrap();
        graph.commit();
        // However often the main thread looks while no audio runs.
        for _ in 0..3 {
            graph.poll();
            assert!(graph.is_leaving(node), "fade {fade}");
        }
        // The fade (if any), the commit that follows it, and the removal.
        for _ in 0..3 {
            render(&mut processor, &ones, 1, 64, BLOCK, &[]);
            graph.poll();
        }
        assert!(!graph.is_leaving(node), "fade {fade}");
        assert!(!graph.is_leaving(NodeId::OUTPUT));
    }
}

/// Edits that send the audio thread nothing still free what it handed back, so
/// `is_leaving` is as current as the last edit.
#[test]
fn edits_that_send_nothing_bring_is_leaving_up_to_date() {
    let edits: [fn(&mut Graph, NodeId); 2] = [
        |graph, other| assert!(graph.disconnect_node(other)),
        |graph, other| graph.set_latency(other, 5).unwrap(),
    ];
    for (n, edit) in edits.into_iter().enumerate() {
        let (mut graph, mut processor) =
            Graph::new(GraphConfig::new(48_000.0, BLOCK).with_channels(1, 1));
        let node = graph.add_node(Gain::new(1, 0.5));
        let other = graph.add_node(Gain::new(1, 1.0));
        graph.connect_audio(NodeId::INPUT, other).unwrap();
        graph.commit();
        let ones = vec![vec![1.0_f32; 64]];
        render(&mut processor, &ones, 1, 64, BLOCK, &[]);
        graph.remove_node(node).unwrap();
        graph.commit();
        render(&mut processor, &ones, 1, 64, BLOCK, &[]);
        assert!(graph.is_leaving(node), "edit {n}: nothing has looked yet");
        edit(&mut graph, other);
        assert!(!graph.is_leaving(node), "edit {n}");
    }
}

#[test]
fn a_commit_fade_fades_connections_in_and_out_and_a_removed_node_out() {
    let (mut graph, mut processor) = Graph::new(
        GraphConfig::new(48_000.0, BLOCK)
            .with_channels(1, 1)
            .with_commit_fade(16),
    );
    let dry = Connection::audio(NodeId::INPUT, 0, NodeId::OUTPUT, 0);
    graph.connect(dry).unwrap();
    graph.commit();
    let ones = vec![vec![1.0_f32; 64]];
    render(&mut processor, &ones, 1, 64, BLOCK, &[]);
    // Dry out, a quieter path in, in one commit.
    let quiet = graph.add_node(Gain::new(1, 0.25));
    graph.disconnect(&dry);
    graph.connect_audio(NodeId::INPUT, quiet).unwrap();
    graph.connect_audio(quiet, NodeId::OUTPUT).unwrap();
    graph.commit();
    let (out, _) = render(&mut processor, &ones, 1, 64, BLOCK, &[]);
    let expected = faded(1.0, 0.25, 16);
    for (i, x) in out[0].iter().enumerate() {
        assert!((x - expected(i)).abs() < 1e-5, "{i}: {x}");
    }
    // A removed node fades out rather than stopping.
    graph.remove_node(quiet).unwrap();
    graph.commit();
    let (out, _) = render(&mut processor, &ones, 1, 64, BLOCK, &[]);
    let expected = faded(0.25, 0.0, 16);
    for (i, x) in out[0].iter().enumerate() {
        assert!((x - expected(i)).abs() < 1e-5, "{i}: {x}");
    }
    // A removed connection running against an added one (a -> b out, b -> a in) can't
    // fade without a loop: the output dips to silence and the new wiring comes in (here
    // silent: nothing feeds b).
    let a = graph.add_node(Gain::new(1, 1.0));
    let b = graph.add_node(Gain::new(1, 0.5));
    graph.connect_audio(NodeId::INPUT, a).unwrap();
    graph.connect(Connection::audio(a, 0, b, 0)).unwrap();
    graph.connect_audio(b, NodeId::OUTPUT).unwrap();
    graph.commit();
    render(&mut processor, &ones, 1, 64, BLOCK, &[]);
    let (out, _) = render(&mut processor, &ones, 1, 64, BLOCK, &[]);
    assert!(out[0].iter().all(|x| *x == 0.5), "{:?}", out[0]);
    graph.disconnect(&Connection::audio(a, 0, b, 0));
    graph.connect(Connection::audio(b, 0, a, 0)).unwrap();
    graph.commit();
    let (out, _) = render(&mut processor, &ones, 1, 64, BLOCK, &[]);
    let expected = faded(0.5, 0.0, 16);
    for (i, x) in out[0].iter().enumerate() {
        assert!((x - expected(i)).abs() < 1e-5, "{i}: {x}");
    }
    let (out, _) = render(&mut processor, &ones, 1, 64, BLOCK, &[]);
    assert!(out[0].iter().all(|x| *x == 0.0), "{:?}", out[0]);
}

#[test]
fn reordering_two_nodes_dips_the_output_instead_of_clicking() {
    let (mut graph, mut processor) = Graph::new(
        GraphConfig::new(48_000.0, BLOCK)
            .with_channels(1, 1)
            .with_commit_fade(16),
    );
    let a = graph.add_node(Gain::new(1, 1.0));
    let b = graph.add_node(Gain::new(1, 0.5));
    graph.connect_audio(NodeId::INPUT, a).unwrap();
    graph.connect(Connection::audio(a, 0, b, 0)).unwrap();
    graph.connect_audio(b, NodeId::OUTPUT).unwrap();
    graph.commit();
    let ones = vec![vec![1.0_f32; 256]];
    render(&mut processor, &ones, 1, 256, BLOCK, &[]);
    // b before a: the same level once it has come in again.
    graph.disconnect(&Connection::audio(NodeId::INPUT, 0, a, 0));
    graph.disconnect(&Connection::audio(a, 0, b, 0));
    graph.disconnect(&Connection::audio(b, 0, NodeId::OUTPUT, 0));
    graph.connect_audio(NodeId::INPUT, b).unwrap();
    graph.connect(Connection::audio(b, 0, a, 0)).unwrap();
    graph.connect_audio(a, NodeId::OUTPUT).unwrap();
    graph.commit();
    let (out, _) = render(&mut processor, &ones, 1, 256, BLOCK, &[]);
    let out = &out[0];
    let most = 0.5 / 16.0 + 1e-5;
    let mut previous = 0.5;
    for (i, x) in out.iter().enumerate() {
        assert!(
            (x - previous).abs() <= most,
            "a jump at {i}: {previous} -> {x}"
        );
        previous = *x;
    }
    assert_eq!(out[15], 0.0, "silent between the two wirings");
    assert!(out[BLOCK + 16..].iter().all(|x| *x == 0.5), "{out:?}");
}

#[test]
fn a_commit_fade_keeps_latency_compensation_and_graph_latency() {
    let (mut graph, mut processor) = Graph::new(
        GraphConfig::new(48_000.0, BLOCK)
            .with_channels(1, 1)
            .with_commit_fade(8),
    );
    let slow = graph.add_node(Delay::new(1, 20));
    graph.connect_audio(NodeId::INPUT, slow).unwrap();
    graph.connect_audio(slow, NodeId::OUTPUT).unwrap();
    assert_eq!(graph.commit(), 20);
    render(&mut processor, &[vec![0.0; 64]], 1, 64, BLOCK, &[]);
    // The replacement has no latency; the old one fades out without holding the graph's
    // latency up.
    graph
        .replace_node(slow, Box::new(Gain::new(1, 1.0)))
        .unwrap();
    assert_eq!(graph.commit(), 0);
    let (out, _) = render(&mut processor, &[impulse(64, 30)], 1, 64, BLOCK, &[]);
    assert_eq!(nonzero(&out[0]), [(30, 1.0)]);
}
