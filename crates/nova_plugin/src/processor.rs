//! The audio-thread side: one processor per activation, the host's side of the engine
//! (`crate::engine`). It reads the host's ports and events into the engine, and sends the
//! engine's audio and events back.
//!
//! Everything here is allocation-free after construction. Debug builds wrap `process` in
//! `nova_alloc_check::assert_no_alloc`, so an allocation in the framework or the DSP aborts
//! immediately (or, with `NOVA_ALLOC_CHECK=report`, is counted and logged).

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_plugin_api::{
    ActiveProcessor, AudioWorkgroup, HostTail, InactiveProcessor, InputEvent, ParamFlushContext,
    PluginResult, ProcessContext, ProcessStatus,
};

use crate::denormals::ScopedFlushToZero;
use crate::engine::{
    Engine, Links, MAX_SYSEX_EVENTS, Setup, SysExStaging, all_finite, mix_to_mono,
};
use crate::events::{Event, EventKind, from_input, record_note_state};
use crate::info::BusDirection;
use crate::plugin_dsp::{ActiveBuses, BlockOutput, Dsp, DspContext, Transport};
use crate::shared::{Shared, apply_host_param};

mod buffers;
mod drops;
mod editor_input;
mod host_events;
mod midi_map;
mod output;

use buffers::{read_main_input, read_port, write_channels_to, write_port};
use drops::{Capacities, DropReport};
use host_events::transport_from;
#[cfg(test)]
use host_events::ump_output;

/// Note queue size for a plugin that takes no notes (a host may still send a few).
const NO_NOTES_CAPACITY: usize = 16;

/// The processor for one activation.
pub(crate) struct NovaProcessor<D: Dsp> {
    engine: Engine<D>,
    shared: Arc<Shared>,
    host: HostLink,
    store: StoreSync,
    editor: EditorInput,
    ports: Ports,
    drops: DropReport,
    /// The block's output events in the order the host gets them.
    send_order: Vec<output::Queued>,
    /// Scratch for the signal taps' mono mix.
    mono: Vec<f32>,
    max_block: usize,
    /// Samples processed since activation.
    position: u64,
    /// Data the DSP handed back that the return slot couldn't take yet.
    retiring: Option<crate::data::Data>,
    /// MIDI-CI answered by the runtime (`Dsp::MIDI_CI`).
    ci: Option<crate::midi_ci::CiProcessor>,
    /// Whether to time this call for the load meter.
    load_watch: crate::load::LoadWatch,
}

/// What the host said about the current block, and what it was last told.
struct HostLink {
    transport: Option<Transport>,
    /// The host's audio workgroup, and the change count it was read at.
    workgroup: Option<AudioWorkgroup>,
    workgroup_seen: u32,
    offline: bool,
    /// The extra buses that are on this block.
    aux_active: ActiveBuses,
    /// The latency reported at activation; a DSP that reports another needs a restart.
    latency: u32,
    /// The tail last reported, to tell the host when it changes.
    reported_tail: u32,
    tail: Option<Box<dyn HostTail>>,
}

/// Where the processor is in reading the shared parameter store.
struct StoreSync {
    /// Parameter snapshot being read; handed to the engine only when consistent.
    incoming: Vec<f32>,
    /// State-load generation the DSP last saw (see `Shared::state_generation`).
    state_generation: u64,
    /// `ParamStore::changes` at the last full read of the store.
    changes: u64,
}

/// Scratch for what the editor sends between blocks.
struct EditorInput {
    /// SysEx for the next block's first chunk: the bytes, and each message's length. The
    /// editor's, and the host's from a call without audio.
    sysex: Vec<u8>,
    sysex_lengths: Vec<u32>,
    /// The binary message being delivered, and the DSP's answer to a request.
    bytes_in: Vec<u8>,
    bytes_answer: Vec<u8>,
}

