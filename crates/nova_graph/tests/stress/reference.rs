//! The reference render: the committed graph run one sample at a time, and the block
//! stream that feeds the real processor the same input.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]

use super::*;

/// Delayed events, each due at an absolute time.
pub(crate) type Pending = Vec<(u64, i32)>;

pub(crate) fn take_due(pending: &mut Pending, now: u64, into: &mut Vec<i32>) {
    pending.retain(|(due, id)| {
        if *due <= now {
            into.push(*id);
            false
        } else {
            true
        }
    });
}

pub(crate) fn line(len: u32) -> VecDeque<f64> {
    VecDeque::from(vec![0.0; len as usize])
}

/// Pushes `x` into a delay line and returns what falls out.
pub(crate) fn through(line: &mut VecDeque<f64>, x: f64) -> f64 {
    line.push_back(x);
    line.pop_front().unwrap()
}

/// A node's own state (the node object's, kept while it isn't replaced).
pub(crate) struct NodeState {
    pub(crate) generation: u64,
    pub(crate) rings: Vec<VecDeque<f64>>,
    /// Events due at a node clock, which only runs while the node processes.
    pub(crate) pending: Pending,
    pub(crate) clock: u64,
}

impl NodeState {
    pub(crate) fn new(node: &ModelNode) -> Self {
        let spec = node.spec;
        Self {
            generation: node.generation,
            rings: (0..spec.inputs).map(|_| line(spec.latency)).collect(),
            pending: Vec::new(),
            clock: 0,
        }
    }

    pub(crate) fn process(&mut self, spec: &Spec, io: &mut SampleIo) {
        let delayed: Vec<f64> = io
            .inputs
            .iter()
            .zip(&mut self.rings)
            .map(|(x, ring)| {
                if spec.latency == 0 {
                    *x
                } else {
                    through(ring, *x)
                }
            })
            .collect();
        for (o, y) in io.outputs.iter_mut().enumerate() {
            *y = if delayed.is_empty() {
                0.0
            } else {
                f64::from(spec.gain) * delayed[o % delayed.len()]
            };
        }
        if spec.event_input && spec.event_output {
            let due = self.clock + u64::from(spec.latency);
            self.pending
                .extend(io.events_in.iter().map(|id| (due, *id)));
            take_due(&mut self.pending, self.clock, &mut io.events_out);
        }
        self.clock += 1;
    }
}

/// The graph's bypass path for a node with latency: kept running, read while bypassed.
pub(crate) struct BypassState {
    pub(crate) latency: u32,
    pub(crate) lines: Vec<VecDeque<f64>>,
    pub(crate) pending: Option<Pending>,
}

pub(crate) struct SampleIo {
    pub(crate) inputs: Vec<f64>,
    pub(crate) outputs: Vec<f64>,
    pub(crate) events_in: Vec<i32>,
    pub(crate) events_out: Vec<i32>,
}

pub(crate) enum Role {
    Input,
    Output,
    Node(ModelNode, NodeState, BypassState),
}

pub(crate) struct SimAudio {
    pub(crate) connection: Connection,
    pub(crate) source: usize,
    pub(crate) from: usize,
    pub(crate) to: usize,
    pub(crate) line: Option<VecDeque<f64>>,
}

pub(crate) struct SimEvents {
    pub(crate) connection: Connection,
    pub(crate) source: usize,
    pub(crate) delay: u32,
    pub(crate) pending: Option<Pending>,
}

pub(crate) struct SimNode {
    pub(crate) id: NodeId,
    pub(crate) role: Role,
    pub(crate) audio: Vec<SimAudio>,
    pub(crate) events: Vec<SimEvents>,
    pub(crate) io: SampleIo,
}

/// The reference: the committed graph run one sample at a time, with the state the
/// graph promises to carry over a commit (delay lines and delayed events of connections
/// whose compensation is unchanged, nodes themselves, and bypass paths of nodes whose
/// latency is unchanged) and nothing else.
pub(crate) struct Sim {
    pub(crate) nodes: Vec<SimNode>,
    pub(crate) latency: u32,
    pub(crate) time: u64,
    pub(crate) salt: u64,
}

impl Sim {
    pub(crate) fn new(topology: &Topology, salt: u64, time: u64) -> Self {
        let mut sim = Sim {
            nodes: Vec::new(),
            latency: 0,
            time,
            salt,
        };
        sim.commit(topology);
        sim
    }

