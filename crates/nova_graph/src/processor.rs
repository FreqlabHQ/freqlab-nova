//! The audio-thread half of a graph.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::NodeId;
use crate::event::{EventBuffer, Transport, block_chunks};
use crate::node::{Node, NodeLayout, ProcessContext};
use crate::sequence::{GraphIo, RenderSequence};
use nova_sync::spsc::{Consumer, Producer};

/// Main thread → audio thread.
pub(crate) enum Command {
    /// Put a prepared node in an empty slot.
    Install { slot: usize, node: Box<dyn Node> },
    /// Take the node out of a slot (no installed sequence uses it any more).
    Remove { slot: usize, id: NodeId },
    /// Run this sequence from the next block on.
    Sequence(Box<RenderSequence>),
    /// A bigger (empty) node table to move the nodes into.
    Grow(Vec<Option<Box<dyn Node>>>),
    /// Clear every node's and the sequence's state.
    Reset,
}

/// Audio thread → main thread: everything the audio thread is done with, freed there.
#[expect(
    dead_code,
    reason = "all but a removed node's ID is held only to be dropped on the main thread"
)]
pub(crate) enum Garbage {
    /// A node taken out of its slot: the audio thread no longer runs it.
    Removed(NodeId, Box<dyn Node>),
    /// A node that couldn't be installed.
    Refused(Box<dyn Node>),
    Sequence(Box<RenderSequence>),
    Table(Vec<Option<Box<dyn Node>>>),
}

/// What both halves know.
pub(crate) struct Shared {
    pub(crate) latency: AtomicU32,
    /// The latest commit whose connection fades have finished on the audio thread.
    pub(crate) settled: AtomicU64,
    pub(crate) layout: NodeLayout,
    pub(crate) sample_rate: f64,
    pub(crate) max_block: usize,
}

/// The half of a [`Graph`](crate::Graph) that runs on the audio thread.
///
/// Call [`process`](Node::process) for each block. It first applies whatever the main
/// thread committed (new nodes, a rebuilt render sequence, removals), then runs the
/// sequence. Nothing it does allocates, frees, locks or blocks: replaced sequences and
/// removed nodes go back to the main thread, which frees them.
///
/// It is itself a [`Node`], so a graph can be a node of another graph (with the same
/// sample rate and block size).
pub struct GraphProcessor {
    pub(crate) commands: Consumer<Command>,
    pub(crate) garbage: Producer<Garbage>,
    pub(crate) nodes: Vec<Option<Box<dyn Node>>>,
    pub(crate) sequence: Option<Box<RenderSequence>>,
    pub(crate) shared: Arc<Shared>,
    /// One chunk's input events when a block is longer than `max_block`.
    chunk_events: EventBuffer,
    /// Prepared for a different format than the graph's: outputs silence.
    mismatched: bool,
    /// A dip sequence waiting for the output to fade out; the commands after it wait too.
    pending: Option<Box<RenderSequence>>,
    /// The output's level: below 1 only around a dip.
    level: f32,
    /// How much `level` moves a sample.
    level_step: f32,
}

impl fmt::Debug for GraphProcessor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GraphProcessor")
            .field("slots", &self.nodes.len())
            .field("nodes", &self.nodes.iter().flatten().count())
            .field("has_sequence", &self.sequence.is_some())
            .field("mismatched", &self.mismatched)
            .finish_non_exhaustive()
    }
}

impl GraphProcessor {
    pub(crate) fn new(
        commands: Consumer<Command>,
        garbage: Producer<Garbage>,
        shared: Arc<Shared>,
        table: usize,
        events: (usize, usize),
    ) -> Self {
        Self {
            commands,
            garbage,
            nodes: (0..table).map(|_| None).collect(),
            sequence: None,
            shared,
            chunk_events: EventBuffer::with_capacity(events.0, events.1),
            mismatched: false,
            pending: None,
            level: 1.0,
            level_step: 1.0,
        }
    }

    /// Applies queued commands, as long as the garbage queue has room for what they hand
    /// back (so nothing is ever freed here). Returns whether any were applied.
    pub(crate) fn apply_commands(&mut self) -> bool {
        let mut applied = false;
        while self.pending.is_none() && self.garbage.free_slots() > 0 {
            let Some(command) = self.commands.pop() else {
                break;
            };
            applied = true;
            let garbage = match command {
                Command::Install { slot, node } => {
                    if let Some(entry) = self.nodes.get_mut(slot) {
                        *entry = Some(node);
                        None
                    } else {
                        // The main thread sizes the table first; a bad slot hands it back.
                        Some(Garbage::Refused(node))
                    }
                }
                Command::Remove { slot, id } => self
                    .nodes
                    .get_mut(slot)
                    .and_then(Option::take)
                    .map(|node| Garbage::Removed(id, node)),
                Command::Sequence(sequence) => match sequence.dip {
                    // The output fades out first (see `process`); then it is installed.
                    Some(step) if self.sequence.is_some() && !self.mismatched => {
                        self.level_step = step;
                        self.pending = Some(sequence);
                        None
                    }
                    _ => self.install(sequence),
                },
                Command::Grow(mut table) => {
                    for (to, from) in table.iter_mut().zip(self.nodes.iter_mut()) {
                        *to = from.take();
                    }
                    std::mem::swap(&mut self.nodes, &mut table);
                    Some(Garbage::Table(table))
                }
                Command::Reset => {
                    self.reset_now();
                    None
                }
            };
            if let Some(garbage) = garbage
                && let Err(garbage) = self.garbage.push(garbage)
            {
                // Unreachable: room was checked above. Leak rather than free here.
                std::mem::forget(garbage);
            }
        }
        applied
    }