impl EditorInput {
    /// `[audio-thread]` Keeps one SysEx message for the start of the next block; false
    /// (keeping nothing) when the list or the bytes are full.
    fn carry_sysex(&mut self, data: &[u8]) -> bool {
        if self.sysex_lengths.len() >= self.sysex_lengths.capacity()
            || self.sysex.len() + data.len() > self.sysex.capacity()
        {
            return false;
        }
        self.sysex.extend_from_slice(data);
        self.sysex_lengths.push(data.len() as u32);
        true
    }
}

/// Which host port each bus is.
struct Ports {
    aux_in: Vec<usize>,
    aux_out: Vec<usize>,
    has_main_output: bool,
}

/// The engine's links for this block. A free function, so the borrow is of these two
/// fields and the engine stays free to run.
#[inline]
fn links<'a>(shared: &'a Shared, host: &'a HostLink) -> Links<'a> {
    Links {
        to_editor: &shared.editor.to_editor,
        to_editor_bytes: &shared.editor.to_editor_bytes,
        to_main: &shared.main_thread.from_dsp,
        tasks: &shared.pipeline.tasks,
        transport: host.transport.as_ref(),
        workgroup: host.workgroup.as_ref(),
        aux_active: host.aux_active,
        offline: host.offline,
    }
}

impl<D: Dsp> NovaProcessor<D> {
    /// `[main-thread]` Builds the processor and the DSP. Allocates.
    pub(crate) fn new(
        shared: Arc<Shared>,
        sample_rate: f64,
        max_block: u32,
        host_tail: Option<Box<dyn HostTail>>,
    ) -> Self {
        let info = shared.info;
        let layout = shared.main_layout();
        let channels = layout.channels.max(1) as usize;
        let input_layout = info.has_main_input().then(|| shared.main_input_layout());
        let input_channels = input_layout.map_or(0, |layout| layout.channels as usize);
        let max_block = max_block.max(1) as usize;
        let values: Vec<f32> = (0..info.params.len())
            .map(|index| shared.params.get_at(index) as f32)
            .collect();
        let context = DspContext {
            sample_rate,
            max_block,
            min_block: (shared.host.min_block.load(Ordering::Acquire) as usize).clamp(1, max_block),
            channels,
            layout,
            input_layout,
            input_channels,
            is_instrument: info.is_instrument(),
            plugin_format: shared.constants.plugin_format,
        };
        shared.active.load.reset(sample_rate, max_block);
        // The DSP the DAW loaded, or in a debug build one from a hot-reloaded library.
        let mut dsp = crate::hot::DspSlot::<D>::create(&context, &values);
        // Main thread: the new DSP gets the current plugin data directly.
        // A copy, so the editor (nova.data.set) isn't blocked while a large file loads.
        let data = shared.pipeline.data.lock().clone();
        let prepared = (shared.constants.prepare)(&data, Some(sample_rate));
        if let Some(prepared) = prepared {
            drop(dsp.receive_data(prepared));
        }
        let latency = dsp.latency();
        shared.active.latency.store(latency, Ordering::Release);
        shared
            .host
            .restart_requested
            .store(false, Ordering::Release);
        shared.sources.set_sample_rate(sample_rate);
        // Hosts read the tail right after activation; report this DSP's, not the last one's.
        let tail = dsp.tail().frames();
        shared.active.tail.store(tail, Ordering::Relaxed);
        // Pools sized for what the plugin can receive: an effect without a note input
        // has no notes to queue, SysEx comes with a note input, binary editor messages
        // with an editor.
        let note_capacity = if crate::plugin_dsp::takes_notes(info) {
            D::EVENT_CAPACITY.max(64)
        } else {
            NO_NOTES_CAPACITY
        };
        let (sysex_events, editor_sysex_bytes) = if info.midi_input {
            (
                MAX_SYSEX_EVENTS,
                crate::shared::sysex_queue::MAX_EDITOR_SYSEX,
            )
        } else {
            (0, 0)
        };
        let payload_bytes = if info.ui.option == crate::UiOption::None {
            0
        } else {
            crate::MAX_PAYLOAD_BYTES
        };
        let output =
            BlockOutput::for_plugin(info, D::EVENT_CAPACITY, shared.midi.ci.get().is_some());
        Self {
            send_order: Vec::with_capacity(output.total_capacity()),
            store: StoreSync {
                incoming: values.clone(),
                state_generation: shared.state_generation.generation(),
                // Not the current count: the first block reads the store.
                changes: u64::MAX,
            },
            engine: Engine::new(
                dsp,
                Setup {
                    info,
                    sample_rate,
                    max_block,
                    channels,
                    input_channels,
                    values,
                    note_capacity,
                    sysex: SysExStaging::new(info.midi_input),
                    output,
                },
            ),
            host: HostLink {
                transport: None,
                workgroup: None,
                workgroup_seen: 0,
                offline: false,
                aux_active: ActiveBuses::ALL,
                latency,
                reported_tail: tail,
                tail: host_tail,
            },
            editor: EditorInput {
                sysex: Vec::with_capacity(editor_sysex_bytes),
                sysex_lengths: Vec::with_capacity(sysex_events),
                bytes_in: Vec::with_capacity(payload_bytes),
                bytes_answer: Vec::with_capacity(payload_bytes),
            },
            ports: Ports {
                aux_in: (0..info.aux_buses(BusDirection::Input).count())
                    .map(|index| index + usize::from(info.has_main_input()))
                    .collect(),
                aux_out: (0..info.aux_buses(BusDirection::Output).count())
                    .map(|index| index + usize::from(info.has_main_output()))
                    .collect(),
                has_main_output: info.has_main_output(),
            },
            drops: DropReport::new(sample_rate),
            mono: vec![0.0; max_block],
            max_block,
            position: 0,
            retiring: None,
            ci: shared.midi.ci.get().map(crate::midi_ci::CiProcessor::new),
            load_watch: crate::load::LoadWatch::new(sample_rate, &shared.active.load),
            shared,
        }
    }

