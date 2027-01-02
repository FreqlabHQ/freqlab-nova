//! An LV2 instance's audio half: a graph node running it block by block, in pieces that
//! start where automation changes a value.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_graph::{EventBuffer, EventKind, Node, NodeLayout, ProcessContext};

use super::atom::AtomTypes;
use super::instance::{Core, Shared, is_parameter, range, stepped};
use super::patch::{Automation, FIRST_ID};
use super::time::Clock;
use super::uris::lv2;
use super::world::{Direction, Plugin, PortKind};
use crate::io::{Block, Precision, Scratch};

/// Runs an active instance; dropping it deactivates the instance.
pub struct Lv2Node {
    shared: Arc<Shared>,
    /// The audio and CV ports by direction, bus after bus: the node's channels.
    audio_in: Vec<u32>,
    audio_out: Vec<u32>,
    /// Atom ports: index, direction, whether they carry MIDI and whether they take the
    /// host's transport.
    atoms: Vec<(u32, Direction, bool, bool)>,
    /// When to tell the plugin where the host's transport is.
    clock: Clock,
    /// The control ports the plugin writes, whose values the host reads.
    control_outputs: Vec<u32>,
    /// What automation may give each port, by index: the range of a parameter, and
    /// whether it takes whole values only (`None` for a port that isn't one).
    automatable: Box<[Option<Fit>]>,
    /// The patch parameters, set from automation by message.
    patch: Option<Automation>,
    latency_port: Option<u32>,
    types: AtomTypes,
    /// The buffers the plugin reads and writes, guarded against writes past their end.
    scratch: Scratch,
    max_block: usize,
    /// A piece of the block's events, when automation splits it.
    piece_events: EventBuffer,
    /// This block's messages from the editor: their bytes, and each one's port, type and
    /// place among them. Made once, never grown.
    message_bytes: Vec<u8>,
    messages: Vec<(u32, u32, usize, usize)>,
}

impl std::fmt::Debug for Lv2Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lv2Node")
            .field("audio_in", &self.audio_in.len())
            .field("audio_out", &self.audio_out.len())
            .field("atoms", &self.atoms.len())
            .finish_non_exhaustive()
    }
}

/// A parameter port's range at the node's rate, and whether it takes whole values only.
#[derive(Debug, Clone, Copy)]
struct Fit {
    min: f32,
    max: f32,
    stepped: bool,
}

impl Fit {
    fn fit(self, value: f64) -> f32 {
        let value = (value as f32).clamp(self.min, self.max);
        if self.stepped { value.round() } else { value }
    }
}

impl Lv2Node {
    pub(crate) fn new(
        shared: Arc<Shared>,
        plugin: &Plugin,
        (sample_rate, max_block): (f64, u32),
        patch: Option<Automation>,
    ) -> Self {
        let mut automatable = vec![None; shared.values.len()].into_boxed_slice();
        for port in plugin.ports.iter().filter(|port| is_parameter(port)) {
            let (min, max) = range(port, sample_rate);
            if let Some(slot) = automatable.get_mut(port.index as usize) {
                *slot = Some(Fit {
                    min,
                    max,
                    stepped: stepped(port),
                });
            }
        }
        let audio = |direction| -> Vec<u32> {
            plugin
                .buses(direction)
                .into_iter()
                .flat_map(|bus| bus.ports)
                .collect()
        };
        let audio_channels = |direction| audio(direction).len();
        Self {
            audio_in: audio(Direction::Input),
            audio_out: audio(Direction::Output),
            atoms: plugin
                .ports
                .iter()
                .filter_map(|port| match port.kind {
                    PortKind::Atom { midi, position } => {
                        Some((port.index, port.direction, midi, position))
                    }
                    _ => None,
                })
                .collect(),
            control_outputs: plugin
                .ports
                .iter()
                .filter(|port| {
                    port.kind == PortKind::Control && port.direction == Direction::Output
                })
                .map(|port| port.index)
                .collect(),
            automatable,
            patch,
            clock: Clock::new(sample_rate),
            latency_port: plugin
                .designated(lv2::LATENCY, Direction::Output)
                .map(|port| port.index),
            types: AtomTypes::new(),
            scratch: Scratch::new(
                Precision::F32,
                audio_channels(Direction::Input),
                audio_channels(Direction::Output),
                max_block as usize,
            ),
            max_block: max_block as usize,
            piece_events: EventBuffer::default(),
            message_bytes: Vec::with_capacity(super::instance::MESSAGE_BYTES),
            messages: Vec::with_capacity(super::instance::MESSAGES),
            shared,
        }
    }

