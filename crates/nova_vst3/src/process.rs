//! One `process` call: the host's events and parameter queues merged into the core's
//! sorted event list, its bus buffers into the core's port buffers, and the plugin's
//! output events back into VST3's.
//!
//! Everything here runs on the audio thread from buffers sized at activation: no
//! allocation, no locks beyond the processor's own `try_lock`.

use std::ops::Range;

use nova_format_runtime::{Held, MAX_BLOCK_EVENTS, MAX_SYSEX_BYTES, Outcome};
use nova_plugin_api::{
    ActiveProcessor, AudioProcessBuffer, EventBuffer, EventLists, HostNote, InactiveProcessor,
    InputEvent, InputEventBlock, InputEventQueue, InputEvents, MidiEvent, MidiSysexEvent,
    NoteExpression, NoteExpressionEvent, OutputEvents, ParamFlushContext, ParamValueEvent,
    ProcessContext, SampleFormat, TransportEvent, ValidatedBuffers,
};
use vst3::ComRef;
use vst3::Steinberg::Vst::Event_::EventTypes_::{
    kChordEvent, kDataEvent, kNoteExpressionValueEvent, kNoteOffEvent, kNoteOnEvent,
    kPolyPressureEvent, kScaleEvent,
};
use vst3::Steinberg::Vst::{
    DataEvent_, Event, IEventList, IEventListTrait, IParamValueQueue, IParamValueQueueTrait,
    IParameterChanges, IParameterChangesTrait, ProcessData, SymbolicSampleSizes_,
};
use vst3::Steinberg::kResultOk;

use crate::convert::{
    chord_of_event, expression_from_vst3, expression_value_in, scale_of_event, update_transport,
};
use crate::instance::{Instance, Setup};
use crate::params::{AFTERTOUCH, PITCH_BEND, PROGRAM_CHANGE, ParamKind, ParamTable};

mod host_edits;
mod output;
mod ports;

use host_edits::HostEdits;
use output::Gestures;
use ports::Ports;

/// Notes the input side remembers for poly pressure and note expressions by note ID.
const ACTIVE_NOTES: usize = 512;
/// Notes the output side remembers to pair note offs and expressions with their IDs.
const OUTPUT_NOTES: usize = 256;
/// The first note ID given to a note the plugin sends without one: far from the small IDs
/// plugins choose.
const FIRST_INVENTED_NOTE_ID: i32 = 0x4000_0000;

#[derive(Clone, Copy, Default)]
struct Note {
    used: bool,
    note_id: i32,
    port: i16,
    channel: i16,
    key: i16,
}

impl Note {
    /// Whether the slot holds a sounding note with `note_id`.
    fn has_id(&self, note_id: i32) -> bool {
        self.used && self.note_id == note_id
    }

    /// Whether the slot holds a sounding note on `key` of `channel` of `port`.
    fn plays(&self, port: i16, channel: i16, key: i16) -> bool {
        self.used && self.port == port && self.channel == channel && self.key == key
    }
}

/// A silence mask with a bit for each of `count` channels (VST3 masks hold 64).
fn all_channels(count: usize) -> u64 {
    if count >= 64 {
        u64::MAX
    } else {
        (1u64 << count) - 1
    }
}

/// Whether `channel` and `key` address a MIDI note, as a VST3 note event must.
fn is_midi_note(channel: i16, key: i16) -> bool {
    (0..=15).contains(&channel) && (0..=127).contains(&key)
}

/// The processor's per-activation buffers and the bookkeeping that spans blocks.
///
/// The three event buffers sit beside the rest (`state`) so that filling or draining one
/// can borrow the whole of the state without taking the buffer out of the struct.
pub(crate) struct Block {
    input_events: InputEventQueue,
    /// A chunk's events, when the host's block is longer than the plugin's.
    chunk_events: InputEventQueue,
    output_events: EventBuffer,
    state: BlockState,
}