    fn process_block(&mut self, context: &mut ProcessContext<'_>) -> ProcessStatus {
        let frames = context.frames_count as usize;
        self.shared.gestures.drain(&mut context.events.output);
        self.refresh_values();
        self.shared
            .pipeline
            .deliver(&mut self.engine.dsp, &mut self.retiring);
        // Messages and notes from the editor, before this block's own events.
        self.take_editor_input();
        self.host.transport = context.transport.map(transport_from);
        self.shared
            .host
            .take_workgroup(&mut self.host.workgroup, &mut self.host.workgroup_seen);
        self.host.offline = self.shared.host.offline.load(Ordering::Relaxed);
        self.host.aux_active = self.aux_active();
        self.engine.output.clear();
        self.send_midi_ci();

        if frames == 0 {
            // Hosts may deliver parameter changes and note-offs in a zero-length call; apply
            // them now and hand the notes and per-voice modulation to the DSP at the start
            // of the next block.
            for event in context.events.input.iter() {
                self.dispatch_event(&event, None);
            }
            return self.finish_block(context);
        }

        // A host that breaks its own max_block promise gets its block in chunks.
        let mut start = 0;
        while start < frames {
            let end = (start + self.max_block).min(frames);
            self.process_chunk(context, start, end, end == frames);
            start = end;
        }
        self.finish_block(context)
    }