    pub(crate) fn commit(&mut self, topology: &Topology) {
        let mut lines = BTreeMap::new();
        let mut delayed_events = BTreeMap::new();
        let mut states = BTreeMap::new();
        let mut bypasses = BTreeMap::new();
        for node in self.nodes.drain(..) {
            for audio in node.audio {
                if let Some(line) = audio.line {
                    lines.insert(audio.connection, line);
                }
            }
            for events in node.events {
                if let Some(pending) = events.pending {
                    delayed_events.insert(events.connection, (events.delay, pending));
                }
            }
            if let Role::Node(_, state, bypass) = node.role {
                states.insert(node.id, state);
                bypasses.insert(node.id, bypass);
            }
        }
        let (latency, delays) = topology.compensation();
        self.latency = latency;
        let order = topology.order();
        let index: BTreeMap<NodeId, usize> =
            order.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        for id in order {
            let layout = topology.layout(id).unwrap();
            let mut audio = Vec::new();
            let mut events = Vec::new();
            for c in topology.incoming(id) {
                let delay = delays[c];
                let source = index[&c.source.node];
                match (c.source.port, c.destination.port) {
                    (Port::Audio(from), Port::Audio(to)) => audio.push(SimAudio {
                        connection: *c,
                        source,
                        from: from as usize,
                        to: to as usize,
                        line: (delay > 0).then(|| match lines.remove(c) {
                            Some(old) if old.len() == delay as usize => old,
                            _ => line(delay),
                        }),
                    }),
                    _ => events.push(SimEvents {
                        connection: *c,
                        source,
                        delay,
                        pending: (delay > 0).then(|| match delayed_events.remove(c) {
                            Some((old_delay, old)) if old_delay == delay => old,
                            _ => Vec::new(),
                        }),
                    }),
                }
            }
            let role = match id {
                NodeId::INPUT => Role::Input,
                NodeId::OUTPUT => Role::Output,
                _ => {
                    let node = topology.nodes[&id].clone();
                    let state = match states.remove(&id) {
                        Some(state) if state.generation == node.generation => state,
                        _ => NodeState::new(&node),
                    };
                    let latency = node.declared;
                    let spec = node.spec;
                    let mut bypass = BypassState {
                        latency,
                        lines: if latency > 0 {
                            (0..spec.inputs.min(spec.outputs))
                                .map(|_| line(latency))
                                .collect()
                        } else {
                            Vec::new()
                        },
                        pending: (latency > 0 && spec.event_input && spec.event_output)
                            .then(Vec::new),
                    };
                    if let Some(old) = bypasses.remove(&id)
                        && old.latency == latency
                    {
                        for (line, old) in bypass.lines.iter_mut().zip(old.lines) {
                            if line.len() == old.len() {
                                *line = old;
                            }
                        }
                        if let (Some(pending), Some(old)) = (bypass.pending.as_mut(), old.pending) {
                            *pending = old;
                        }
                    }
                    Role::Node(node, state, bypass)
                }
            };
            self.nodes.push(SimNode {
                id,
                role,
                audio,
                events,
                io: SampleIo {
                    inputs: vec![0.0; layout.audio_inputs as usize],
                    outputs: vec![0.0; layout.audio_outputs as usize],
                    events_in: Vec::new(),
                    events_out: Vec::new(),
                },
            });
        }
    }

    /// What `Graph::reset` promises: every node and delay line cleared.
    pub(crate) fn reset(&mut self) {
        for node in &mut self.nodes {
            for audio in &mut node.audio {
                if let Some(line) = &mut audio.line {
                    line.iter_mut().for_each(|x| *x = 0.0);
                }
            }
            for events in &mut node.events {
                if let Some(pending) = &mut events.pending {
                    pending.clear();
                }
            }
            if let Role::Node(_, state, bypass) = &mut node.role {
                for ring in state.rings.iter_mut().chain(&mut bypass.lines) {
                    ring.iter_mut().for_each(|x| *x = 0.0);
                }
                state.pending.clear();
                if let Some(pending) = &mut bypass.pending {
                    pending.clear();
                }
            }
        }
    }

    /// One sample: returns the output channels and events.
    pub(crate) fn step(&mut self, input: &[f64], input_events: &[i32]) -> (Vec<f64>, Vec<i32>) {
        let now = self.time;
        let mut out = (Vec::new(), Vec::new());
        for index in 0..self.nodes.len() {
            let (done, rest) = self.nodes.split_at_mut(index);
            let SimNode {
                role,
                audio,
                events,
                io,
                ..
            } = &mut rest[0];
            io.inputs.fill(0.0);
            io.events_in.clear();
            for a in audio.iter_mut() {
                let x = done[a.source].io.outputs[a.from];
                io.inputs[a.to] += match &mut a.line {
                    Some(line) => through(line, x),
                    None => x,
                };
            }
            for e in events.iter_mut() {
                let from = &done[e.source].io.events_out;
                match &mut e.pending {
                    None => io.events_in.extend(from),
                    Some(pending) => {
                        let due = now + u64::from(e.delay);
                        pending.extend(from.iter().map(|id| (due, *id)));
                        take_due(pending, now, &mut io.events_in);
                    }
                }
            }
            io.outputs.fill(0.0);
            io.events_out.clear();
            match role {
                Role::Input => {
                    io.outputs.copy_from_slice(input);
                    io.events_out.extend(input_events);
                }
                Role::Output => out = (io.inputs.clone(), io.events_in.clone()),
                Role::Node(node, state, bypass) => {
                    let bypassed = node.bypass.get();
                    let passing = io.inputs.len().min(io.outputs.len());
                    for c in 0..passing {
                        let x = io.inputs[c];
                        let y = match bypass.lines.get_mut(c) {
                            Some(line) => through(line, x),
                            None => x,
                        };
                        if bypassed {
                            io.outputs[c] = y;
                        }
                    }
                    match &mut bypass.pending {
                        Some(pending) => {
                            if bypassed {
                                let due = now + u64::from(bypass.latency);
                                pending.extend(io.events_in.iter().map(|id| (due, *id)));
                            }
                            take_due(pending, now, &mut io.events_out);
                        }
                        None if bypassed => io.events_out.extend(io.events_in.iter()),
                        None => {}
                    }
                    if !bypassed {
                        state.process(&node.spec, io);
                    }
                }
            }
        }
        self.time += 1;
        out
    }

