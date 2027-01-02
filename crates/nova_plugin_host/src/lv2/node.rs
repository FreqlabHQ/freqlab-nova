//! An LV2 instance's audio half: a graph node running it block by block.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_graph::{EventKind, Node, NodeLayout, ProcessContext};

use super::atom::AtomTypes;
use super::instance::Shared;
use super::uris::lv2;
use super::world::{Direction, Plugin, PortKind};

/// Runs an active instance; dropping it deactivates the instance.
pub struct Lv2Node {
    shared: Arc<Shared>,
    /// Audio ports by direction, in index order: the node's channels.
    audio_in: Vec<u32>,
    audio_out: Vec<u32>,
    /// Atom ports: index, direction and whether they carry MIDI.
    atoms: Vec<(u32, Direction, bool)>,
    /// The control ports the plugin writes, whose values the host reads.
    control_outputs: Vec<u32>,
    latency_port: Option<u32>,
    types: AtomTypes,
    /// Silence for an audio input the graph gives no channel for, and scratch for an
    /// output likewise.
    silence: Vec<f32>,
    scratch: Vec<f32>,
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

impl Lv2Node {
    pub(crate) fn new(shared: Arc<Shared>, plugin: &Plugin, max_block: u32) -> Self {
        let audio = |direction| {
            plugin
                .ports
                .iter()
                .filter(|port| port.kind == PortKind::Audio && port.direction == direction)
                .map(|port| port.index)
                .collect()
        };
        Self {
            audio_in: audio(Direction::Input),
            audio_out: audio(Direction::Output),
            atoms: plugin
                .ports
                .iter()
                .filter_map(|port| match port.kind {
                    PortKind::Atom { midi } => Some((port.index, port.direction, midi)),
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
            latency_port: plugin
                .designated(lv2::LATENCY, Direction::Output)
                .map(|port| port.index),
            types: AtomTypes::new(),
            silence: vec![0.0; max_block as usize],
            scratch: vec![0.0; max_block as usize],
            message_bytes: Vec::with_capacity(super::instance::MESSAGE_BYTES),
            messages: Vec::with_capacity(super::instance::MESSAGES),
            shared,
        }
    }

    fn takes_midi(&self, direction: Direction) -> bool {
        self.atoms
            .iter()
            .any(|(_, atom_direction, midi)| *atom_direction == direction && *midi)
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

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        let frames = context.frames().min(self.silence.len());
        // The main thread holds the instance only to make it again or end it: this block
        // is silent rather than waiting.
        let Ok(mut core) = self.shared.core.try_lock() else {
            for output in context.outputs().iter_mut() {
                output[..frames].fill(0.0);
            }
            return;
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
        let parts = context.parts();
        for event in parts.events_in.iter() {
            if let EventKind::ParamValue {
                param_id, value, ..
            } = event.kind
                && let Some(control) = core.controls.get_mut(param_id as usize)
            {
                *control = value as f32;
            }
        }
        for (channel, port) in self.audio_in.iter().enumerate() {
            let data = parts
                .inputs
                .get(channel)
                .map_or(self.silence.as_ptr(), |input| input.as_ptr());
            // The plugin doesn't write its inputs (and this host never gives one buffer
            // as both an input and an output).
            core.connect(*port, data.cast_mut().cast());
        }
        for (channel, port) in self.audio_out.iter().enumerate() {
            let data = match parts.outputs.get_mut(channel) {
                Some(output) => output.as_mut_ptr(),
                None => self.scratch.as_mut_ptr(),
            };
            core.connect(*port, data.cast());
        }
        let types = self.types;
        // The editor's messages since the last block, within the room made for them.
        self.message_bytes.clear();
        self.messages.clear();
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
        let (bytes, messages) = (&self.message_bytes, &self.messages);
        for (port, direction, midi) in &self.atoms {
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
                Direction::Input => sequence.write_input(
                    midi.then_some(parts.events_in),
                    frames as u32,
                    types,
                    for_port,
                ),
                Direction::Output => sequence.prepare_output(types),
            }
        }
        core.run(frames as u32);
        let listening = self.shared.listening.load(Ordering::Acquire);
        for (port, direction, midi) in &self.atoms {
            if *direction != Direction::Output {
                continue;
            }
            let Some(sequence) = core.sequences.get(*port as usize).and_then(Option::as_ref) else {
                continue;
            };
            if *midi {
                sequence.read_output(parts.events_out, frames as u32, types);
            }
            if listening {
                // What doesn't fit is dropped: the host catches up at the next message.
                sequence.each_output(frames as u32, types, |_, kind, body| {
                    self.shared.from_plugin.push((*port, kind), body);
                });
            }
        }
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
