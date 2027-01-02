//! The rack's audio thread: the host's buses, notes and transport into the slot graph,
//! the macros into their slots' plugins, and the graph's output back.

use std::any::Any;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_graph::EventBuffer;
use nova_plugin_api::layout::ChannelLayout;
use nova_plugin_api::{
    ActiveProcessor, AudioChannelPair, AudioPortChannels, HostTail, InactiveProcessor, InputEvent,
    OutputEvent, ParamFlushContext, ParamValueEvent, PluginResult, ProcessContext, ProcessStatus,
};

use super::automation::AutomationSender;
use super::layout::RackLayout;
use super::params::host_param;
use super::shared::Shared;
use crate::slot_graph::SlotGraphProcessor;

pub(crate) struct RackProcessor {
    shared: Arc<Shared>,
    graph: SlotGraphProcessor,
    host_tail: Option<Box<dyn HostTail>>,
    /// The graph's input channels: every input bus's, main first.
    inputs: Vec<Vec<f32>>,
    /// The graph's output channels, the same way.
    outputs: Vec<Vec<f32>>,
    /// Each input bus's channels among `inputs`.
    input_buses: Vec<Range<usize>>,
    /// Each output bus's channels among `outputs`.
    output_buses: Vec<Range<usize>>,
    max_block: usize,
    events_in: EventBuffer,
    events_out: EventBuffer,
    automation: AutomationSender,
}

/// Each bus's channels among a side's, bus after bus at its layout's width.
fn bus_ranges(layouts: &[&ChannelLayout]) -> Vec<Range<usize>> {
    let mut first = 0;
    layouts
        .iter()
        .map(|layout| {
            let range = first..first + layout.channels as usize;
            first = range.end;
            range
        })
        .collect()
}

/// A note or MIDI event, for the editor's note light.
fn is_note(event: &InputEvent<'_>) -> bool {
    matches!(
        event,
        InputEvent::NoteOn(_)
            | InputEvent::NoteOff(_)
            | InputEvent::NoteChoke(_)
            | InputEvent::NoteExpression(_)
            | InputEvent::Midi(_)
            | InputEvent::MidiSysex(_)
            | InputEvent::Midi2(_)
    )
}

/// Whether the host has bus `index` on.
fn is_on(mask: u64, index: usize) -> bool {
    index >= 64 || mask >> index & 1 == 1
}

impl RackProcessor {
    /// `[main-thread]` Allocates everything `process` uses, for the buses at `layout`.
    pub(crate) fn new(
        shared: Arc<Shared>,
        graph: SlotGraphProcessor,
        host_tail: Option<Box<dyn HostTail>>,
        layout: &RackLayout,
        max_block: usize,
    ) -> Self {
        let input_buses = bus_ranges(&layout.inputs);
        let output_buses = bus_ranges(&layout.outputs);
        let channels = |buses: &[Range<usize>]| buses.last().map_or(0, |bus| bus.end);
        Self {
            inputs: vec![vec![0.0; max_block]; channels(&input_buses)],
            outputs: vec![vec![0.0; max_block]; channels(&output_buses)],
            input_buses,
            output_buses,
            max_block,
            shared,
            graph,
            host_tail,
            events_in: EventBuffer::default(),
            events_out: EventBuffer::default(),
            automation: AutomationSender::default(),
        }
    }

    /// The macro's value as the hosted parameter it drives, at `time`: only its slot's
    /// plugin hears it.
    fn send_macro(&self, index: usize, time: u32) {
        if let Some(plain) = self.shared.macros[index].plain() {
            // Dropped only past the hundreds of changes a slot takes in one block.
            self.graph
                .set_param(plain.to, time, plain.param_id, plain.value);
        }
    }
}

impl ActiveProcessor for RackProcessor {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn reset(&mut self) {
        self.graph.reset();
    }