    /// Reads the parameter store, and notices a state load. A load in progress or one that
    /// overlapped the read keeps the previous block's values; the next block retries.
    /// Editor and host edits to single parameters don't change the generation.
    fn refresh_values(&mut self) {
        // Nothing stored and no state loaded since the last read (most blocks): the
        // values are what the engine already holds.
        let changes = self.shared.params.changes();
        if changes == self.store.changes
            && self.shared.state_generation.generation() == self.store.state_generation
        {
            return;
        }
        let (incoming, params) = (&mut self.store.incoming, &self.shared.params);
        let read = self.shared.state_generation.read(|| {
            for (index, value) in incoming.iter_mut().enumerate() {
                *value = params.get_at(index) as f32;
            }
        });
        let Some(((), generation)) = read else {
            return;
        };
        self.store.changes = changes;
        self.engine.params.set_all_base(&self.store.incoming);
        if generation != self.store.state_generation {
            self.store.state_generation = generation;
            self.engine.state_loaded();
            self.shared.sources.notes.all_off(self.position);
        }
    }

    /// Processes `[start, end)` of the host's block. `last` takes events at or past the end.
    fn process_chunk(
        &mut self,
        context: &mut ProcessContext<'_>,
        start: usize,
        end: usize,
        last: bool,
    ) {
        let frames = end - start;
        self.engine.begin_chunk(start, frames);
        let buses = &mut self.engine.buses;
        for (bus, &port) in buses.aux_in.iter_mut().zip(&self.ports.aux_in) {
            read_port(&mut context.audio, port, bus, start, frames);
        }
        // The main port's channels, resolved once for reading the input and writing the
        // output.
        let mut main_port = context.audio.port_pair(0);
        let mut main = main_port.as_mut().and_then(|port| port.channels().ok());
        // The input as given and the work buffers, in one pass over the host's input (a
        // mono input feeds every output channel; inputs past the output count stay in
        // `main_in`). Instruments have no main input and start from silence.
        read_main_input(
            main.as_mut(),
            &mut buses.main_in,
            &mut buses.work,
            start,
            frames,
        );
        if start == 0 {
            // SysEx that waited for a block with audio (the editor's, and the host's from
            // zero-length calls, which never get here), at its start.
            self.drops.pending.sysex += self
                .engine
                .sysex
                .queue_carried(&self.editor.sysex, &self.editor.sysex_lengths);
            self.editor.sysex.clear();
            self.editor.sysex_lengths.clear();
        }
        if self.shared.input_tap.is_enabled() {
            mix_to_mono(&self.engine.buses.work, &mut self.mono[..frames]);
            self.shared.input_tap.write(&self.mono[..frames]);
        }

        // One walk over the host's events: the engine splits the chunk at parameter
        // changes and queues notes and SysEx for their segments. Events arrive in time
        // order, so everything at or before a split is queued before the segment ending
        // there runs.
        for event in context.events.input.iter() {
            let absolute = event.time() as usize;
            if absolute < start || (absolute >= end && !last) {
                continue;
            }
            // Out-of-spec hosts put events at time == frames. A span takes events with
            // time < end, so clamp them to the last sample, or a note-off there is lost and
            // the note sticks.
            let time = (absolute - start).min(frames.saturating_sub(1));
            self.dispatch_event(&event, Some(time));
        }
        self.engine
            .run_remaining(frames, &links(&self.shared, &self.host));
        if !self.shared.pipeline.tasks.is_empty() && self.shared.pipeline.worker.note_task() {
            // The first task: the worker polls for tasks from now on, once the main
            // thread has started it.
            self.shared.host.lifecycle.request_callback();
        }

        self.engine.apply_bypass(frames);
        // A NaN or infinity reaching the host can mute a bus or a whole session (or hurt
        // speakers through a limiter that passes inf). The test rides along with the copy
        // to the host; a block that fails it is silenced (written again as zeros) and the
        // DSP reset, so a NaN stuck in a filter's state doesn't keep the plugin muted.
        let buses = &mut self.engine.buses;
        let main_finite = if self.ports.has_main_output {
            write_channels_to(main.as_mut(), &buses.work, start, frames)
        } else {
            all_finite(&buses.work, frames)
        };
        let mut non_finite = !main_finite;
        if !main_finite {
            buses.silence_main(frames);
            if self.ports.has_main_output {
                write_channels_to(main.as_mut(), &buses.work, start, frames);
            }
        }
        // Extra outputs (a multi-out synth's buses) the same way.
        for (bus, &port) in self.ports.aux_out.iter().enumerate() {
            if !write_port(&mut context.audio, port, &buses.aux_out[bus], start, frames) {
                buses.silence_aux_out(bus, frames);
                write_port(&mut context.audio, port, &buses.aux_out[bus], start, frames);
                non_finite = true;
            }
        }
        if non_finite {
            self.engine.recover_from_non_finite();
        }
        if self.shared.output_tap.is_enabled() {
            mix_to_mono(&self.engine.buses.work, &mut self.mono[..frames]);
            self.shared.output_tap.write(&self.mono[..frames]);
        }
        self.position += frames as u64;
    }

