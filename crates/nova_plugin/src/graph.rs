//! A plugin's [`Dsp`] as a node of a `nova_graph` processor graph (feature `graph`).

use std::sync::Arc;

use nova_graph::{ContextParts, Event, EventKind, Node, NodeLayout, ProcessContext, block_chunks};

use crate::data::WorkerNext;
use crate::engine::{Engine, Links, from_dsp, to_dsp};
use crate::payload::ByteQueue;
use crate::plugin_dsp::{ActiveBuses, Message};
use crate::shared::DataPipeline;
use crate::{Data, Dsp, PluginFormat, PluginInfo, Sample, Transport};

mod events;

/// A Nova plugin's [`Dsp`] as a graph node, without building or loading a plugin. It runs
/// on the engine the plugin's processor uses, so blocks split at parameter changes
/// ([`Dsp::MIN_SEGMENT`]), parameters smooth, the bypass parameter crossfades and a block
/// with a NaN or infinity comes out silent, as in a host.
///
/// Events in: notes, chokes and expressions; MIDI 1.0 and 2.0 messages and SysEx; and
/// [`EventKind::ParamValue`] with `param_id` the parameter's index in `PARAMS` and `value`
/// its plain value, applied at its sample. Events out: the notes, expressions, MIDI 1.0
/// messages and SysEx the DSP sends, and note ends. An instrument has no audio inputs; an
/// effect takes as many channels as it outputs.
///
/// [`Block::spawn_task`](crate::Block::spawn_task) works as in a plugin: from
/// [`prepare`](Node::prepare) on, the node keeps a background thread that runs the tasks
/// and hands their results to the DSP (it looks for tasks about 20 times a second, whether
/// or not the DSP queues any). Nothing reads what the DSP sends to an editor or to
/// the main thread: a graph has neither, and those queues are never drained.
pub struct DspNode<D: Dsp> {
    info: &'static PluginInfo,
    channels: usize,
    running: Option<Running<D>>,
}

impl<D: Dsp> std::fmt::Debug for DspNode<D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DspNode")
            .field("plugin", &self.info.id)
            .field("channels", &self.channels)
            .field("prepared", &self.running.is_some())
            .finish_non_exhaustive()
    }
}

impl<D: Dsp> DspNode<D> {
    /// A node with `channels` output channels; the DSP is created at `prepare`, with
    /// every parameter at its default.
    pub fn new(info: &'static PluginInfo, channels: usize) -> Self {
        Self {
            info,
            channels,
            running: None,
        }
    }
}

/// The DSP between `prepare` and the next `prepare` or the node's end.
struct Running<D: Dsp> {
    info: &'static PluginInfo,
    engine: Engine<D>,
    max_block: usize,
    /// Tasks on their way to the worker, and their results on the way back.
    pipeline: Arc<DataPipeline>,
    /// Data the DSP handed back that the return queue couldn't take yet.
    retiring: Option<Data>,
    transport: Option<Transport>,
    /// The queues to an editor and to the main thread, which a graph has neither of.
    unread: nova_sync::SpscRing<Message>,
    unread_bytes: ByteQueue,
}

impl<D: Dsp> Running<D> {
    fn new(info: &'static PluginInfo, sample_rate: f64, max_block: usize, channels: usize) -> Self {
        let pipeline = Arc::new(DataPipeline::new());
        let weak = Arc::downgrade(&pipeline);
        pipeline.worker.start(info.name, move |_| {
            let Some(pipeline) = weak.upgrade() else {
                return WorkerNext::Stop;
            };
            pipeline.run_tasks(sample_rate, D::run_task);
            // The audio thread can't wake the worker and a graph has no main-thread
            // callback to do it, so the worker looks for tasks at every poll, even for a
            // DSP that never queues one.
            WorkerNext::Poll
        });
        Self {
            info,
            engine: Engine::hostless(
                info,
                sample_rate,
                max_block,
                channels,
                PluginFormat::Offline,
            ),
            max_block,
            pipeline,
            retiring: None,
            transport: None,
            unread: nova_sync::SpscRing::new(1),
            unread_bytes: ByteQueue::new(0),
        }
    }