struct BlockState {
    /// The instance's table, replaced through its hand-off after a rescan.
    params: Held<ParamTable>,
    format: SampleFormat,
    max_block: usize,
    inputs: Ports,
    outputs: Ports,
    /// The last buffer check the ports passed, kept while no channel pointer has moved.
    validated: Option<ValidatedBuffers>,
    inputs_active: Vec<bool>,
    outputs_active: Vec<bool>,
    input_port_by_bus: Vec<u16>,
    output_bus_by_port: Vec<Option<usize>>,
    /// Where the output events of the chunk being written start in the host's block.
    output_offset: u32,
    /// The frames of the chunk being written: output event times are kept inside it.
    output_frames: u32,
    sample_rate: f64,
    active_notes: [Note; ACTIVE_NOTES],
    next_active_note: usize,
    output_notes: [Note; OUTPUT_NOTES],
    next_note_id: i32,
    transport: TransportEvent,
    gestures: Gestures,
    host_edits: HostEdits,
    /// The plugin takes MPE: a note's tuning and poly pressure reach it as note
    /// expressions, not MIDI.
    mpe: bool,
}

// SAFETY: the raw channel pointers point into the block's own scratch or at the host's
// buffers for one call; the block moves between threads only with the processor lock.
unsafe impl Send for BlockState {}

impl Block {
    /// `[non-realtime]`: allocates everything the audio thread will use.
    pub(crate) fn new(instance: &Instance, setup: &Setup) -> Self {
        let max_block = setup.max_block.max(1) as usize;
        let buses = instance.buses.lock();
        let channels = |is_input| {
            buses
                .list(is_input)
                .iter()
                .map(|bus| bus.channels)
                .collect()
        };
        let active = |is_input| buses.list(is_input).iter().map(|bus| bus.active).collect();
        let params = Held::new(instance.table());
        let mpe = params.mpe();
        Self {
            input_events: InputEventQueue::with_capacity(MAX_BLOCK_EVENTS),
            chunk_events: InputEventQueue::with_capacity(MAX_BLOCK_EVENTS),
            output_events: EventBuffer::with_capacity(MAX_BLOCK_EVENTS, MAX_SYSEX_BYTES),
            state: BlockState {
                params,
                format: setup.sample_format,
                max_block,
                inputs: Ports::new(channels(true), max_block, setup.sample_format, true),
                outputs: Ports::new(channels(false), max_block, setup.sample_format, false),
                validated: None,
                inputs_active: active(true),
                outputs_active: active(false),
                input_port_by_bus: buses.input_port_by_bus.clone(),
                output_bus_by_port: buses.output_bus_by_port.clone(),
                output_offset: 0,
                output_frames: 0,
                sample_rate: setup.sample_rate,
                active_notes: [Note::default(); ACTIVE_NOTES],
                next_active_note: 0,
                output_notes: [Note::default(); OUTPUT_NOTES],
                next_note_id: FIRST_INVENTED_NOTE_ID,
                transport: TransportEvent::default(),
                gestures: Gestures::new(),
                host_edits: HostEdits::new(),
                mpe,
            },
        }
    }

    /// The host switched a bus on or off while active. `[realtime-safe]`
    pub(crate) fn set_bus_active(&mut self, is_input: bool, index: usize, active: bool) {
        let list = if is_input {
            &mut self.state.inputs_active
        } else {
            &mut self.state.outputs_active
        };
        if let Some(slot) = list.get_mut(index) {
            *slot = active;
        }
    }

    /// The table the audio thread reads.
    #[cfg(test)]
    pub(crate) fn table(&self) -> &std::sync::Arc<ParamTable> {
        &self.state.params
    }