    fn takes_midi(&self, direction: Direction) -> bool {
        self.atoms
            .iter()
            .any(|(_, atom_direction, midi, _)| *atom_direction == direction && *midi)
    }
}

impl Node for Lv2Node {
    fn layout(&self) -> NodeLayout {
        NodeLayout {
            audio_inputs: self.audio_in.len() as u32,
            audio_outputs: self.audio_out.len() as u32,
            event_input: self.takes_midi(Direction::Input),
            event_output: self.takes_midi(Direction::Output),
        }
    }

    fn latency(&self) -> u32 {
        self.latency_port
            .and_then(|port| self.shared.values.get(port as usize))
            .map_or(0, |value| {
                f32::from_bits(value.load(Ordering::Acquire)).max(0.0) as u32
            })
    }

    fn name(&self) -> &str {
        "lv2"
    }

    /// Runs the plugin on scratch buffers guarded as the other formats' are (NaN or
    /// infinite output silenced, a write past a buffer stops it being called, a stalled
    /// `run` reported), in pieces that start at each automation event's frame.
    fn process(&mut self, context: &mut ProcessContext<'_>) {
        let frames = context.frames().min(self.max_block);
        let mut block = Block::from_context(context);
        // The main thread holds the instance only to make it again or end it: this block
        // is silent rather than waiting. A plugin that wrote past a buffer isn't called.
        let shared = Arc::clone(&self.shared);
        let mut core = match shared.core.try_lock() {
            Ok(core) if !shared.faults.overran() => core,
            _ => {
                block.silence(0, block.frames);
                return;
            }
        };
        while let Some((port, value)) = self.shared.changes.pop() {
            if let Some(control) = core.controls.get_mut(port as usize) {
                *control = value;
            }
        }
        // More changes than the queue held: every value is taken as the host has it.
        if self.shared.resync.swap(false, Ordering::AcqRel) {
            for (control, value) in core.controls.iter_mut().zip(self.shared.values.iter()) {
                *control = f32::from_bits(value.load(Ordering::Acquire));
            }
        }
        self.scratch.load(&block.audio, 0, frames);
        self.take_messages(block.transport, frames);
        let events = block.events_in;
        let mut next = 0;
        let mut start = 0;
        while start < frames {
            // The automation due by this piece's start, then the piece up to the next.
            while let Some(event) = events.as_slice().get(next)
                && (event.time as usize) <= start
            {
                self.automate(&mut core, &event.kind);
                next += 1;
            }
            let end = events.as_slice()[next..]
                .iter()
                .filter(|event| matches!(event.kind, EventKind::ParamValue { .. }))
                .map(|event| event.time as usize)
                .find(|time| *time > start)
                .map_or(frames, |time| time.min(frames));
            self.run_piece(&mut core, events, block.events_out, (start, end, frames));
            // The messages went with the first piece.
            self.messages.clear();
            start = end;
        }
        // Automation timed at or past the block's end takes effect for the next block.
        for event in &events.as_slice()[next..] {
            self.automate(&mut core, &event.kind);
        }
        if !self.scratch.verify_output(frames, &self.shared.faults) {
            block.silence(0, block.frames);
            return;
        }
        self.scratch.store(&mut block.audio, 0, frames);
        // The inputs' values are the host's; the outputs' the plugin's.
        for port in &self.control_outputs {
            if let (Some(value), Some(control)) = (
                self.shared.values.get(*port as usize),
                core.controls.get(*port as usize),
            ) {
                value.store(control.to_bits(), Ordering::Release);
            }
        }
    }
}