    /// `[audio-thread]` Takes one host event: at `time` in the current chunk, or with
    /// `None` in a call without audio, where values apply now and notes (and per-voice
    /// modulation) wait for the start of the next block.
    fn dispatch_event(&mut self, event: &InputEvent<'_>, time: Option<usize>) {
        match event {
            InputEvent::ParamValue(param) => {
                self.split_before(time);
                if let Some((index, value)) =
                    apply_host_param(&self.shared, param.param_id, param.value)
                {
                    self.engine.params.set_base(index, value as f32);
                }
            }
            InputEvent::MidiSysex(sysex) => self.queue_sysex(sysex.data, time),
            InputEvent::ParamMod(modulation) => {
                let Some(index) = self.shared.params.index_of(modulation.param_id) else {
                    return;
                };
                if !modulation.amount.is_finite() {
                    return;
                }
                if modulation.note_id < 0 && modulation.key < 0 && modulation.channel < 0 {
                    // Mono modulation: the whole plugin hears it, split like automation.
                    self.split_before(time);
                    self.shared.host.set_modulation(index, modulation.amount);
                    self.engine.params.set_modulation(index, modulation.amount);
                } else {
                    // Aimed at a voice: the DSP's voices apply it.
                    let note = Event {
                        time: 0,
                        kind: EventKind::ParamMod {
                            param: index,
                            note_id: modulation.note_id,
                            key: u8::try_from(modulation.key).ok().filter(|key| *key < 128),
                            channel: u8::try_from(modulation.channel)
                                .ok()
                                .filter(|channel| *channel < 16),
                            amount: modulation.amount,
                        },
                    };
                    self.engine.queue_notes(
                        std::iter::once(note),
                        time,
                        &links(&self.shared, &self.host),
                    );
                }
            }
            _ => {
                if let Some(mapped) = self.midi_controller(event) {
                    // A mapped controller sets its parameter (a learn it completed sets
                    // nothing); either way it isn't MIDI for the DSP.
                    if let Some((index, value)) = mapped {
                        self.split_before(time);
                        self.engine.params.set_base(index, value as f32);
                        // Sent with the DSP's events at the block's end, in time order.
                        let at = time.map_or(0, |time| self.engine.block_time(time));
                        self.engine.output.push_controller_value(at, index, value);
                    }
                } else if let Some(note) = from_input(event) {
                    record_note_state(
                        &self.shared.sources.notes,
                        &note,
                        self.position + time.unwrap_or(0) as u64,
                    );
                    self.shared.editor.mirror_midi(&note);
                    self.feed_midi_state(event, &note);
                    // A MIDI 2.0 note's attribute follows it.
                    self.engine.queue_notes(
                        std::iter::once(note).chain(crate::events::follow_up(event)),
                        time,
                        &links(&self.shared, &self.host),
                    );
                }
            }
        }
    }

    /// Before a value changes at `time` in the chunk, lets the engine run the DSP up to
    /// there. Nothing to run in a call without audio.
    #[inline]
    fn split_before(&mut self, time: Option<usize>) {
        if let Some(time) = time {
            self.engine
                .split_before(time, &links(&self.shared, &self.host));
        }
    }