    fn process(&mut self, context: ContextParts<'_>) {
        let ContextParts {
            frames,
            inputs,
            outputs,
            events_in,
            events_out,
            transport,
        } = context;
        let engine = &mut self.engine;
        self.pipeline.deliver(&mut engine.dsp, &mut self.retiring);
        self.transport = transport.map(events::transport);
        let links = Links {
            to_editor: &self.unread,
            to_editor_bytes: &self.unread_bytes,
            to_main: &self.unread,
            tasks: &self.pipeline.tasks,
            transport: self.transport.as_ref(),
            workgroup: None,
            aux_active: ActiveBuses::ALL,
            offline: false,
        };
        engine.output.clear();
        let info = self.info;
        let is_instrument = info.is_instrument();
        let mut events = events_in.iter().peekable();
        let dispatch = |engine: &mut Engine<D>, event: &Event, time: Option<usize>| match event.kind
        {
            EventKind::ParamValue {
                param_id, value, ..
            } => {
                let index = param_id as usize;
                if let Some(spec) = info.params.get(index) {
                    if let Some(time) = time {
                        engine.split_before(time, &links);
                    }
                    engine.params.set_base(index, spec.clamp(value) as f32);
                }
            }
            // Its bytes live in the graph's buffer for this call only, so without a
            // block to deliver it in it is dropped.
            EventKind::SysEx { .. } => {
                if let (Some(time), Some(data)) = (time, events_in.sysex(event)) {
                    engine.sysex.queue(time, data);
                }
            }
            _ => {
                if let Some(input) = events::input(event)
                    && let Some(note) = crate::events::from_input(&input)
                {
                    let notes = std::iter::once(note).chain(crate::events::follow_up(&input));
                    engine.queue_notes(notes, time, &links);
                }
            }
        };
        let _ftz = crate::denormals::ScopedFlushToZero::enter();
        if frames == 0 {
            // No audio to place them in: values apply now and notes wait for the next block.
            nova_alloc_check::assert_no_alloc(|| {
                events
                    .by_ref()
                    .for_each(|event| dispatch(engine, event, None));
            });
        }
        // A block longer than the node was prepared for is run in pieces.
        for chunk in block_chunks(frames, self.max_block) {
            let len = chunk.len();
            engine.begin_chunk(chunk.start, len);
            let input = |index: usize| inputs.get(index).map(|input| &input[chunk.clone()]);
            for (index, buffer) in engine.buses.main_in.iter_mut().enumerate() {
                match input(index) {
                    Some(input) => to_dsp(input, &mut buffer[..len]),
                    None => buffer[..len].fill(D::Sample::ZERO),
                }
            }
            for (index, buffer) in engine.buses.work.iter_mut().enumerate() {
                match input(index).filter(|_| !is_instrument) {
                    Some(input) => to_dsp(input, &mut buffer[..len]),
                    None => buffer[..len].fill(D::Sample::ZERO),
                }
            }
            // Debug builds abort on an allocation here, as the plugin's processor does.
            nova_alloc_check::assert_no_alloc(|| {
                // An event timed past the block lands on its last sample.
                let last = chunk.end == frames;
                while let Some(event) =
                    events.next_if(|event| last || (event.time as usize) < chunk.end)
                {
                    let time = (event.time as usize).min(chunk.end - 1) - chunk.start;
                    dispatch(engine, event, Some(time));
                }
                engine.run_remaining(len, &links);
                engine.apply_bypass(len);
                engine.silence_non_finite(len);
            });
            for (output, work) in outputs.iter_mut().zip(&engine.buses.work) {
                from_dsp(&work[..len], &mut output[chunk.clone()]);
            }
        }
        let output = &engine.output;
        for note in &output.notes {
            crate::events::to_output(note, |event| {
                if let Some(event) = events::output(&event) {
                    events_out.push(event);
                }
            });
        }
        for end in &output.note_ends {
            events_out.push(events::note_end(end));
        }
        for span in &output.sysex {
            events_out.push_sysex(span.time, 0, span.bytes(&output.sysex_pool));
        }
    }
}

impl<D: Dsp> Drop for Running<D> {
    fn drop(&mut self) {
        // Waits for a task that is running, up to the worker's join timeout: a longer one
        // finishes on its own, and the library waits for it before it is unloaded.
        self.pipeline.worker.stop();
    }
}

impl<D: Dsp> Node for DspNode<D> {
    fn layout(&self) -> NodeLayout {
        let outputs = self.channels as u32;
        NodeLayout {
            audio_inputs: if self.info.is_instrument() {
                0
            } else {
                outputs
            },
            audio_outputs: outputs,
            event_input: true,
            event_output: true,
        }
    }

    fn latency(&self) -> u32 {
        self.running
            .as_ref()
            .map_or(0, |running| running.engine.dsp.latency())
    }

    fn name(&self) -> &str {
        self.info.name
    }

    fn prepare(&mut self, sample_rate: f64, max_block: usize) {
        // The previous DSP and its worker go first: one worker per node.
        self.running = None;
        self.running = Some(Running::new(
            self.info,
            sample_rate,
            max_block.max(1),
            self.channels,
        ));
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        if let Some(running) = self.running.as_mut() {
            running.process(context.parts());
        }
    }

    fn reset(&mut self) {
        if let Some(running) = self.running.as_mut() {
            running.engine.reset();
        }
    }
}

#[cfg(test)]
mod tests;