    /// The parameters the plugin still has a gesture open on, for the host to hear ended
    /// when the block goes.
    pub(crate) fn open_gestures(&self) -> impl Iterator<Item = u32> + '_ {
        self.state.gestures.unfinished()
    }

    /// One block. `[realtime-safe]`
    ///
    /// # Safety
    ///
    /// `data` must be the host's process data for this call.
    pub(crate) unsafe fn process(
        &mut self,
        instance: &Instance,
        processor: &mut dyn ActiveProcessor,
        data: &mut ProcessData,
    ) {
        let Self {
            input_events,
            chunk_events,
            output_events,
            state,
        } = self;
        // A table the UI thread rebuilt (the user's presets, a rescan) since the last block.
        state.params.refresh(&instance.table_handoff);
        let frames = data.numSamples.max(0) as usize;
        // SAFETY: the caller's contract: the host's context for the call, or null.
        let context = unsafe { data.processContext.as_ref() };
        update_transport(&mut state.transport, context);
        instance.note_transport(state.transport.flags);
        let mut block = input_events.begin();
        state.host_edits.begin(instance, &mut block);
        // SAFETY: the caller's contract: the host's lists for the call, or null.
        unsafe {
            state.read_events(data.inputEvents, &mut block, frames);
            state.read_parameter_changes(instance, data.inputParameterChanges, &mut block, frames);
        }
        state.host_edits.end(&mut block, frames);
        if block.dropped() > 0 {
            nova_log::rtwarn!("vst3: {} input events dropped", block.dropped());
        }
        let input = block.events();
        let format = if data.symbolicSampleSize == SymbolicSampleSizes_::kSample64 as i32 {
            SampleFormat::F64
        } else {
            SampleFormat::F32
        };
        if frames == 0 || format != state.format {
            if frames > 0 {
                nova_log::rtwarn!("vst3: process in a sample size setupProcessing didn't set");
                // The plugin can't write this block's buffers: what the host plays must
                // not be whatever they held.
                // SAFETY: the caller's contract.
                unsafe { silence_outputs(data) };
            }
            state.output_frames = 0;
            output_events.clear();
            let flushed = processor.flush_params(ParamFlushContext::new(EventLists {
                input: InputEvents::from_slice(input),
                output: OutputEvents::from_buffer(output_events),
            }));
            if let Err(error) = flushed {
                nova_log::rterror!("vst3: the parameter flush failed: {error}");
            }
            // SAFETY: the caller's contract: the host's output lists for the call.
            unsafe { state.write_outputs(instance, output_events, data) };
        } else if frames <= state.max_block {
            output_events.clear();
            // SAFETY: the caller's contract: the host's buses and lists for the call.
            unsafe {
                state.render(instance, processor, output_events, data, 0..frames, input);
                state.write_outputs(instance, output_events, data);
            }
        } else {
            // `quirks::prepared_chunks`: more than `setupProcessing` allowed. The host
            // reads SysEx bytes from the output pool after the call, so the pool is
            // emptied once and each chunk's messages are stored after the last one's.
            output_events.clear();
            for (start, len) in crate::quirks::prepared_chunks(frames, state.max_block) {
                let end = start + len;
                let mut chunk = chunk_events.begin();
                for event in input {
                    let time = event.time() as usize;
                    if time >= start && (time < end || end == frames) {
                        chunk.push(
                            event
                                .clone()
                                .at(time.saturating_sub(start).min(len - 1) as u32),
                        );
                    }
                }
                state.output_offset = start as u32;
                output_events.clear_events();
                // SAFETY: the caller's contract, and `start + len <= frames`.
                unsafe {
                    state.render(
                        instance,
                        processor,
                        output_events,
                        data,
                        start..end,
                        chunk.events(),
                    );
                    state.write_outputs(instance, output_events, data);
                }
            }
            state.output_offset = 0;
        }
    }

    /// A parameter flush outside `process` (the idle tick, while the host isn't
    /// processing). `[non-realtime]`
    pub(crate) fn flush(&mut self, instance: &Instance, processor: &mut dyn ActiveProcessor) {
        self.state.output_frames = 0;
        self.output_events.clear();
        let flushed = processor.flush_params(ParamFlushContext::new(EventLists {
            input: InputEvents::empty(),
            output: OutputEvents::from_buffer(&mut self.output_events),
        }));
        if let Err(error) = flushed {
            log::warn!("vst3: the parameter flush failed: {error}");
        }
        // No host lists outside `process`: only the edits are taken.
        self.state
            .write_outputs_to(instance, &self.output_events, None, None);
    }

    /// A parameter flush while inactive, under the fault latch: a processor that panicked
    /// is not flushed again before the next activation. `[non-realtime]`
    pub(crate) fn flush_inactive(
        instance: &Instance,
        processor: &mut dyn InactiveProcessor,
        idle: &mut IdleFlush,
    ) {
        let IdleFlush { output, gestures } = idle;
        gestures.retry_owed_ends(&instance.edits);
        output.clear();
        let lists = EventLists {
            input: InputEvents::empty(),
            output: OutputEvents::from_buffer(output),
        };
        match instance.fault.run("vst3 inactive flush", || {
            processor.flush_params(ParamFlushContext::new(lists))
        }) {
            Outcome::Ran(Ok(())) => {}
            Outcome::Ran(Err(error)) => log::warn!("vst3: the parameter flush failed: {error}"),
            // What a processor that panicked left in the buffer is not passed on.
            Outcome::Panicked | Outcome::Latched => return,
        }
        let table = instance.table();
        for event in output.iter() {
            gestures.queue(&instance.edits, &table, &event);
        }
        gestures.report_dropped();
    }
}