    fn process(&mut self, mut context: ProcessContext<'_>) -> PluginResult<ProcessStatus> {
        // Not the outputs' length: a note effect has none, and its events still need the
        // block's frames.
        let frames = (context.frames_count as usize).min(self.max_block);
        self.events_in.clear();
        self.events_out.clear();
        // First: they are at the block's start.
        self.automation.send(
            &self.shared.automation,
            self.shared.spec.macro_ids,
            &mut context.events.output,
        );
        for index in 0..self.shared.macros.len() {
            if self.shared.macros[index]
                .pending
                .swap(false, Ordering::AcqRel)
            {
                self.send_macro(index, 0);
            }
        }
        let mut notes = false;
        for event in context.events.input.iter() {
            match &event {
                InputEvent::ParamValue(change) => {
                    if let Some(index) = host_param(&self.shared, change.param_id, change.value) {
                        self.send_macro(index, change.time);
                    }
                }
                // A controller bound to a macro (or being learnt) moves the macro instead
                // of reaching the plugin; the host hears the macro's new value.
                InputEvent::Midi(midi)
                    if midi.data[0] & 0xF0 == 0xB0
                        && let Some(moved) = self.shared.midi_learn.control_change(
                            midi.data[0] & 0x0F,
                            midi.data[1],
                            midi.data[2],
                        ) =>
                {
                    self.shared.macros[moved.index].value.set(moved.value);
                    self.send_macro(moved.index, midi.time);
                    if let Some(&param_id) = self.shared.spec.macro_ids.get(moved.index) {
                        let _ = context.events.output.try_push(OutputEvent::ParamValue(
                            ParamValueEvent {
                                time: midi.time,
                                param_id,
                                value: moved.value,
                                note_id: -1,
                                port_index: -1,
                                channel: -1,
                                key: -1,
                            },
                        ));
                    }
                }
                other => {
                    notes |= is_note(other);
                    super::events::forward(other, &mut self.events_in);
                }
            }
        }
        let transport = context.transport.map(crate::transport::graph_transport);
        if let Some(transport) = &transport {
            self.shared
                .playing
                .store(transport.playing, Ordering::Release);
        }

        // Each input bus at its channels among the graph's inputs; a bus the host has off,
        // or gives fewer channels than its layout's, is silent there.
        let active = self.shared.bus_active[0].load(Ordering::Acquire);
        for (index, bus) in self.input_buses.iter().enumerate() {
            let buffers = &mut self.inputs[bus.clone()];
            let mut copied = 0;
            if is_on(active, index)
                && let Some(mut pair) = context.audio.port_pair(index)
                && let Ok(AudioPortChannels::F32(mut channels)) = pair.channels()
            {
                copied = channels.input_channel_count().min(buffers.len());
                for (channel, buffer) in buffers[..copied].iter_mut().enumerate() {
                    let buffer = &mut buffer[..frames];
                    let pair = channels.channel_pair(channel);
                    match pair.as_ref().and_then(AudioChannelPair::input) {
                        Some(samples) => buffer.copy_from_slice(&samples[..frames]),
                        None => buffer.fill(0.0),
                    }
                }
            }
            for buffer in &mut buffers[copied..] {
                buffer[..frames].fill(0.0);
            }
        }
        nova_alloc_check::assert_no_alloc(|| {
            self.graph.process_block(
                frames,
                &self.inputs,
                &mut self.outputs,
                (&self.events_in, &mut self.events_out),
                transport.as_ref(),
            );
            for event in self.events_out.iter() {
                if let Some(event) = super::events::to_host(&self.events_out, event) {
                    // Only notes and MIDI go back to the host.
                    notes = true;
                    context.events.output.try_push(event);
                }
            }
        });
        // Each output bus from its channels; an inactive one is left alone, and channels
        // past its layout's are silent.
        let active = self.shared.bus_active[1].load(Ordering::Acquire);
        for (index, bus) in self.output_buses.iter().enumerate() {
            if !is_on(active, index) {
                continue;
            }
            let Some(mut pair) = context.audio.port_pair(index) else {
                continue;
            };
            if let Ok(AudioPortChannels::F32(mut channels)) = pair.channels() {
                let samples = &self.outputs[bus.clone()];
                for channel in 0..channels.output_channel_count() {
                    if let Some(mut pair) = channels.channel_pair(channel)
                        && let Some(out) = pair.output_mut()
                    {
                        match samples.get(channel) {
                            Some(samples) => out[..frames].copy_from_slice(&samples[..frames]),
                            None => out[..frames].fill(0.0),
                        }
                    }
                }
            }
        }
        if notes {
            self.shared.note_activity.store(true, Ordering::Release);
        }
        if self.shared.tail_dirty.swap(false, Ordering::AcqRel)
            && let Some(host_tail) = self.host_tail.as_mut()
        {
            host_tail.changed();
        }
        Ok(ProcessStatus::Continue)
    }

    fn flush_params(&mut self, mut context: ParamFlushContext<'_>) -> PluginResult<()> {
        self.automation.send(
            &self.shared.automation,
            self.shared.spec.macro_ids,
            &mut context.events.output,
        );
        for change in context.events.input.parameter_values() {
            if let Some(index) = host_param(&self.shared, change.param_id, change.value) {
                self.shared.macros[index]
                    .pending
                    .store(true, Ordering::Release);
            }
        }
        Ok(())
    }
}

/// The rack while inactive: parameter flushes only.
pub(crate) struct InactiveRack {
    shared: Arc<Shared>,
    automation: AutomationSender,
}

impl InactiveRack {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            automation: AutomationSender::default(),
        }
    }
}

impl InactiveProcessor for InactiveRack {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn flush_params(&mut self, mut context: ParamFlushContext<'_>) -> PluginResult<()> {
        self.automation.send(
            &self.shared.automation,
            self.shared.spec.macro_ids,
            &mut context.events.output,
        );
        let (mut macros, mut bypass) = (false, false);
        for change in context.events.input.parameter_values() {
            match host_param(&self.shared, change.param_id, change.value) {
                Some(index) => {
                    self.shared.macros[index]
                        .pending
                        .store(true, Ordering::Release);
                    macros = true;
                }
                None => bypass = true,
            }
        }
        // Hosts flush inactive plugins on the main thread: the macros apply now. The
        // bypass, and the macros when the main side is busy, wait for the next callback.
        let applied = macros
            && self
                .shared
                .with_main(|main, shared| main.apply_macros_inactive(shared))
                .is_some();
        if bypass || (macros && !applied) {
            self.shared.request_callback();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