    /// `[audio-thread]` Queues one host SysEx message at `time` in the chunk: MIDI-CI for
    /// this plugin goes to the worker, the rest into the pool for the DSP (and a copy to
    /// the editor when it listens). In a call without audio (`None`) there is no chunk to
    /// hold it and its bytes live in the host's buffer only for the call, so it is copied
    /// to wait for the start of the next block.
    fn queue_sysex(&mut self, data: &[u8], time: Option<usize>) {
        if let Some(ci) = self.shared.midi.ci.get() {
            use crate::midi_ci::Route;
            let route = crate::midi_ci::route(data, ci.muid());
            // MIDI-CI for this plugin is answered on the worker.
            if route != Route::Dsp && !ci.incoming.push(data) {
                self.drops.pending.sysex += 1;
            }
            if route == Route::Runtime {
                return;
            }
        }
        let queued = match time {
            Some(time) => self.engine.sysex.queue(time, data),
            None => self.editor.carry_sysex(data),
        };
        if !queued {
            self.drops.pending.sysex += 1;
            return;
        }
        if self.shared.editor.midi_wanted.load(Ordering::Relaxed) {
            // Dropped when the editor's queue is full.
            self.shared.editor.host_sysex.push(data);
        }
    }

    fn finish_block(&mut self, context: &mut ProcessContext<'_>) -> ProcessStatus {
        self.send_output(&mut context.events.output);
        let output = &self.engine.output;
        if output.restart {
            self.shared.host.request_restart();
        }
        // Transport requests go to the host from the main thread.
        let mut requested = false;
        for request in output.transport.iter().flatten() {
            requested |= self.shared.host.transport_requests.push(*request);
        }
        if requested {
            self.shared.host.lifecycle.request_callback();
        }
        // MIDI-CI properties the DSP changed: the worker sends them to subscribers.
        if output.ci_notify != 0
            && let Some(ci) = self.shared.midi.ci.get()
        {
            ci.notify.fetch_or(output.ci_notify, Ordering::AcqRel);
        }
        self.warn_of_drops();
        if self.engine.dsp.latency() != self.host.latency {
            self.shared.host.request_restart();
        }
        if let Some(count) = self.engine.dsp.voice_count() {
            self.shared
                .active
                .voice_count
                .store(count, Ordering::Relaxed);
        }
        let tail = self.engine.dsp.tail();
        let frames = tail.frames();
        self.shared.active.tail.store(frames, Ordering::Relaxed);
        if frames != self.host.reported_tail {
            // CLAP tail.changed is [audio-thread]; hosts (and clap-wrapper's VST3
            // getTailSamples) re-read the tail after it.
            self.host.reported_tail = frames;
            if let Some(host_tail) = self.host.tail.as_mut() {
                host_tail.changed();
            }
        }
        // What the host may do when the input goes quiet. With a tail, keep calling for as
        // long as the reported tail (CLAP_PROCESS_TAIL), since quiet output alone could be
        // the gap between two echoes. Without one, sleep once the output is quiet too. An
        // infinite tail never sleeps. A note effect has no output to be quiet: it keeps
        // being called, or an arpeggiator would stop between the keys it holds.
        if !self.shared.info.has_main_output() {
            return ProcessStatus::Continue;
        }
        match tail {
            crate::Tail::Infinite => ProcessStatus::Continue,
            crate::Tail::Samples(samples) if samples > 0 => ProcessStatus::Tail,
            _ => ProcessStatus::ContinueIfNotQuiet,
        }
    }

