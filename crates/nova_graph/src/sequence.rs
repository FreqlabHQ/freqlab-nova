//! The render sequence: a graph flattened on the main thread into steps the audio thread
//! runs in order, with every buffer and delay line allocated up front.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::NodeId;
use crate::delay::DelayLine;
use crate::event::{EventBuffer, Transport};
use crate::node::{Node, ProcessContext};

/// Where one connection's audio comes from.
#[derive(Debug)]
pub(crate) struct AudioSource {
    pub(crate) step: usize,
    /// The source step's kind and node, to recognise the connection in a rebuilt sequence.
    pub(crate) from: StepKind,
    pub(crate) node: NodeId,
    pub(crate) channel: usize,
    /// Latency compensation for this connection.
    pub(crate) delay: Option<DelayLine>,
    /// The connection's level (1 normally), moving towards `target` by `fade_step` a
    /// sample: a connection a commit added fades in from 0, one it removed fades out to 0.
    pub(crate) gain: f32,
    pub(crate) target: f32,
    pub(crate) fade_step: f32,
    /// Taken over by a source of the next sequence (in [`RenderSequence::adopt`]).
    pub(crate) adopted: bool,
}

impl AudioSource {
    /// Adds this connection's audio, delayed and at its level, onto `input`.
    fn add_into(&mut self, from: &[f32], input: &mut [f32]) {
        if self.gain == self.target {
            if self.gain == 0.0 {
                if let Some(delay) = &mut self.delay {
                    delay.feed(from);
                }
            } else {
                match &mut self.delay {
                    Some(delay) => delay.add_into(from, input),
                    None => input.iter_mut().zip(from).for_each(|(y, x)| *y += *x),
                }
            }
            return;
        }
        let (target, step) = (self.target, self.fade_step);
        let mut gain = self.gain;
        for (x, y) in from.iter().zip(input.iter_mut()) {
            gain = if target > gain {
                (gain + step).min(target)
            } else {
                (gain - step).max(target)
            };
            let sample = match &mut self.delay {
                Some(delay) => delay.tick(*x),
                None => *x,
            };
            *y += sample * gain;
        }
        self.gain = gain;
    }
}

/// Where one connection's events come from.
#[derive(Debug)]
pub(crate) struct EventSource {
    pub(crate) step: usize,
    pub(crate) from: StepKind,
    pub(crate) node: NodeId,
    pub(crate) delay: u32,
    /// Events delayed into a later block (only with a delay).
    pub(crate) pending: Option<EventBuffer>,
    pub(crate) adopted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepKind {
    /// The graph's inputs: audio and events from the caller.
    Input,
    /// The graph's outputs: audio and events to the caller.
    Output,
    /// A node in this slot of the processor's node table.
    Node(usize),
}

pub(crate) struct Step {
    pub(crate) kind: StepKind,
    pub(crate) node: NodeId,
    /// A removed node running only while the connections out of it fade out (a commit
    /// fade); once they have, it stops processing.
    pub(crate) retiring: bool,
    pub(crate) inputs: Vec<Vec<f32>>,
    pub(crate) outputs: Vec<Vec<f32>>,
    /// Per input channel, every connection into it.
    pub(crate) audio_sources: Vec<Vec<AudioSource>>,
    pub(crate) event_sources: Vec<EventSource>,
    pub(crate) events_in: EventBuffer,
    pub(crate) events_out: EventBuffer,
    pub(crate) bypass: Arc<AtomicBool>,
    /// While bypassed, input `n` reaches output `n` through these (the node's latency), so
    /// the rest of the graph stays aligned.
    pub(crate) bypass_audio: Vec<DelayLine>,
    pub(crate) bypass_events: Option<EventBuffer>,
    pub(crate) latency: u32,
    /// How far the node is bypassed (0 processing, 1 bypassed), moving towards its bypass
    /// flag by `fade_step` a sample (1: at once).
    pub(crate) bypass_mix: f32,
    pub(crate) fade_step: f32,
    /// The bypass path's audio during a crossfade (sized only with a fade).
    pub(crate) fade_scratch: Vec<Vec<f32>>,
    /// The latency the node reports after each block, for the main thread.
    pub(crate) reported_latency: Arc<AtomicU32>,
    /// Taken over by a step of the next sequence (in [`RenderSequence::adopt`]).
    pub(crate) adopted: bool,
}

/// The audio the graph reads and writes this block.
pub(crate) struct GraphIo<'a> {
    pub(crate) offset: usize,
    pub(crate) frames: usize,
    pub(crate) inputs: &'a [Vec<f32>],
    pub(crate) outputs: &'a mut [Vec<f32>],
    /// This chunk's input events, times relative to `offset`.
    pub(crate) events_in: &'a EventBuffer,
    pub(crate) events_out: &'a mut EventBuffer,
    pub(crate) transport: Option<&'a Transport>,
}