    /// Runs `sequence` from now on; returns the one it replaces.
    fn install(&mut self, mut sequence: Box<RenderSequence>) -> Option<Garbage> {
        if let Some(old) = self.sequence.as_mut() {
            sequence.adopt(old);
        }
        if sequence.dip.is_some() {
            sequence.skip_connection_fades();
        }
        self.sequence.replace(sequence).map(Garbage::Sequence)
    }

    /// Moves the output's level towards silence while a dip sequence waits, or back up
    /// after it was installed, over the block's `frames` samples.
    fn ramp_output(&mut self, outputs: &mut [Vec<f32>], frames: usize) {
        let target = if self.pending.is_some() { 0.0 } else { 1.0 };
        if self.level == target {
            return;
        }
        let (start, step) = (self.level, self.level_step);
        let next = |level: f32| {
            if target > level {
                (level + step).min(target)
            } else {
                (level - step).max(target)
            }
        };
        let mut level = start;
        for output in outputs.iter_mut() {
            level = start;
            let end = frames.min(output.len());
            for sample in &mut output[..end] {
                level = next(level);
                *sample *= level;
            }
        }
        if outputs.is_empty() {
            for _ in 0..frames {
                level = next(level);
            }
        }
        self.level = level;
    }

    /// Installs a waiting dip sequence once the output has faded out (at the end of a
    /// block, so the next one starts on it), as long as the old one can be handed back.
    fn finish_dip(&mut self) {
        if self.level > 0.0 || self.garbage.free_slots() == 0 {
            return;
        }
        if let Some(sequence) = self.pending.take()
            && let Some(garbage) = self.install(sequence)
            && let Err(garbage) = self.garbage.push(garbage)
        {
            // Unreachable: room was checked above. Leak rather than free here.
            std::mem::forget(garbage);
        }
    }

    /// After [`Graph::prepare`](crate::Graph::prepare) re-prepared every node.
    pub(crate) fn prepare_format(&mut self) {
        self.mismatched = false;
    }

    fn reset_now(&mut self) {
        for node in self.nodes.iter_mut().flatten() {
            node.reset();
        }
        if let Some(sequence) = &mut self.sequence {
            sequence.reset();
        }
    }
}

impl Node for GraphProcessor {
    fn layout(&self) -> NodeLayout {
        self.shared.layout
    }

    /// The graph's latency as of the last commit, in samples.
    fn latency(&self) -> u32 {
        self.shared.latency.load(Ordering::Relaxed)
    }

    fn name(&self) -> &str {
        "graph"
    }

    fn prepare(&mut self, sample_rate: f64, max_block: usize) {
        // A graph's buffers are sized when it is made; as a node it can only run in the
        // same format (re-prepare it through `Graph::prepare` otherwise).
        self.mismatched =
            sample_rate != self.shared.sample_rate || max_block > self.shared.max_block;
    }

    fn reset(&mut self) {
        self.reset_now();
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        self.apply_commands();
        let frames = context.frames;
        let silence = |context: &mut ProcessContext<'_>| {
            for output in context.outputs.iter_mut() {
                let end = frames.min(output.len());
                output[..end].fill(0.0);
            }
        };
        let (Some(sequence), false) = (self.sequence.as_mut(), self.mismatched) else {
            silence(context);
            // Silent already: a waiting dip has nothing to fade.
            if self.pending.is_some() {
                self.level = 0.0;
                self.finish_dip();
            }
            return;
        };
        let split = frames > sequence.max_block.max(1);
        for chunk in block_chunks(frames, sequence.max_block) {
            let events = if split {
                self.chunk_events
                    .assign_window(context.events_in, chunk.clone());
                &self.chunk_events
            } else {
                context.events_in
            };
            let mut io = GraphIo {
                offset: chunk.start,
                frames: chunk.len(),
                inputs: context.inputs,
                outputs: context.outputs,
                events_in: events,
                events_out: context.events_out,
                transport: context.transport,
            };
            sequence.run(&mut self.nodes, &mut io);
        }
        if sequence.settle() {
            self.shared
                .settled
                .store(sequence.generation, Ordering::Release);
        }
        self.ramp_output(context.outputs, frames);
        if self.pending.is_some() {
            self.finish_dip();
        }
    }
}

impl GraphProcessor {
    /// Processes one block of `frames` frames from caller buffers (each at least `frames`
    /// long): a shorthand for [`Node::process`].
    pub fn process_block(
        &mut self,
        frames: usize,
        inputs: &[Vec<f32>],
        outputs: &mut [Vec<f32>],
        events: (&EventBuffer, &mut EventBuffer),
        transport: Option<&Transport>,
    ) {
        let mut context =
            ProcessContext::new(frames, inputs, outputs, events.0, events.1, transport);
        self.process(&mut context);
    }
}