    /// `frames` samples of the noise input: the output channels and timed events.
    pub(crate) fn block(
        &mut self,
        frames: usize,
        inputs: usize,
    ) -> (Vec<Vec<f64>>, Vec<(u64, i32)>) {
        let mut channels: Vec<Vec<f64>> = Vec::new();
        let mut events = Vec::new();
        for _ in 0..frames {
            let t = self.time;
            let input: Vec<f64> = (0..inputs)
                .map(|c| f64::from(input_sample(self.salt, t, c)))
                .collect();
            let notes: Vec<i32> = input_event(self.salt, t).into_iter().collect();
            let (out, out_events) = self.step(&input, &notes);
            channels.resize_with(out.len(), Vec::new);
            for (channel, x) in channels.iter_mut().zip(out) {
                channel.push(x);
            }
            events.extend(out_events.into_iter().map(|id| (t, id)));
        }
        (channels, events)
    }
}

/// Feeds a processor the noise input block by block, never allocating while it runs.
pub(crate) struct Stream {
    pub(crate) salt: u64,
    pub(crate) time: u64,
    pub(crate) inputs: Vec<Vec<f32>>,
    pub(crate) outputs: Vec<Vec<f32>>,
    pub(crate) events_in: EventBuffer,
    pub(crate) events_out: EventBuffer,
}

impl Stream {
    pub(crate) fn new(salt: u64, config: &GraphConfig, longest: usize) -> Self {
        Self {
            salt,
            time: 0,
            inputs: vec![vec![0.0; longest]; config.inputs as usize],
            outputs: vec![vec![0.0; longest]; config.outputs as usize],
            events_in: EventBuffer::default(),
            events_out: EventBuffer::default(),
        }
    }

    pub(crate) fn fill(&mut self, frames: usize) {
        let start = self.time;
        for (c, channel) in self.inputs.iter_mut().enumerate() {
            for (i, x) in channel[..frames].iter_mut().enumerate() {
                *x = input_sample(self.salt, start + i as u64, c);
            }
        }
        self.events_in.clear();
        for i in 0..frames as u64 {
            if let Some(id) = input_event(self.salt, start + i) {
                self.events_in.push(note(i as u32, id));
            }
        }
        self.events_out.clear();
    }

    /// Processes the next `frames` frames; allocates nothing (it also runs on the audio
    /// thread).
    pub(crate) fn process(&mut self, processor: &mut GraphProcessor, frames: usize) {
        self.fill(frames);
        assert_no_alloc(|| {
            processor.process_block(
                frames,
                &self.inputs,
                &mut self.outputs,
                (&self.events_in, &mut self.events_out),
                None,
            )
        });
        self.time += frames as u64;
    }

    pub(crate) fn block(
        &mut self,
        processor: &mut GraphProcessor,
        frames: usize,
    ) -> (Vec<Vec<f32>>, Vec<(u64, i32)>) {
        let start = self.time;
        self.process(processor, frames);
        assert_eq!(self.events_out.dropped(), 0);
        let audio = self.outputs.iter().map(|c| c[..frames].to_vec()).collect();
        let events = self
            .events_out
            .iter()
            .map(|e| (start + u64::from(e.time), note_id(e)))
            .collect();
        (audio, events)
    }
}

/// Graph output against the reference, sample by sample (tolerant only of rounding) and
/// event by event (in any order within a sample).
pub(crate) fn assert_matches(
    what: &str,
    start: u64,
    got: (Vec<Vec<f32>>, Vec<(u64, i32)>),
    expected: (Vec<Vec<f64>>, Vec<(u64, i32)>),
) {
    for (c, (got, expected)) in got.0.iter().zip(&expected.0).enumerate() {
        for (i, (x, y)) in got.iter().zip(expected).enumerate() {
            assert!(
                (f64::from(*x) - y).abs() <= 1e-5 * y.abs().max(1.0),
                "{what}: output {c} at sample {} is {x}, the reference {y}",
                start + i as u64
            );
        }
    }
    let (mut got, mut expected) = (got.1, expected.1);
    got.sort_unstable();
    expected.sort_unstable();
    assert_eq!(got, expected, "{what}: events from sample {start}");
}
