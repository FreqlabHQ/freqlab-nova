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
    latency_port: Option<u32>,
    types: AtomTypes,
    /// Silence for an audio input the graph gives no channel for, and scratch for an
    /// output likewise.
    silence: Vec<f32>,
    scratch: Vec<f32>,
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
            latency_port: plugin
                .designated(lv2::LATENCY, Direction::Output)
                .map(|port| port.index),
            types: AtomTypes::new(),
            silence: vec![0.0; max_block as usize],
            scratch: vec![0.0; max_block as usize],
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
        for (port, direction, midi) in &self.atoms {
            let Some(sequence) = core
                .sequences
                .get_mut(*port as usize)
                .and_then(Option::as_mut)
            else {
                continue;
            };
            match direction {
                Direction::Input if *midi => {
                    sequence.write_input(parts.events_in, frames as u32, types)
                }
                Direction::Input => sequence.clear_input(types),
                Direction::Output => sequence.prepare_output(types),
            }
        }
        core.run(frames as u32);
        for (port, direction, midi) in &self.atoms {
            if *direction == Direction::Output
                && *midi
                && let Some(sequence) = core.sequences.get(*port as usize).and_then(Option::as_ref)
            {
                sequence.read_output(parts.events_out, frames as u32, types);
            }
        }
        for (value, control) in self.shared.values.iter().zip(core.controls.iter()) {
            value.store(control.to_bits(), Ordering::Release);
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