pub(crate) struct RenderSequence {
    pub(crate) steps: Vec<Step>,
    pub(crate) max_block: usize,
    /// The commit that built it, reported back once its connection fades have finished.
    pub(crate) generation: u64,
    /// Some connection may still be fading (cleared by [`RenderSequence::settle`]).
    pub(crate) fading: bool,
}

impl RenderSequence {
    /// Runs every step for `io.frames` (at most `max_block`) frames.
    pub(crate) fn run(&mut self, nodes: &mut [Option<Box<dyn Node>>], io: &mut GraphIo<'_>) {
        let frames = io.frames.min(self.max_block);
        let faded = !self.fading;
        for index in 0..self.steps.len() {
            let (done, rest) = self.steps.split_at_mut(index);
            let step = &mut rest[0];
            gather(done, step, frames);
            match step.kind {
                StepKind::Input => {
                    for (channel, output) in step.outputs.iter_mut().enumerate() {
                        let output = &mut output[..frames];
                        match io.inputs.get(channel) {
                            Some(input) if input.len() >= io.offset + frames => {
                                output.copy_from_slice(&input[io.offset..io.offset + frames])
                            }
                            _ => output.fill(0.0),
                        }
                    }
                    step.events_out.clear();
                    for event in io.events_in {
                        step.events_out.push_from(io.events_in, event, event.time);
                    }
                }
                StepKind::Output => {
                    for (channel, input) in step.inputs.iter().enumerate() {
                        if let Some(output) = io.outputs.get_mut(channel)
                            && output.len() >= io.offset + frames
                        {
                            output[io.offset..io.offset + frames].copy_from_slice(&input[..frames]);
                        }
                    }
                    let offset = io.offset as u32;
                    for event in &step.events_in {
                        io.events_out
                            .push_from(&step.events_in, event, event.time + offset);
                    }
                }
                StepKind::Node(slot) => {
                    for output in &mut step.outputs {
                        output[..frames].fill(0.0);
                    }
                    step.events_out.clear();
                    if step.retiring && faded {
                        continue;
                    }
                    let bypassed = step.bypass.load(Ordering::Relaxed);
                    let target = if bypassed { 1.0 } else { 0.0 };
                    let node = nodes.get_mut(slot).and_then(Option::as_mut);
                    if step.bypass_mix == target || step.fade_scratch.is_empty() {
                        step.bypass_mix = target;
                        run_bypass_audio(step, frames, bypassed, None);
                        run_bypass_events(step, frames, bypassed);
                        if let Some(node) = node
                            && !bypassed
                        {
                            process_node(node.as_mut(), step, frames, io.transport);
                        }
                    } else {
                        // Crossfading: both paths run and are mixed sample by sample; the
                        // node takes the events meanwhile.
                        let mut scratch = std::mem::take(&mut step.fade_scratch);
                        run_bypass_audio(step, frames, true, Some(&mut scratch));
                        run_bypass_events(step, frames, false);
                        if let Some(node) = node {
                            process_node(node.as_mut(), step, frames, io.transport);
                        }
                        step.bypass_mix = mix_bypass(step, &scratch, frames, target);
                        step.fade_scratch = scratch;
                    }
                    if let Some(node) = nodes.get(slot).and_then(Option::as_ref) {
                        step.reported_latency
                            .store(node.latency(), Ordering::Relaxed);
                    }
                }
            }
        }
    }

