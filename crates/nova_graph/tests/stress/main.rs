//! Stress and property tests: random topologies, edits while audio runs, commits that must
//! not glitch, and random (also invalid) edit sequences. Each is checked against a
//! sample-by-sample reference model of what the graph promises, kept here apart from the
//! graph's own block-based code.
//!
//! Every test draws from a seeded generator. `NOVA_GRAPH_SEED` sets the first case's seed
//! and `NOVA_GRAPH_CASES` the number of cases (case `n` runs seed + n). A failing case
//! prints its seed; `NOVA_GRAPH_SEED=<seed> NOVA_GRAPH_CASES=1` replays it alone.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    reason = "test helpers fail by panicking and report by printing, as the tests calling \
              them do (clippy.toml exempts only the tests)"
)]

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use nova_alloc_check::{CheckingAllocator, assert_no_alloc};
use nova_graph::nodes::{Delay, Gain};
use nova_graph::{
    Connection, Event, EventBuffer, EventKind, Graph, GraphConfig, GraphError, GraphLayout,
    GraphProcessor, MAX_RESTORED_ID, Node, NodeId, NodeLayout, NoteTarget, Pin, Port,
    ProcessContext,
};

mod model;
mod reference;

use model::*;
use reference::*;

#[global_allocator]
static ALLOCATOR: CheckingAllocator = CheckingAllocator;

/// Runs `default` cases (or `NOVA_GRAPH_CASES`), seeded from `NOVA_GRAPH_SEED` onwards.
fn cases(default: usize, mut case: impl FnMut(u64)) {
    let env = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let seed = env("NOVA_GRAPH_SEED").map_or(0x6e6f_7661, |value| {
        let parsed = match value.strip_prefix("0x") {
            Some(hex) => u64::from_str_radix(hex, 16),
            None => value.parse(),
        };
        parsed.expect("NOVA_GRAPH_SEED is a number")
    });
    let count = env("NOVA_GRAPH_CASES").map_or(default, |value| {
        value.parse().expect("NOVA_GRAPH_CASES is a number")
    });
    for n in 0..count as u64 {
        let seed = seed.wrapping_add(n);
        let _report = SeedReport(seed);
        case(seed);
    }
}

/// Names the failing case's seed when a check panics.
struct SeedReport(u64);

impl Drop for SeedReport {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "failing case: NOVA_GRAPH_SEED={} NOVA_GRAPH_CASES=1",
                self.0
            );
        }
    }
}

fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// SplitMix64: small, seedable, and allocation-free (it also runs on the audio thread).
#[derive(Clone)]
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        mix(self.0)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    fn range(&mut self, low: u32, high: u32) -> u32 {
        low + self.below((high - low + 1) as usize) as u32
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

/// Graph input sample `t` of `channel`: noise in multiples of 1/256, so that sums and
/// power-of-two gains stay exact in f32 and the reference agrees to the bit in practice.
fn input_sample(salt: u64, t: u64, channel: usize) -> f32 {
    let h = mix(salt ^ t.wrapping_mul(0x2545_f491_4f6c_dd1d) ^ (channel as u64) << 56);
    ((h % 513) as i32 - 256) as f32 / 256.0
}

/// A note at input sample `t` now and then, identified by its time.
fn input_event(salt: u64, t: u64) -> Option<i32> {
    mix(salt.rotate_left(17) ^ t.wrapping_mul(0x9e37_79b9))
        .is_multiple_of(37)
        .then_some(t as i32)
}

fn note(time: u32, id: i32) -> Event {
    Event {
        time,
        kind: EventKind::NoteOn {
            note: NoteTarget {
                port: 0,
                channel: 0,
                key: id.rem_euclid(128) as i16,
                note_id: id,
            },
            velocity: 1.0,
        },
    }
}

fn note_id(event: &Event) -> i32 {
    match event.kind {
        EventKind::NoteOn { note, .. } => note.note_id,
        other => panic!("only notes travel in these graphs, got {other:?}"),
    }
}

/// Any node ID, also ones the graph never handed out (only layouts can name those).
fn node_id(number: u32) -> NodeId {
    GraphLayout::from_text(&format!("nova-graph-layout 1\nevents {number} 0\n"))
        .unwrap()
        .connections[0]
        .source
        .node
}

#[test]
fn every_path_of_a_random_graph_arrives_at_the_reported_latency_with_its_gain() {
    cases(100, |seed| {
        let mut rng = Rng(seed);
        let config = random_config(&mut rng);
        let (mut shadow, mut processor) = random_graph(&mut rng, config);
        // Bypass keeps a node's timing but changes its gain and channel mapping.
        for id in shadow.node_ids() {
            if rng.chance(20) {
                shadow.set_bypassed(id, true);
            }
        }
        let latency = shadow.commit() as usize;
        let topology = shadow.staged.clone();
        let outputs = config.outputs as usize;
        // The offline reference: the gain from each input channel to each output channel,
        // summed over every path, and the number of event paths.
        let order = topology.order();
        let mut gains: BTreeMap<NodeId, Vec<Vec<f64>>> = BTreeMap::new();
        let mut event_paths: BTreeMap<NodeId, usize> = BTreeMap::new();
        for id in &order {
            let layout = topology.layout(*id).unwrap();
            let mut inputs = vec![vec![0.0; config.inputs as usize]; layout.audio_inputs as usize];
            let mut arriving = 0;
            for c in topology.incoming(*id) {
                match (c.source.port, c.destination.port) {
                    (Port::Audio(from), Port::Audio(to)) => {
                        let source = &gains[&c.source.node][from as usize];
                        for (sum, gain) in inputs[to as usize].iter_mut().zip(source) {
                            *sum += gain;
                        }
                    }
                    _ => arriving += event_paths[&c.source.node],
                }
            }
            let (outputs, events) = match *id {
                NodeId::INPUT => (
                    (0..config.inputs as usize)
                        .map(|c| {
                            (0..config.inputs as usize)
                                .map(|i| f64::from(u8::from(i == c)))
                                .collect()
                        })
                        .collect(),
                    1,
                ),
                NodeId::OUTPUT => (inputs, arriving),
                _ => {
                    let node = &topology.nodes[id];
                    let spec = node.spec;
                    let silent = vec![0.0; config.inputs as usize];
                    let outputs = (0..spec.outputs as usize)
                        .map(|o| {
                            if node.bypass.get() {
                                inputs.get(o).cloned().unwrap_or(silent.clone())
                            } else if inputs.is_empty() {
                                silent.clone()
                            } else {
                                inputs[o % inputs.len()]
                                    .iter()
                                    .map(|x| x * f64::from(spec.gain))
                                    .collect()
                            }
                        })
                        .collect();
                    let passes = spec.event_input && spec.event_output;
                    (outputs, if passes { arriving } else { 0 })
                }
            };
            gains.insert(*id, outputs);
            event_paths.insert(*id, events);
        }
        let at = rng.below(100);
        let frames = at + latency + 2 * config.max_block + 40;
        let longest = 3 * config.max_block;
        let mut input = vec![vec![0.0_f32; longest]; config.inputs as usize];
        let mut output = vec![vec![0.0_f32; longest]; outputs];
        let mut events_in = EventBuffer::default();
        let mut events_out = EventBuffer::default();
        // The gain from each graph input to each output, by output.
        let output_gains = &gains[&NodeId::OUTPUT];
        for channel in 0..config.inputs as usize {
            let mut heard = vec![Vec::new(); outputs];
            let mut notes = Vec::new();
            let mut start = 0;
            while start < frames {
                // Blocks up to three times the maximum, so some are split into pieces.
                let len = (1 + rng.below(longest)).min(frames - start);
                for (c, samples) in input.iter_mut().enumerate() {
                    for (i, x) in samples[..len].iter_mut().enumerate() {
                        *x = if c == channel && start + i == at {
                            1.0
                        } else {
                            0.0
                        };
                    }
                }
                events_in.clear();
                if channel == 0 && (start..start + len).contains(&at) {
                    events_in.push(note((at - start) as u32, 1));
                }
                events_out.clear();
                assert_no_alloc(|| {
                    processor.process_block(
                        len,
                        &input,
                        &mut output,
                        (&events_in, &mut events_out),
                        None,
                    )
                });
                for (heard, samples) in heard.iter_mut().zip(&output) {
                    heard.extend_from_slice(&samples[..len]);
                }
                notes.extend(events_out.iter().map(|e| start + e.time as usize));
                start += len;
            }
            for (o, (samples, input_gains)) in heard.iter().zip(output_gains).enumerate() {
                let gain = input_gains[channel];
                for (i, x) in samples.iter().enumerate() {
                    let expected = if i == at + latency { gain } else { 0.0 };
                    assert!(
                        (f64::from(*x) - expected).abs() <= 1e-5 * expected.abs().max(1.0),
                        "input {channel} to output {o}: sample {i} is {x}, expected {expected} \
                         (impulse at {at}, latency {latency})"
                    );
                }
            }
            if channel == 0 {
                let paths = event_paths[&NodeId::OUTPUT];
                assert_eq!(
                    notes,
                    vec![at + latency; paths],
                    "every event path, on time"
                );
            }
        }
    });
}

/// What happened at a step of a random edit script.
#[derive(Debug, PartialEq)]
enum Applied {
    Edit,
    Commit,
    Reset,
}

const MAX_NODES: usize = 8;

/// One random edit, valid or not, applied to the graph and the model alike.
fn random_edit(rng: &mut Rng, shadow: &mut Shadow) -> Applied {
    let ids = shadow.node_ids();
    let any = |rng: &mut Rng| (!ids.is_empty()).then(|| rng.pick(&ids));
    match rng.below(100) {
        0..15 if ids.len() < MAX_NODES => {
            shadow.add(Spec::random(rng));
            if rng.chance(70) {
                let c = random_connection(rng, &shadow.staged, false);
                let _ = shadow.connect(c);
            }
        }
        15..22 => {
            if let Some(id) = any(rng) {
                shadow.remove(id).unwrap();
            }
        }
        22..29 => {
            if let Some(id) = any(rng) {
                shadow.replace(id, Spec::random(rng)).unwrap();
            }
        }
        29..52 => {
            let backwards = rng.chance(15);
            let c = random_connection(rng, &shadow.staged, backwards);
            let _ = shadow.connect(c);
        }
        52..55 => {
            let ids = shadow.staged.ids();
            let _ = shadow.connect_audio(rng.pick(&ids), rng.pick(&ids));
        }
        55..64 => {
            let connections: Vec<Connection> = shadow.staged.connections.iter().copied().collect();
            if !connections.is_empty() {
                shadow.disconnect(&rng.pick(&connections));
            }
        }
        64..66 => {
            if let Some(id) = any(rng) {
                shadow.disconnect_node(id);
            }
        }
        66..78 => {
            if let Some(id) = any(rng) {
                let bypassed = shadow.graph.is_bypassed(id);
                shadow.set_bypassed(id, !bypassed);
            }
        }
        78..81 => {
            shadow.graph.reset();
            return Applied::Reset;
        }
        _ => {
            shadow.commit();
            return Applied::Commit;
        }
    }
    shadow.check();
    Applied::Edit
}

#[test]
fn edits_at_random_block_boundaries_follow_the_reference_and_settle_to_a_fresh_render() {
    cases(60, |seed| {
        let mut rng = Rng(seed);
        let config = random_config(&mut rng);
        let (mut shadow, mut processor) = random_graph(&mut rng, config);
        shadow.commit();
        let salt = mix(seed);
        let longest = 2 * config.max_block + 5;
        let mut stream = Stream::new(salt, &config, longest);
        let mut sim = Sim::new(&shadow.staged, salt, 0);
        let inputs = config.inputs as usize;
        for block in 0..80 {
            if rng.chance(40) {
                for _ in 0..rng.range(1, 4) {
                    match random_edit(&mut rng, &mut shadow) {
                        Applied::Commit => sim.commit(&shadow.staged),
                        Applied::Reset => sim.reset(),
                        Applied::Edit => {}
                    }
                }
            }
            shadow.graph.poll();
            let frames = 1 + rng.below(longest);
            let start = stream.time;
            let got = stream.block(&mut processor, frames);
            let expected = sim.block(frames, inputs);
            assert_matches(&format!("block {block}"), start, got, expected);
        }
        // With the edits over, the graph must sound like the final topology rendered from
        // scratch once its latency has passed, whatever came before.
        let latency = shadow.commit() as usize;
        sim.commit(&shadow.staged);
        assert_eq!(sim.latency as usize, latency, "the reference's latency");
        let mut settled = 0;
        while settled < latency + config.max_block {
            let frames = 1 + rng.below(longest);
            let start = stream.time;
            let got = stream.block(&mut processor, frames);
            let expected = sim.block(frames, inputs);
            assert_matches("settling", start, got, expected);
            settled += frames;
        }
        let start = stream.time;
        let mut fresh = fresh_render(&shadow.staged, salt, start, latency, inputs);
        for _ in 0..6 {
            let frames = 1 + rng.below(longest);
            let start = stream.time;
            let got = stream.block(&mut processor, frames);
            let expected = fresh.block(frames, inputs);
            assert_matches("against a fresh render", start, got, expected);
        }
    });
}

/// The reference for `topology` from scratch, run up to `start` from silence one latency
/// earlier: from `start` on, every output sample depends only on input it has seen.
fn fresh_render(topology: &Topology, salt: u64, start: u64, latency: usize, inputs: usize) -> Sim {
    let mut fresh = Sim::new(topology, salt, start.saturating_sub(latency as u64 + 1));
    let warmup = (start - fresh.time) as usize;
    fresh.block(warmup, inputs);
    fresh
}

/// One edit that leaves the output and everything feeding it alone: nodes and connections
/// off the output's path, bypass and latency of nodes off it, and commits.
fn neutral_edit(rng: &mut Rng, shadow: &mut Shadow) {
    let cone = shadow.staged.output_cone();
    let off: Vec<NodeId> = shadow
        .node_ids()
        .into_iter()
        .filter(|id| !cone.contains_key(id))
        .collect();
    let sources: Vec<NodeId> = shadow
        .staged
        .ids()
        .into_iter()
        .filter(|id| *id != NodeId::OUTPUT)
        .collect();
    match (rng.below(10), off.is_empty()) {
        (0 | 1, _) if shadow.staged.nodes.len() < MAX_NODES => {
            let id = shadow.add(Spec::random(rng));
            if rng.chance(70) {
                let source = rng.pick(&sources);
                let c = connection_between(rng, &shadow.staged, source, id);
                let _ = shadow.connect(c);
            }
        }
        (2, false) => {
            shadow.remove(rng.pick(&off)).unwrap();
        }
        (3, false) => {
            shadow.replace(rng.pick(&off), Spec::random(rng)).unwrap();
        }
        (4, false) => {
            let (source, destination) = (rng.pick(&sources), rng.pick(&off));
            let c = connection_between(rng, &shadow.staged, source, destination);
            let _ = shadow.connect(c);
        }
        (5, _) => {
            let into_off: Vec<Connection> = shadow
                .staged
                .connections
                .iter()
                .filter(|c| !cone.contains_key(&c.destination.node))
                .copied()
                .collect();
            if !into_off.is_empty() {
                shadow.disconnect(&rng.pick(&into_off));
            }
        }
        (6, false) => {
            let id = rng.pick(&off);
            let bypassed = shadow.graph.is_bypassed(id);
            shadow.set_bypassed(id, !bypassed);
        }
        (7, false) => {
            shadow
                .set_latency(rng.pick(&off), rng.pick(&LATENCIES))
                .unwrap();
        }
        (8, false) => {
            shadow.disconnect_node(rng.pick(&off));
        }
        _ => {
            // Also a commit with nothing to send.
            shadow.commit();
            shadow.commit();
        }
    }
    shadow.check();
    assert!(
        shadow.staged.output_cone() == cone,
        "the edit was meant to stay off the output's path"
    );
}

#[test]
fn edits_off_the_output_path_leave_the_output_bit_identical() {
    cases(60, |seed| {
        let mut rng = Rng(seed);
        let config = random_config(&mut rng);
        let (mut edited, mut processor) = random_graph(&mut rng.clone(), config);
        let (mut untouched, mut reference) = random_graph(&mut rng, config);
        let latency = edited.commit();
        assert_eq!(untouched.commit(), latency);
        let salt = mix(seed);
        let longest = 2 * config.max_block + 5;
        let mut stream = Stream::new(salt, &config, longest);
        let mut reference_stream = Stream::new(salt, &config, longest);
        for block in 0..60 {
            if rng.chance(50) {
                for _ in 0..rng.range(1, 3) {
                    neutral_edit(&mut rng, &mut edited);
                }
            }
            edited.graph.poll();
            let frames = 1 + rng.below(longest);
            let start = stream.time;
            let (audio, events) = stream.block(&mut processor, frames);
            let (expected, expected_events) = reference_stream.block(&mut reference, frames);
            for (c, (got, expected)) in audio.iter().zip(&expected).enumerate() {
                for (i, (x, y)) in got.iter().zip(expected).enumerate() {
                    assert!(
                        x.to_bits() == y.to_bits(),
                        "block {block}: output {c} at sample {} is {x}, uninterrupted {y}",
                        start + i as u64
                    );
                }
            }
            assert_eq!(events, expected_events, "block {block}: events");
            assert_eq!(edited.graph.latency(), latency);
        }
    });
}

#[test]
fn edits_while_an_audio_thread_runs_never_allocate_there_and_settle_to_a_fresh_render() {
    edits_while_an_audio_thread_runs(0);
}

/// With a commit fade, connections fade in and out, removed nodes fade out, and reversed
/// connections dip the output (the audio thread holds the commands behind the dip).
#[test]
fn faded_edits_while_an_audio_thread_runs_never_allocate_there_and_settle_to_a_fresh_render() {
    edits_while_an_audio_thread_runs(16);
}

fn edits_while_an_audio_thread_runs(commit_fade: usize) {
    const WINDOW: usize = 1024;
    cases(8, |seed| {
        let mut rng = Rng(seed);
        // Small queues, so commands wait on the main thread and garbage backs up.
        let config = random_config(&mut rng)
            .with_queue_capacity(8)
            .with_commit_fade(commit_fade);
        let (mut shadow, processor) = random_graph(&mut rng, config);
        shadow.commit();
        let salt = mix(seed);
        let longest = 2 * config.max_block + 5;
        let inputs = config.inputs as usize;
        let outputs = config.outputs as usize;
        let time = Arc::new(AtomicU64::new(0));
        let record = Arc::new(AtomicBool::new(false));
        let audio = {
            let (time, record) = (time.clone(), record.clone());
            std::thread::spawn(move || {
                let mut processor = processor;
                let mut stream = Stream::new(salt, &config, longest);
                let mut rng = Rng(salt);
                let mut recorded = vec![vec![0.0_f32; WINDOW]; outputs];
                let mut notes: Vec<(u64, i32)> = Vec::with_capacity(PENDING_EVENTS);
                let mut from = None;
                loop {
                    let finished = assert_no_alloc(|| {
                        if from.is_none() && record.load(Ordering::Acquire) {
                            from = Some(stream.time);
                        }
                        let start = stream.time;
                        let frames = 1 + rng.below(longest);
                        stream.process(&mut processor, frames);
                        let Some(from) = from else {
                            return false;
                        };
                        for (to, samples) in recorded.iter_mut().zip(&stream.outputs) {
                            for (i, x) in samples[..frames].iter().enumerate() {
                                if let Some(slot) = to.get_mut((start - from) as usize + i) {
                                    *slot = *x;
                                }
                            }
                        }
                        for event in &stream.events_out {
                            let at = start + u64::from(event.time);
                            if at < from + WINDOW as u64 && notes.len() < notes.capacity() {
                                notes.push((at, note_id(event)));
                            }
                        }
                        stream.time >= from + WINDOW as u64
                    });
                    time.store(stream.time, Ordering::Release);
                    if finished {
                        break;
                    }
                    std::thread::yield_now();
                }
                (processor, from.unwrap(), recorded, notes)
            })
        };
        let wait_for = |shadow: &mut Shadow, frames: u64| {
            let target = time.load(Ordering::Acquire) + frames;
            while time.load(Ordering::Acquire) < target {
                shadow.graph.poll();
                std::thread::yield_now();
            }
        };
        for _ in 0..150 {
            random_edit(&mut rng, &mut shadow);
            if rng.chance(15) {
                wait_for(&mut shadow, rng.below(3 * longest) as u64);
            }
        }
        let latency = shadow.commit() as usize;
        while shadow.graph.pending_commands() > 0 {
            shadow.graph.poll();
            std::thread::yield_now();
        }
        // The block after the last command was queued takes it (after a dip, the block
        // after that); then the fades and the latency pass.
        wait_for(&mut shadow, (3 * longest + commit_fade + latency) as u64);
        record.store(true, Ordering::Release);
        while !audio.is_finished() {
            shadow.graph.poll();
            std::thread::yield_now();
        }
        let (processor, from, recorded, notes) = audio.join().unwrap();
        shadow.graph.poll();
        let mut fresh = fresh_render(&shadow.staged, salt, from, latency, inputs);
        let expected = fresh.block(WINDOW, inputs);
        assert_matches(
            "recorded on the audio thread",
            from,
            (recorded, notes),
            expected,
        );
        drop(processor);
    });
}

/// Any ID: a node's, the graph's own, a removed one, one never handed out, or one past
/// the largest a layout may restore.
fn random_id(rng: &mut Rng, shadow: &Shadow, removed: &[NodeId]) -> NodeId {
    let ids = shadow.node_ids();
    match rng.below(20) {
        0..12 if !ids.is_empty() => rng.pick(&ids),
        12 | 13 => NodeId::INPUT,
        14 | 15 => NodeId::OUTPUT,
        16 | 17 if !removed.is_empty() => rng.pick(removed),
        19 => node_id(rng.pick(&[MAX_RESTORED_ID, MAX_RESTORED_ID + 1, u32::MAX])),
        _ => node_id(shadow.next_id.saturating_add(rng.below(3) as u32)),
    }
}

/// Pins on any ports, existing or not, of either kind or mismatched.
fn random_pins(rng: &mut Rng, source: NodeId, destination: NodeId) -> Connection {
    match rng.below(10) {
        0..6 => Connection::audio(
            source,
            rng.below(5) as u32,
            destination,
            rng.below(5) as u32,
        ),
        6..9 => Connection::events(source, destination),
        _ => Connection {
            source: Pin {
                node: source,
                port: Port::Audio(0),
            },
            destination: Pin {
                node: destination,
                port: Port::Events,
            },
        },
    }
}

#[test]
fn random_edit_sequences_never_panic_and_refuse_exactly_the_invalid_edits() {
    cases(60, |seed| {
        let mut rng = Rng(seed);
        let bypass_fade = rng.pick(&[0, 0, 16]);
        let config = random_config(&mut rng)
            .with_node_capacity(2)
            .with_queue_capacity(8)
            .with_bypass_fade(bypass_fade);
        let (mut shadow, mut processor) = Shadow::new(config);
        let longest = 2 * config.max_block + 5;
        let mut stream = Stream::new(mix(seed), &config, longest);
        let mut removed = Vec::new();
        for _ in 0..300 {
            let id = random_id(&mut rng, &shadow, &removed);
            let other = random_id(&mut rng, &shadow, &removed);
            match rng.below(100) {
                0..12 => {
                    if shadow.staged.nodes.len() < 12 {
                        shadow.add(Spec::random(&mut rng));
                    }
                }
                12..16 => {
                    let _ = shadow.add_with_id(id, Spec::random(&mut rng));
                }
                16..23 => {
                    if shadow.remove(id).is_ok() {
                        removed.push(id);
                    }
                }
                23..29 => {
                    let _ = shadow.replace(id, Spec::random(&mut rng));
                }
                29..52 => {
                    let c = if rng.chance(50) {
                        random_pins(&mut rng, id, other)
                    } else {
                        random_connection(&mut rng, &shadow.staged, true)
                    };
                    let _ = shadow.connect(c);
                }
                52..57 => {
                    let _ = shadow.connect_audio(id, other);
                }
                57..63 => {
                    let existing: Vec<Connection> =
                        shadow.staged.connections.iter().copied().collect();
                    let c = if !existing.is_empty() && rng.chance(70) {
                        rng.pick(&existing)
                    } else {
                        random_pins(&mut rng, id, other)
                    };
                    shadow.disconnect(&c);
                }
                63..66 => {
                    shadow.disconnect_node(id);
                }
                66..72 => {
                    let bypassed = rng.chance(50);
                    shadow.set_bypassed(id, bypassed);
                }
                72..76 => {
                    let _ = shadow.set_latency(id, rng.pick(&LATENCIES));
                }
                76 => {
                    if rng.chance(30) {
                        removed.extend(shadow.node_ids());
                        shadow.clear();
                    }
                }
                77..80 => shadow.graph.reset(),
                80..84 => assert_eq!(
                    shadow.graph.is_an_input_to(id, other),
                    shadow.staged.feeds(id, other),
                    "is_an_input_to({id}, {other})"
                ),
                84..91 => {
                    shadow.commit();
                }
                _ => {
                    let frames = 1 + rng.below(longest);
                    let (audio, _) = stream.block(&mut processor, frames);
                    assert!(audio.iter().flatten().all(|x| x.is_finite()));
                }
            }
            shadow.check();
        }
        // Every connection that would close a loop is refused, a self-loop included.
        let ids = shadow.staged.ids();
        for &a in &ids {
            for &b in &ids {
                if a != b && !shadow.staged.feeds(a, b) {
                    continue;
                }
                let c = connection_between(&mut rng, &shadow.staged, b, a);
                let wrong = violations(&shadow.staged, &c);
                assert!(wrong.contains(&GraphError::Cycle), "{c:?}");
                let result = shadow.connect(c);
                assert!(result.is_err(), "{c:?} closes a loop");
                if wrong == [GraphError::Cycle] {
                    assert_eq!(result, Err(GraphError::Cycle));
                }
            }
        }
        shadow.commit();
        let frames = 1 + rng.below(longest);
        stream.block(&mut processor, frames);
    });
}

#[test]
fn a_node_numbered_past_the_largest_restorable_id_can_still_be_replaced() {
    // Restoring a node under the largest restorable ID makes the next one added get a
    // larger ID; replacing that node must keep it, not remove it with an `IdOutOfRange`
    // error.
    let (mut graph, _processor) = Graph::new(GraphConfig::new(48_000.0, 64).with_channels(1, 1));
    graph
        .add_boxed_with_id(node_id(MAX_RESTORED_ID), Box::new(Gain::new(1, 1.0)))
        .unwrap();
    let late = graph.add_node(Gain::new(1, 1.0));
    assert!(late.get() > MAX_RESTORED_ID);
    graph.connect_audio(NodeId::INPUT, late).unwrap();
    graph.connect_audio(late, NodeId::OUTPUT).unwrap();
    graph.set_bypassed(late, true);
    assert_eq!(
        graph.replace_node(late, Box::new(Gain::new(1, 0.5))),
        Ok(Vec::new())
    );
    assert!(graph.contains(late));
    assert!(graph.is_bypassed(late));
    assert_eq!(graph.connections().count(), 2);
    assert_eq!(graph.add_node(Gain::new(1, 1.0)).get(), late.get() + 1);
}