/// Buffers for a parameter flush of the inactive processor, made once, and the gestures
/// the host heard begin there. A gesture stays open from one flush to the next, as an
/// editor's drag spans several idle ticks, until the plugin ends it or activates.
pub(crate) struct IdleFlush {
    output: EventBuffer,
    gestures: Gestures,
}

impl IdleFlush {
    pub(crate) fn new() -> Self {
        Self {
            output: EventBuffer::with_capacity(MAX_BLOCK_EVENTS, 0),
            gestures: Gestures::new(),
        }
    }

    /// Takes the gestures still open here, for the host to hear them end when the plugin
    /// activates: the active processor's blocks start with none open.
    pub(crate) fn take_open_gestures(&mut self) -> Vec<u32> {
        self.gestures.take_unfinished().collect()
    }
}

impl BlockState {
    /// Renders the `frames` of the host's buffers, with `input` (times from the first of
    /// them), adding the plugin's events to `output` (which the caller emptied), and sets
    /// the outputs' silence flags. `[realtime-safe]`
    ///
    /// # Safety
    ///
    /// `data` must be the host's process data for this call, with at least `frames.end`
    /// frames.
    unsafe fn render(
        &mut self,
        instance: &Instance,
        processor: &mut dyn ActiveProcessor,
        output: &mut EventBuffer,
        data: &mut ProcessData,
        frames: Range<usize>,
        input: &[InputEvent<'_>],
    ) {
        let (offset, len) = (frames.start, frames.len());
        let (inputs, outputs) = (
            data.numInputs.max(0) as usize,
            data.numOutputs.max(0) as usize,
        );
        // SAFETY: the caller's contract: the host's bus arrays hold `numInputs` and
        // `numOutputs` buses with `offset + len` frames in every channel, in the sample
        // size `process` checked against the one the ports were made for.
        let moved = unsafe {
            let inputs_moved =
                self.inputs
                    .bind(data.inputs, inputs, &self.inputs_active, offset, len);
            let outputs_moved =
                self.outputs
                    .bind(data.outputs, outputs, &self.outputs_active, offset, len);
            let inputs_copied = self.inputs.copy_aliased_inputs(&self.outputs, len);
            inputs_moved || outputs_moved || inputs_copied
        };
        self.output_frames = len as u32;
        let events = EventLists {
            input: InputEvents::from_slice(input),
            output: OutputEvents::from_buffer(output),
        };
        // The buffer check's verdict stands while every channel points where it did and
        // the block is no longer than the one checked.
        if moved {
            self.validated = None;
        }
        let proof = match self
            .validated
            .filter(|proof| len as u32 <= proof.frames_count())
        {
            Some(proof) => Ok(proof),
            None => {
                // SAFETY: each port's channel array is its pointer vector, which holds
                // the port's `channel_count` pointers (`Ports::new`).
                let checked = unsafe {
                    AudioProcessBuffer::validate(
                        &self.inputs.buffers,
                        &self.outputs.buffers,
                        len as u32,
                    )
                };
                self.validated = checked.ok();
                checked
            }
        };
        match proof {
            Ok(proof) => {
                // SAFETY: `bind` pointed every channel at `len` samples of the host's
                // buffers or of the block's scratch, both valid for the call; `proof` is
                // of these ports with these pointers (it is dropped when one moves) for a
                // block at least this long.
                let audio = unsafe {
                    AudioProcessBuffer::from_validated(
                        &self.inputs.buffers,
                        &mut self.outputs.buffers,
                        len as u32,
                        proof,
                    )
                };
                let transport = self.transport.advanced(offset as u32, self.sample_rate);
                let processed = processor.process(ProcessContext::new(
                    len as u32,
                    audio,
                    events,
                    Some(transport),
                ));
                if instance.fault.block_result("vst3", processed).is_none() {
                    // SAFETY: after the bind above, for the `len` frames it bound.
                    unsafe { self.outputs.silence(len) };
                }
            }
            Err(error) => {
                nova_log::rtwarn!("vst3: the host's buffers were refused: {error}");
                // The plugin can't write them: what the host plays must not be whatever
                // they held.
                // SAFETY: after the bind above, for the `len` frames it bound.
                unsafe { self.outputs.silence(len) };
            }
        }
        // SAFETY: the caller's contract, after the bind above.
        unsafe {
            self.outputs.finish_host_outputs(
                data.outputs,
                outputs,
                &self.outputs_active,
                offset,
                len,
                offset == 0,
            )
        };
    }

    /// # Safety
    ///
    /// `list` must be null or the host's event list for the call.
    unsafe fn read_events<'a>(
        &mut self,
        list: *mut IEventList,
        block: &mut InputEventBlock<'a>,
        frames: usize,
    ) {
        // SAFETY: guaranteed by the caller.
        let Some(list) = (unsafe { ComRef::from_raw(list) }) else {
            return;
        };
        // SAFETY: the host's list.
        let count = unsafe { list.getEventCount() };
        for index in 0..count {
            // SAFETY: `Event` is plain data the host fills.
            let mut event: Event = unsafe { std::mem::zeroed() };
            // SAFETY: as above.
            if unsafe { list.getEvent(index, &mut event) } != kResultOk {
                continue;
            }
            let time = clamp_offset(event.sampleOffset, frames);
            // Each event bus is one of the plugin's note input ports.
            let Some(&port) = usize::try_from(event.busIndex)
                .ok()
                .and_then(|bus| self.input_port_by_bus.get(bus))
            else {
                continue;
            };
            match u32::from(event.r#type) {
                t if t == kNoteOnEvent as u32 => {
                    // SAFETY: the event's type says which union member is set.
                    let on = unsafe { event.__field0.noteOn };
                    let note = HostNote {
                        time,
                        note_id: on.noteId,
                        port_index: port as i16,
                        channel: on.channel,
                        key: on.pitch,
                        velocity: f64::from(on.velocity),
                    };
                    block.push(InputEvent::NoteOn(note));
                    self.remember_input_note(&note);
                    if self.mpe && on.tuning != 0.0 {
                        block.push(InputEvent::NoteExpression(NoteExpressionEvent {
                            time,
                            expression: NoteExpression::Tuning,
                            note_id: on.noteId,
                            port_index: port as i16,
                            channel: on.channel,
                            key: on.pitch,
                            value: f64::from(on.tuning) * 0.01,
                        }));
                    }
                }
                t if t == kNoteOffEvent as u32 => {
                    // SAFETY: as above.
                    let off = unsafe { event.__field0.noteOff };
                    block.push(InputEvent::NoteOff(HostNote {
                        time,
                        note_id: off.noteId,
                        port_index: port as i16,
                        channel: off.channel,
                        key: off.pitch,
                        velocity: f64::from(off.velocity),
                    }));
                }
                t if t == kDataEvent as u32 => {
                    // SAFETY: as above.
                    let data = unsafe { event.__field0.data };
                    if data.r#type == DataEvent_::DataTypes_::kMidiSysEx as u32 {
                        let bytes = if data.bytes.is_null() || data.size == 0 {
                            &[][..]
                        } else {
                            // SAFETY: the host keeps `size` bytes alive for the call.
                            unsafe { std::slice::from_raw_parts(data.bytes, data.size as usize) }
                        };
                        block.push(InputEvent::MidiSysex(MidiSysexEvent {
                            time,
                            port_index: port,
                            data: bytes,
                        }));
                    }
                }
                t if t == kPolyPressureEvent as u32 => {
                    // SAFETY: as above.
                    let pressure = unsafe { event.__field0.polyPressure };
                    self.push_poly_pressure(block, time, port, &pressure);
                }
                t if t == kChordEvent as u32 => {
                    // SAFETY: as above.
                    let chord = unsafe { event.__field0.chord };
                    self.transport.chord = Some(chord_of_event(&chord));
                }
                t if t == kScaleEvent as u32 => {
                    // SAFETY: as above.
                    let scale = unsafe { event.__field0.scale };
                    self.transport.scale = Some(scale_of_event(&scale));
                }
                t if t == kNoteExpressionValueEvent as u32 => {
                    // SAFETY: as above.
                    let value = unsafe { event.__field0.noteExpressionValue };
                    let Some(expression) = expression_from_vst3(value.typeId) else {
                        continue;
                    };
                    // Every sounding note with that ID gets it, as through the wrapper.
                    for note in self
                        .active_notes
                        .iter()
                        .filter(|note| note.has_id(value.noteId))
                    {
                        block.push(InputEvent::NoteExpression(NoteExpressionEvent {
                            time,
                            expression,
                            note_id: value.noteId,
                            port_index: note.port,
                            channel: note.channel,
                            key: note.key,
                            value: expression_value_in(expression, value.value),
                        }));
                    }
                }
                _ => {}
            }
        }
    }

    /// Poly pressure goes to the sounding note the event's note ID names. An event with
    /// no ID (`-1`), or one whose ID no sounding note has, goes to the key and channel the
    /// event itself states, on the port its bus feeds.
    fn push_poly_pressure<'a>(
        &self,
        block: &mut InputEventBlock<'a>,
        time: u32,
        port: u16,
        pressure: &vst3::Steinberg::Vst::PolyPressureEvent,
    ) {
        let named = (pressure.noteId >= 0)
            .then(|| {
                let matching = |note: &&Note| note.has_id(pressure.noteId);
                // A note expression takes the last note with the ID, MIDI the first.
                if self.mpe {
                    self.active_notes.iter().rev().find(matching)
                } else {
                    self.active_notes.iter().find(matching)
                }
            })
            .flatten();
        let (port, channel, key) = match named {
            Some(note) => (note.port, note.channel, note.key),
            None => (port as i16, pressure.channel, pressure.pitch),
        };
        let (channel, key) = (channel & 0x0f, key & 0x7f);
        if self.mpe {
            block.push(InputEvent::NoteExpression(NoteExpressionEvent {
                time,
                expression: NoteExpression::Pressure,
                note_id: pressure.noteId,
                port_index: port,
                channel,
                key,
                value: f64::from(pressure.pressure),
            }));
        } else {
            block.push(InputEvent::Midi(MidiEvent {
                time,
                port_index: port as u16,
                data: nova_midi::message::poly_pressure(
                    channel as u8,
                    key as u8,
                    nova_midi::message::unit_to_7bit(f64::from(pressure.pressure)),
                ),
            }));
        }
    }

    fn remember_input_note(&mut self, note: &HostNote) {
        let slot = self
            .active_notes
            .iter()
            .position(|slot| !slot.used)
            .unwrap_or_else(|| {
                // Full: replace the oldest-placed slot in turn.
                self.next_active_note = (self.next_active_note + 1) % ACTIVE_NOTES;
                self.next_active_note
            });
        self.active_notes[slot] = Note {
            used: true,
            note_id: note.note_id,
            port: note.port_index,
            channel: note.channel,
            key: note.key,
        };
    }

    /// # Safety
    ///
    /// `changes` must be null or the host's parameter changes for the call.
    unsafe fn read_parameter_changes<'a>(
        &mut self,
        instance: &Instance,
        changes: *mut IParameterChanges,
        block: &mut InputEventBlock<'a>,
        frames: usize,
    ) {
        // SAFETY: guaranteed by the caller.
        let Some(changes) = (unsafe { ComRef::from_raw(changes) }) else {
            return;
        };
        // SAFETY: the host's list.
        let count = unsafe { changes.getParameterCount() };
        for index in 0..count {
            // SAFETY: as above.
            let Some(queue) =
                (unsafe { ComRef::<IParamValueQueue>::from_raw(changes.getParameterData(index)) })
            else {
                continue;
            };
            // SAFETY: the host's queue.
            let id = unsafe { queue.getParameterId() };
            if self.gestures.is_open(id) {
                continue;
            }
            let Some(param) = self.params.get(id) else {
                continue;
            };
            // SAFETY: as above.
            let points = unsafe { queue.getPointCount() };
            let point = |at: i32| {
                let (mut offset, mut value) = (0, 0.0);
                // SAFETY: as above.
                (unsafe { queue.getPoint(at, &mut offset, &mut value) } == kResultOk)
                    .then_some((offset, value))
            };
            match param.kind {
                ParamKind::PresetSelector => {
                    if let Some((_, value)) = point(points - 1) {
                        let index = (param.plain(value) + 0.5) as i64;
                        if index >= 0 {
                            instance.request_preset(index);
                        }
                    }
                }
                ParamKind::Midi {
                    channel,
                    controller,
                } => {
                    // Every point at its offset: a controller sweep within a block stays
                    // a sweep.
                    for at in 0..points {
                        let Some((offset, value)) = point(at) else {
                            continue;
                        };
                        let discrete = |steps: i32| {
                            let value = if value > 0.0 { value.min(1.0) } else { 0.0 };
                            steps.min((value * f64::from(steps + 1)) as i32)
                        };
                        let data = match controller {
                            c if c == AFTERTOUCH => [0xd0 | channel, discrete(127) as u8, 0],
                            c if c == PITCH_BEND => {
                                let bend = discrete(16383) as u16;
                                [
                                    0xe0 | channel,
                                    (bend & 0x7f) as u8,
                                    ((bend >> 7) & 0x7f) as u8,
                                ]
                            }
                            c if c == PROGRAM_CHANGE => [0xc0 | channel, discrete(127) as u8, 0],
                            c => [0xb0 | channel, c as u8, discrete(127) as u8],
                        };
                        block.push(InputEvent::from_midi1(
                            clamp_offset(offset, frames),
                            0,
                            data,
                        ));
                    }
                }
                ParamKind::Plugin { .. } => {
                    if point(points - 1)
                        .is_some_and(|(_, value)| self.host_edits.drops_stale(instance, id, value))
                    {
                        continue;
                    }
                    // Every point at its offset: the plugin's smoothing turns them into
                    // VST3's segments.
                    for at in 0..points {
                        let Some((offset, value)) = point(at) else {
                            continue;
                        };
                        block.push(InputEvent::ParamValue(ParamValueEvent {
                            time: clamp_offset(offset, frames),
                            param_id: param.plugin_id,
                            value: param.plain(value),
                            note_id: -1,
                            port_index: -1,
                            channel: -1,
                            key: -1,
                        }));
                    }
                }
            }
        }
    }
}