impl Lv2Node {
    /// This block's messages, within the room made for them: where the transport is, first
    /// on each port that takes it, when it did more than play on; then the editor's.
    fn take_messages(&mut self, transport: Option<&nova_graph::Transport>, frames: usize) {
        self.message_bytes.clear();
        self.messages.clear();
        if let Some((kind, body)) = self.clock.tell(transport, frames as u32)
            && self.message_bytes.capacity() >= body.len()
        {
            self.message_bytes.extend_from_slice(body);
            for (port, direction, _, takes_position) in &self.atoms {
                if *direction == Direction::Input
                    && *takes_position
                    && self.messages.len() < self.messages.capacity()
                {
                    self.messages.push((*port, kind, 0, body.len()));
                }
            }
        }
        while self.messages.len() < self.messages.capacity() {
            let start = self.message_bytes.len();
            let Some(frame) = self.shared.to_plugin.pop_into(&mut self.message_bytes) else {
                break;
            };
            if frame.copied {
                let (port, kind) = frame.header;
                self.messages.push((port, kind, start, frame.len));
            }
        }
    }

    /// One automation event: a port's value at once, a patch parameter's as a message at
    /// the start of the piece it starts; the host's values follow.
    fn automate(&mut self, core: &mut Core, kind: &EventKind) {
        let EventKind::ParamValue {
            param_id, value, ..
        } = *kind
        else {
            return;
        };
        if param_id >= FIRST_ID {
            if self.messages.len() < self.messages.capacity()
                && let Some(patch) = &self.patch
                && let Some((placed, value)) = patch.write(param_id, value, &mut self.message_bytes)
            {
                self.messages
                    .push((placed.port, placed.kind, placed.start, placed.len));
                if !self.shared.automated.push((param_id, value)) {
                    self.shared.automated_missed.store(true, Ordering::Release);
                }
            }
            return;
        }
        let index = param_id as usize;
        if let (Some(Some(fit)), Some(control), Some(shared)) = (
            self.automatable.get(index),
            core.controls.get_mut(index),
            self.shared.values.get(index),
        ) {
            *control = fit.fit(value);
            shared.store(control.to_bits(), Ordering::Release);
        }
    }

    /// Runs frames `start..end` of a block of `frames`: its audio, its events (all of the
    /// block's when it is the whole block) and the messages due.
    fn run_piece(
        &mut self,
        core: &mut Core,
        events: &EventBuffer,
        events_out: &mut EventBuffer,
        (start, end, frames): (usize, usize, usize),
    ) {
        let length = (end - start) as u32;
        for (input, ports) in [(true, &self.audio_in), (false, &self.audio_out)] {
            for (channel, port) in ports.iter().enumerate() {
                if let Some((data, _)) = self.scratch.channel_ptr(input, channel) {
                    // SAFETY: `start` is within the channel's `max_block` samples.
                    core.connect(*port, unsafe { data.cast::<f32>().add(start) }.cast());
                }
            }
        }
        // The whole block's events when it runs whole; else this piece's (the last one
        // takes any timed past the block's end).
        let piece = if start == 0 && end == frames {
            events
        } else {
            let window = start..if end == frames { usize::MAX } else { end };
            self.piece_events.assign_window(events, window);
            &self.piece_events
        };
        let types = self.types;
        let (bytes, messages) = (&self.message_bytes, &self.messages);
        for (port, direction, midi, _) in &self.atoms {
            let Some(sequence) = core
                .sequences
                .get_mut(*port as usize)
                .and_then(Option::as_mut)
            else {
                continue;
            };
            let for_port = messages
                .iter()
                .filter(|(to, ..)| to == port)
                .map(|&(_, kind, start, len)| (kind, &bytes[start..start + len]));
            match direction {
                Direction::Input => {
                    sequence.write_input(midi.then_some(piece), length, types, for_port);
                }
                Direction::Output => sequence.prepare_output(types),
            }
        }
        self.shared.faults.during_process(|| core.run(length));
        let listening = self.shared.listening.load(Ordering::Acquire);
        for (port, direction, midi, _) in &self.atoms {
            if *direction != Direction::Output {
                continue;
            }
            let Some(sequence) = core.sequences.get(*port as usize).and_then(Option::as_ref) else {
                continue;
            };
            if *midi {
                sequence.read_output(events_out, (start as u32, length), types);
            }
            sequence.each_output(length, types, |_, kind, body| {
                if types.is_state_changed(kind, body) {
                    self.shared.state_changed.store(true, Ordering::Release);
                }
                // What doesn't fit is dropped: the host catches up at the next message.
                if listening {
                    self.shared.from_plugin.push((*port, kind), body);
                }
            });
        }
    }
}

impl Drop for Lv2Node {
    fn drop(&mut self) {
        self.shared
            .core
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .deactivate();
        self.shared.running.store(false, Ordering::Release);
    }
}