    /// Takes over the state of the sequence it replaces (on the audio thread, without
    /// allocating): delay lines and delayed events of every connection that is still
    /// there with the same compensation, connection fades and bypass crossfades in
    /// progress, and the bypass lines of nodes whose latency didn't change. Audio in
    /// flight keeps flowing through a commit.
    ///
    /// A step takes over the previous step of the same node instance (the same table
    /// slot); failing that, the previous step of the same node ID that no other step took
    /// (a node replaced without a fade inherits its predecessor's lines). Connections are
    /// matched the same way, by source step and then by source node.
    pub(crate) fn adopt(&mut self, old: &mut RenderSequence) {
        // `old` took over its own predecessor with these flags.
        for step in &mut old.steps {
            step.adopted = false;
            step.audio_sources
                .iter_mut()
                .flatten()
                .for_each(|source| source.adopted = false);
            step.event_sources
                .iter_mut()
                .for_each(|source| source.adopted = false);
        }
        for pass in [Match::Instance, Match::Node] {
            for step in &mut self.steps {
                if step.adopted {
                    continue;
                }
                let Some(previous) = old
                    .steps
                    .iter_mut()
                    .find(|p| !p.adopted && pass.steps(p, step))
                else {
                    continue;
                };
                step.adopted = true;
                previous.adopted = true;
                adopt_step(step, previous);
            }
        }
    }

    /// Whether every connection fade has just finished: checked after each block until
    /// it is true once; afterwards it returns false without looking.
    pub(crate) fn settle(&mut self) -> bool {
        if !self.fading {
            return false;
        }
        let moving = self.steps.iter().any(|step| {
            step.audio_sources
                .iter()
                .flatten()
                .any(|source| source.gain != source.target)
        });
        self.fading = moving;
        !moving
    }