/// A host's sample offset inside the block (VST3 hosts send points at the block's end).
fn clamp_offset(offset: i32, frames: usize) -> u32 {
    let last = frames.saturating_sub(1) as i64;
    i64::from(offset).clamp(0, last.max(0)) as u32
}

/// Silences the outputs of a block the plugin can't write: hosts don't clear them, and
/// not all honour a refused `setProcessing`, so the last block would repeat.
///
/// # Safety
///
/// `data` must be the host's process data for the call.
pub(crate) unsafe fn silence_outputs(data: &mut ProcessData) {
    let frames = data.numSamples.max(0) as usize;
    if frames == 0 || data.outputs.is_null() {
        return;
    }
    for bus in 0..data.numOutputs.max(0) as usize {
        // SAFETY: the host's array holds `numOutputs` buses.
        let bus = unsafe { &mut *data.outputs.add(bus) };
        let channels = bus.numChannels.max(0) as usize;
        for channel in 0..channels {
            // SAFETY: the union holds the pointers of the sample size the data states, an
            // array of `numChannels` channels of `numSamples` samples each (the checks
            // skip arrays and channels the host left null).
            unsafe {
                if data.symbolicSampleSize == SymbolicSampleSizes_::kSample64 as i32 {
                    let buffers = bus.__field0.channelBuffers64;
                    if !buffers.is_null() && !(*buffers.add(channel)).is_null() {
                        std::slice::from_raw_parts_mut(*buffers.add(channel), frames).fill(0.0);
                    }
                } else {
                    let buffers = bus.__field0.channelBuffers32;
                    if !buffers.is_null() && !(*buffers.add(channel)).is_null() {
                        std::slice::from_raw_parts_mut(*buffers.add(channel), frames).fill(0.0);
                    }
                }
            }
        }
        bus.silenceFlags = all_channels(channels);
    }
}