    /// Adds what this block dropped or silenced to the running counts, and warns of
    /// them when a report is due ([`DropReport`]: at most one a second of audio).
    fn warn_of_drops(&mut self) {
        let pending = &mut self.drops.pending;
        pending.non_finite_blocks += std::mem::take(&mut self.engine.non_finite_blocks);
        pending.notes += std::mem::take(&mut self.engine.notes.dropped);
        pending.output += std::mem::take(&mut self.engine.output.dropped);
        if let Some(ci) = self.ci.as_mut() {
            pending.midi_ci += std::mem::take(&mut ci.dropped);
        }
        // This library's allocations, and those a reloaded DSP's own checker counted.
        #[cfg(debug_assertions)]
        for (count, size) in [
            nova_alloc_check::take_violations(),
            self.engine.dsp.take_alloc_violations(),
        ]
        .into_iter()
        .flatten()
        {
            pending.allocations += count;
            pending.last_allocation_bytes = size;
        }
        if let Some(drops) = self.drops.take_due(self.position) {
            drops.warn(&Capacities {
                notes: self.engine.notes.capacity(),
                output: self.engine.output.capacity,
            });
        }
    }

    /// The extra buses the host has switched on.
    fn aux_active(&self) -> ActiveBuses {
        let info = self.shared.info;
        let [inputs, outputs] = &self.shared.ports.active;
        ActiveBuses::from_ports(
            inputs.load(Ordering::Relaxed),
            info.has_main_input(),
            outputs.load(Ordering::Relaxed),
            info.has_main_output(),
        )
    }
}

impl<D: Dsp> ActiveProcessor for NovaProcessor<D> {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn reset(&mut self) {
        realtime(|| {
            self.engine.reset();
            self.shared.sources.notes.all_off(self.position);
        });
    }

    fn stop_processing(&mut self) {
        realtime(|| self.engine.dsp.stop_processing());
    }

    fn process(&mut self, mut context: ProcessContext<'_>) -> PluginResult<ProcessStatus> {
        // `process` only ever runs on an audio thread, so flush-to-zero may stay on there
        // (the other callbacks restore the host's mode; see `realtime`).
        let _ftz = match D::FLUSH_TO_ZERO {
            crate::FlushToZero::Thread => {
                crate::denormals::flush_to_zero_on_this_thread();
                None
            }
            crate::FlushToZero::PerCall => Some(ScopedFlushToZero::enter()),
        };
        Ok(check_alloc(|| {
            let frames = context.frames_count as usize;
            let started = self.load_watch.start(&self.shared.active.load, frames);
            let status = self.process_block(&mut context);
            self.shared.active.load.finish(started, frames);
            status
        }))
    }

    fn flush_params(&mut self, mut context: ParamFlushContext<'_>) -> PluginResult<()> {
        realtime(|| flush(&self.shared, &mut context));
        Ok(())
    }
}

/// Processor used while the plugin is inactive: applies parameter flushes only.
pub(crate) struct InactiveNovaProcessor(pub(crate) Arc<Shared>);

impl InactiveProcessor for InactiveNovaProcessor {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }

    fn flush_params(&mut self, mut context: ParamFlushContext<'_>) -> PluginResult<()> {
        flush(&self.0, &mut context);
        Ok(())
    }
}

fn flush(shared: &Shared, context: &mut ParamFlushContext<'_>) {
    for event in context.events.input.parameter_values() {
        apply_host_param(shared, event.param_id, event.value);
    }
    shared.gestures.drain(&mut context.events.output);
}

/// Runs an audio-thread callback other than `process` with flush-to-zero on (the host's
/// mode restored afterwards: these may run on the main thread) and, in debug builds,
/// aborting on any allocation.
#[inline]
fn realtime<T>(f: impl FnOnce() -> T) -> T {
    let _ftz = ScopedFlushToZero::enter();
    check_alloc(f)
}

/// In debug builds, runs `f` aborting on any allocation (or counting them, with
/// `NOVA_ALLOC_CHECK=report`).
#[inline]
fn check_alloc<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(debug_assertions)]
    {
        nova_alloc_check::assert_no_alloc(f)
    }
    #[cfg(not(debug_assertions))]
    {
        f()
    }
}

#[cfg(test)]
mod tests;