    /// Clears every delay line and pending event (a transport jump).
    pub(crate) fn reset(&mut self) {
        for step in &mut self.steps {
            for sources in &mut step.audio_sources {
                for source in sources {
                    if let Some(delay) = &mut source.delay {
                        delay.clear();
                    }
                }
            }
            for source in &mut step.event_sources {
                if let Some(pending) = &mut source.pending {
                    pending.clear();
                }
            }
            for delay in &mut step.bypass_audio {
                delay.clear();
            }
            if let Some(pending) = &mut step.bypass_events {
                pending.clear();
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Match {
    /// The same node instance (the same step kind: a table slot).
    Instance,
    /// The same node ID (a replaced node).
    Node,
}

impl Match {
    fn steps(self, previous: &Step, step: &Step) -> bool {
        match self {
            Self::Instance => previous.kind == step.kind,
            Self::Node => previous.node == step.node,
        }
    }

    fn audio(self, previous: &AudioSource, source: &AudioSource) -> bool {
        previous.channel == source.channel
            && match self {
                Self::Instance => previous.from == source.from,
                Self::Node => previous.node == source.node,
            }
    }

    fn events(self, previous: &EventSource, source: &EventSource) -> bool {
        previous.delay == source.delay
            && match self {
                Self::Instance => previous.from == source.from,
                Self::Node => previous.node == source.node,
            }
    }
}

fn adopt_step(step: &mut Step, previous: &mut Step) {
    step.bypass_mix = previous.bypass_mix;
    for pass in [Match::Instance, Match::Node] {
        for (channel, sources) in step.audio_sources.iter_mut().enumerate() {
            let Some(before) = previous.audio_sources.get_mut(channel) else {
                continue;
            };
            for source in sources.iter_mut().filter(|source| !source.adopted) {
                let Some(old) = before
                    .iter_mut()
                    .find(|old| !old.adopted && pass.audio(old, source))
                else {
                    continue;
                };
                source.adopted = true;
                old.adopted = true;
                source.gain = old.gain;
                if let (Some(delay), Some(line)) = (source.delay.as_mut(), old.delay.as_mut())
                    && delay.len() == line.len()
                {
                    std::mem::swap(delay, line);
                }
            }
        }
        for source in step.event_sources.iter_mut().filter(|s| !s.adopted) {
            let Some(old) = previous
                .event_sources
                .iter_mut()
                .find(|old| !old.adopted && pass.events(old, source))
            else {
                continue;
            };
            source.adopted = true;
            old.adopted = true;
            if let (Some(pending), Some(before)) = (source.pending.as_mut(), old.pending.as_mut()) {
                std::mem::swap(pending, before);
            }
        }
    }
    if step.latency == previous.latency {
        for (line, before) in step.bypass_audio.iter_mut().zip(&mut previous.bypass_audio) {
            if line.len() == before.len() {
                std::mem::swap(line, before);
            }
        }
        if let (Some(pending), Some(before)) =
            (step.bypass_events.as_mut(), previous.bypass_events.as_mut())
        {
            std::mem::swap(pending, before);
        }
    }
}

/// Sums every audio connection into the step's inputs and merges every event connection
/// into its input events, applying each connection's latency compensation.
fn gather(done: &mut [Step], step: &mut Step, frames: usize) {
    for (input, sources) in step.inputs.iter_mut().zip(&mut step.audio_sources) {
        let input = &mut input[..frames];
        input.fill(0.0);
        for source in sources {
            let from = &done[source.step].outputs[source.channel][..frames];
            source.add_into(from, input);
        }
    }
    step.events_in.clear();
    for source in &mut step.event_sources {
        let from = &done[source.step].events_out;
        match &mut source.pending {
            None => {
                for event in from {
                    step.events_in.push_from(from, event, event.time);
                }
            }
            Some(pending) => {
                for event in from {
                    pending.push_from(from, event, event.time.saturating_add(source.delay));
                }
                for event in pending.iter() {
                    if event.time as usize >= frames {
                        break;
                    }
                    step.events_in.push_from(pending, event, event.time);
                }
                pending.advance(frames as u32);
            }
        }
    }
}

fn process_node(
    node: &mut dyn Node,
    step: &mut Step,
    frames: usize,
    transport: Option<&Transport>,
) {
    let mut context = ProcessContext {
        frames,
        inputs: &step.inputs,
        outputs: &mut step.outputs,
        events_in: &step.events_in,
        events_out: &mut step.events_out,
        transport,
    };
    node.process(&mut context);
}

/// Keeps the bypass delay lines running, and while bypassed passes input to output
/// through them (no delay for a node without latency): into the step's outputs, or into
/// `into` during a crossfade.
fn run_bypass_audio(
    step: &mut Step,
    frames: usize,
    bypassed: bool,
    mut into: Option<&mut Vec<Vec<f32>>>,
) {
    let through = step.inputs.len().min(step.outputs.len());
    for channel in 0..through {
        let input = &step.inputs[channel][..frames];
        let output = match into.as_deref_mut() {
            Some(scratch) => &mut scratch[channel][..frames],
            None => &mut step.outputs[channel][..frames],
        };
        match step.bypass_audio.get_mut(channel) {
            Some(delay) if bypassed => delay.copy_into(input, output),
            Some(delay) => delay.feed(input),
            None if bypassed => output.copy_from_slice(input),
            None => {}
        }
    }
    if let Some(scratch) = into {
        for output in scratch.iter_mut().skip(through) {
            output[..frames].fill(0.0);
        }
    }
}

/// Passes events through a bypassed node (delayed by its latency), and delivers those
/// still delayed from earlier blocks.
fn run_bypass_events(step: &mut Step, frames: usize, bypassed: bool) {
    match &mut step.bypass_events {
        Some(pending) => {
            if bypassed {
                for event in &step.events_in {
                    pending.push_from(
                        &step.events_in,
                        event,
                        event.time.saturating_add(step.latency),
                    );
                }
            }
            for event in pending.iter() {
                if event.time as usize >= frames {
                    break;
                }
                step.events_out.push_from(pending, event, event.time);
            }
            pending.advance(frames as u32);
        }
        None if bypassed => {
            for event in &step.events_in {
                step.events_out
                    .push_from(&step.events_in, event, event.time);
            }
        }
        None => {}
    }
}

/// Mixes the processed outputs with the bypass path's, moving the mix towards `target`
/// sample by sample (an equal-gain linear crossfade). Returns where the mix ended.
fn mix_bypass(step: &mut Step, bypass: &[Vec<f32>], frames: usize, target: f32) -> f32 {
    let start = step.bypass_mix;
    let delta = if target > start {
        step.fade_step
    } else {
        -step.fade_step
    };
    let mut end = start;
    for (output, bypass) in step.outputs.iter_mut().zip(bypass) {
        let mut mix = start;
        for (y, b) in output[..frames].iter_mut().zip(&bypass[..frames]) {
            mix = if delta > 0.0 {
                (mix + delta).min(target)
            } else {
                (mix + delta).max(target)
            };
            *y = *y * (1.0 - mix) + *b * mix;
        }
        end = mix;
    }
    if step.outputs.is_empty() {
        let moved = start + delta * frames as f32;
        end = if delta > 0.0 {
            moved.min(target)
        } else {
            moved.max(target)
        };
    }
    end
}
