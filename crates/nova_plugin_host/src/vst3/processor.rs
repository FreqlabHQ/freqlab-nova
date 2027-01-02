//! [`Vst3Processor`], the audio-thread half of an instance: event and parameter
//! conversion, block splitting and the graph node.

use nova_midi::message::{pitch_bend_value, unit_from_7bit};

use super::*;

/// The audio-thread half of a [`Vst3Instance`]: processes without allocating; a graph
/// node. Parameter events take normalised values. MIDI 1.0 notes and poly pressure become
/// note events; controllers, channel pressure and pitch bend become changes of the
/// parameters the plugin's IMidiMapping names (per event bus: an event's port is its bus);
/// program changes select through the program-change parameter of the channel's unit.
/// What the plugin sends back becomes notes, note expressions (poly pressure among them),
/// SysEx, MIDI 1.0 (its legacy MIDI CC events) and parameter changes.
pub struct Vst3Processor {
    pub(super) plugin: Arc<Plugin>,
    params_in: Arc<SpscRing<(u32, f64)>>,
    params_out: Arc<SpscRing<(u32, f64)>>,
    scratch: Scratch,
    _pointers: (Pointers, Pointers),
    in_buses: Vec<NovaVst3Buffer>,
    out_buses: Vec<NovaVst3Buffer>,
    events: Vec<NovaVst3Event>,
    params: Vec<NovaVst3ParamPoint>,
    out_events: Vec<NovaVst3Event>,
    out_params: Vec<NovaVst3ParamPoint>,
    chunk_events: EventBuffer,
    input_channels: usize,
    output_channels: usize,
    sample_rate: f64,
    max_block: usize,
    latency: u32,
    precision: Precision,
    sample_time: i64,
    errors: u32,
    mismatched: bool,
    name: String,
    /// Parameter values set while the plugin was inactive, sent with the first blocks.
    pub(super) backlog: Vec<(u32, f64)>,
    /// MIDI controller → parameter, per bus and channel (IMidiMapping, read at activation).
    pub(super) midi_map: Vec<u32>,
    /// Program change → (parameter, step count), per bus and channel.
    pub(super) program_map: Vec<(u32, i32)>,
}

// SAFETY: pointers into the processor's own buffers; called from one thread at a time.
unsafe impl Send for Vst3Processor {}

fn bus_buffers(pointers: &mut Pointers) -> Vec<NovaVst3Buffer> {
    match pointers {
        Pointers::F32(ports) => ports
            .iter_mut()
            .map(|port| NovaVst3Buffer {
                channels: port.len() as i32,
                data: port.as_mut_ptr() as *mut *mut c_void,
            })
            .collect(),
        Pointers::F64(ports) => ports
            .iter_mut()
            .map(|port| NovaVst3Buffer {
                channels: port.len() as i32,
                data: port.as_mut_ptr() as *mut *mut c_void,
            })
            .collect(),
    }
}

impl Vst3Processor {
    #[expect(
        clippy::too_many_arguments,
        reason = "one activation's parts, passed once"
    )]
    pub(super) fn new(
        plugin: Arc<Plugin>,
        params_in: Arc<SpscRing<(u32, f64)>>,
        params_out: Arc<SpscRing<(u32, f64)>>,
        inputs: &[u32],
        outputs: &[u32],
        full: (&[u32], &[u32]),
        sample_rate: f64,
        max_block: usize,
        latency: u32,
        precision: Precision,
        name: String,
    ) -> Self {
        let input_channels = inputs.iter().map(|&c| c as usize).sum();
        let output_channels = outputs.iter().map(|&c| c as usize).sum();
        let mut scratch = Scratch::new(precision, input_channels, output_channels, max_block);
        let mut in_pointers = scratch.pointers(true, inputs);
        let mut out_pointers = scratch.pointers(false, outputs);
        let mut in_buses = bus_buffers(&mut in_pointers);
        let mut out_buses = bus_buffers(&mut out_pointers);
        // Buses switched off keep their channel count, without buffers.
        for (buses, full) in [(&mut in_buses, full.0), (&mut out_buses, full.1)] {
            for (bus, &channels) in buses.iter_mut().zip(full) {
                if bus.channels == 0 && channels > 0 {
                    *bus = NovaVst3Buffer {
                        channels: channels as i32,
                        data: ptr::null_mut(),
                    };
                }
            }
        }
        Self {
            plugin,
            params_in,
            params_out,
            scratch,
            _pointers: (in_pointers, out_pointers),
            in_buses,
            out_buses,
            events: Vec::with_capacity(nova_graph::DEFAULT_EVENT_CAPACITY),
            params: Vec::with_capacity(nova_graph::DEFAULT_EVENT_CAPACITY + QUEUE),
            out_events: vec![NovaVst3Event::default(); OUT_EVENTS],
            out_params: vec![NovaVst3ParamPoint::default(); QUEUE],
            chunk_events: EventBuffer::default(),
            input_channels,
            output_channels,
            sample_rate,
            max_block,
            latency,
            precision,
            sample_time: 0,
            errors: 0,
            mismatched: false,
            name,
            backlog: Vec::new(),
            midi_map: Vec::new(),
            program_map: Vec::new(),
        }
    }

    /// The precision the plugin processes in (chosen before activation with
    /// [`Vst3Instance::set_precision`]).
    pub fn precision(&self) -> Precision {
        self.precision
    }

    /// Process calls that failed (their output was silenced).
    pub fn process_errors(&self) -> u32 {
        self.errors
    }

    /// Processes `frames` frames (longer blocks are split), or as many as the shortest
    /// buffer holds; see [`ClapProcessor::process_block`](crate::ClapProcessor::process_block).
    pub fn process_block(
        &mut self,
        frames: usize,
        inputs: &[Vec<f32>],
        outputs: &mut [Vec<f32>],
        events: (&EventBuffer, &mut EventBuffer),
        transport: Option<&Transport>,
    ) {
        self.run(&mut Block::f32(frames, inputs, outputs, events, transport));
    }

    /// As [`process_block`](Self::process_block) with 64-bit buffers: handed to the plugin
    /// as they are when it was activated in [`Precision::F64`], converted otherwise.
    pub fn process_block_f64(
        &mut self,
        frames: usize,
        inputs: &[Vec<f64>],
        outputs: &mut [Vec<f64>],
        events: (&EventBuffer, &mut EventBuffer),
        transport: Option<&Transport>,
    ) {
        self.run(&mut Block::f64(frames, inputs, outputs, events, transport));
    }

    fn run(&mut self, block: &mut Block<'_>) {
        let frames = block.frames;
        if self.mismatched
            || !self.plugin.active.load(Ordering::Acquire)
            || self.plugin.faults.overran()
        {
            block.silence(0, frames);
            return;
        }
        for chunk in block_chunks(frames, self.max_block) {
            self.chunk_events
                .assign_window(block.events_in, chunk.clone());
            self.process_chunk(block, chunk.start, chunk.len());
        }
    }

    fn convert_events(&mut self) {
        self.events.clear();
        self.params.clear();
        while self.params.len() < self.params.capacity() {
            let Some((id, value)) = self.backlog.pop().or_else(|| self.params_in.pop()) else {
                break;
            };
            self.params.push(NovaVst3ParamPoint {
                id,
                offset: 0,
                value,
            });
        }
        for event in &self.chunk_events {
            if self.events.len() == self.events.capacity() {
                break;
            }
            let note = |kind: i32, target: NoteTarget, velocity: f64| NovaVst3Event {
                kind,
                offset: event.time as i32,
                channel: target.channel.max(0),
                pitch: target.key,
                velocity: velocity as f32,
                note_id: target.note_id,
                bus: target.port.max(0) as i32,
                ..NovaVst3Event::default()
            };
            let converted = match event.kind {
                EventKind::NoteOn {
                    note: target,
                    velocity,
                } if target.key >= 0 => Some(note(EVENT_NOTE_ON, target, velocity)),
                EventKind::NoteOff {
                    note: target,
                    velocity,
                } if target.key >= 0 => Some(note(EVENT_NOTE_OFF, target, velocity)),
                EventKind::NoteChoke { note: target } if target.key >= 0 => {
                    Some(note(EVENT_NOTE_OFF, target, 0.0))
                }
                EventKind::Midi { port, data } => {
                    let (status, key, velocity) = (data[0] & 0xf0, data[1] & 0x7f, data[2] & 0x7f);
                    let target = NoteTarget {
                        port: port as i16,
                        channel: i16::from(data[0] & 0x0f),
                        key: i16::from(key),
                        note_id: -1,
                    };
                    match status {
                        0x90 if velocity > 0 => {
                            Some(note(EVENT_NOTE_ON, target, unit_from_7bit(velocity)))
                        }
                        0x80 | 0x90 => Some(note(EVENT_NOTE_OFF, target, unit_from_7bit(velocity))),
                        0xa0 => Some(note(EVENT_POLY_PRESSURE, target, unit_from_7bit(velocity))),
                        0xc0 => {
                            let row = midi_row(usize::from(port), data[0] & 0x0f);
                            if let Some(&(id, steps)) = self.program_map.get(row)
                                && id != NO_PARAM
                                && self.params.len() < self.params.capacity()
                            {
                                let value = if steps > 0 {
                                    (f64::from(key) / f64::from(steps)).min(1.0)
                                } else {
                                    0.0
                                };
                                self.params.push(NovaVst3ParamPoint {
                                    id,
                                    offset: event.time as i32,
                                    value,
                                });
                            }
                            None
                        }
                        // VST3 has no controller events: controllers, pressure and bend
                        // reach a plugin as the parameters its IMidiMapping names.
                        0xb0 | 0xd0 | 0xe0 => {
                            let (controller, value) = match status {
                                0xb0 => (key as usize, unit_from_7bit(velocity)),
                                0xd0 => (CHANNEL_PRESSURE as usize, unit_from_7bit(key)),
                                _ => (
                                    PITCH_BEND as usize,
                                    f64::from(pitch_bend_value(data)) / 16383.0,
                                ),
                            };
                            let row = midi_row(usize::from(port), data[0] & 0x0f);
                            let id = self
                                .midi_map
                                .get(row * CONTROLLERS + controller)
                                .copied()
                                .unwrap_or(NO_PARAM);
                            if id != NO_PARAM && self.params.len() < self.params.capacity() {
                                self.params.push(NovaVst3ParamPoint {
                                    id,
                                    offset: event.time as i32,
                                    value,
                                });
                            }
                            None
                        }
                        _ => None,
                    }
                }
                EventKind::NoteExpression {
                    expression: Expression::Pressure,
                    note: target,
                    value,
                } if target.key >= 0 => {
                    Some(note(EVENT_POLY_PRESSURE, target, value.clamp(0.0, 1.0)))
                }
                EventKind::NoteExpression {
                    expression,
                    note: target,
                    value,
                } => expression_to_vst3(expression, value).map(|(type_id, normalized)| {
                    NovaVst3Event {
                        kind: EVENT_NOTE_EXPRESSION,
                        offset: event.time as i32,
                        note_id: target.note_id,
                        expression: type_id,
                        value: normalized,
                        ..NovaVst3Event::default()
                    }
                }),
                EventKind::SysEx { port, .. } => {
                    self.chunk_events.sysex(event).map(|bytes| NovaVst3Event {
                        kind: EVENT_SYSEX,
                        offset: event.time as i32,
                        bytes: bytes.as_ptr(),
                        size: bytes.len() as u32,
                        bus: port as i32,
                        ..NovaVst3Event::default()
                    })
                }
                EventKind::ParamValue {
                    param_id, value, ..
                } => {
                    if self.params.len() < self.params.capacity() {
                        self.params.push(NovaVst3ParamPoint {
                            id: param_id,
                            offset: event.time as i32,
                            value: value.clamp(0.0, 1.0),
                        });
                    }
                    None
                }
                _ => None,
            };
            if let Some(converted) = converted {
                self.events.push(converted);
            }
        }
    }

    fn process_chunk(&mut self, block: &mut Block<'_>, offset: usize, frames: usize) {
        self.scratch.load(&block.audio, offset, frames);
        self.convert_events();
        let transport = block.transport.map(|t| {
            let mut valid = 0;
            let mut set = |bit: u32, known: bool| {
                if known {
                    valid |= bit;
                }
            };
            set(TRANSPORT_TEMPO, t.tempo.is_some());
            set(TRANSPORT_BEATS, t.position_beats.is_some());
            set(TRANSPORT_TIME_SIGNATURE, t.time_signature.is_some());
            set(TRANSPORT_BAR, t.bar_start_beats.is_some());
            set(TRANSPORT_LOOP, t.loop_beats.is_some());
            let project_samples = project_samples(t, self.sample_rate, offset);
            set(TRANSPORT_SAMPLES, project_samples.is_some());
            let (numerator, denominator) = t.time_signature.unwrap_or((4, 4));
            let (loop_start, loop_end) = t.loop_beats.unwrap_or((0.0, 0.0));
            NovaVst3Transport {
                playing: i32::from(t.playing),
                recording: i32::from(t.recording),
                looping: i32::from(t.looping),
                tempo: t.tempo.unwrap_or(120.0),
                beats: t.position_beats.unwrap_or(0.0),
                bar_start: t.bar_start_beats.unwrap_or(0.0),
                loop_start,
                loop_end,
                numerator: i32::from(numerator),
                denominator: i32::from(denominator),
                valid,
                project_samples: project_samples.unwrap_or(0),
            }
        });
        let mut process = NovaVst3Process {
            frames: frames as i32,
            sample_time: self.sample_time,
            sample_rate: self.sample_rate,
            num_inputs: self.in_buses.len() as i32,
            inputs: self.in_buses.as_mut_ptr(),
            num_outputs: self.out_buses.len() as i32,
            outputs: self.out_buses.as_mut_ptr(),
            events: self.events.as_ptr(),
            event_count: self.events.len() as i32,
            params: self.params.as_ptr(),
            param_count: self.params.len() as i32,
            transport: transport.as_ref().map_or(ptr::null(), |t| t as *const _),
            out_events: self.out_events.as_mut_ptr(),
            out_event_capacity: self.out_events.len() as i32,
            out_event_count: 0,
            out_params: self.out_params.as_mut_ptr(),
            out_param_capacity: self.out_params.len() as i32,
            out_param_count: 0,
        };
        let faults = &self.plugin.faults;
        // SAFETY: every pointer is valid for the call and the buffers hold `frames`.
        let result =
            faults.during_process(|| unsafe { nova_vst3_process(self.plugin.raw, &mut process) });
        self.sample_time += frames as i64;
        if !self.scratch.verify_output(frames, faults) {
            block.silence(offset, frames);
            return;
        }
        if result != 0 {
            self.errors = self.errors.saturating_add(1);
            block.silence(offset, frames);
            return;
        }
        self.scratch.store(&mut block.audio, offset, frames);
        let base = offset as u32;
        // An event the plugin timed outside the chunk lands on its last frame.
        let last = frames.saturating_sub(1) as i32;
        for out in &self.out_events[..process.out_event_count.clamp(0, OUT_EVENTS as i32) as usize]
        {
            let time = base + out.offset.clamp(0, last) as u32;
            let target = NoteTarget {
                port: out.bus as i16,
                channel: out.channel,
                key: out.pitch,
                note_id: out.note_id,
            };
            let kind = match out.kind {
                EVENT_NOTE_ON => EventKind::NoteOn {
                    note: target,
                    velocity: f64::from(out.velocity),
                },
                EVENT_NOTE_OFF => EventKind::NoteOff {
                    note: target,
                    velocity: f64::from(out.velocity),
                },
                EVENT_POLY_PRESSURE => EventKind::NoteExpression {
                    expression: Expression::Pressure,
                    note: target,
                    value: f64::from(out.velocity),
                },
                EVENT_NOTE_EXPRESSION => {
                    let Some((expression, value)) = expression_from_vst3(out.expression, out.value)
                    else {
                        continue;
                    };
                    EventKind::NoteExpression {
                        expression,
                        note: NoteTarget {
                            port: out.bus as i16,
                            channel: -1,
                            key: -1,
                            note_id: out.note_id,
                        },
                        value,
                    }
                }
                EVENT_LEGACY_MIDI => {
                    let packed = out.note_id as u32;
                    EventKind::Midi {
                        port: out.bus.max(0) as u16,
                        data: [packed as u8, (packed >> 8) as u8, (packed >> 16) as u8],
                    }
                }
                EVENT_SYSEX if !out.bytes.is_null() => {
                    // SAFETY: the plugin's bytes, valid until its next process call.
                    let bytes = unsafe { std::slice::from_raw_parts(out.bytes, out.size as usize) };
                    block
                        .events_out
                        .push_sysex(time, out.bus.max(0) as u16, bytes);
                    continue;
                }
                _ => continue,
            };
            block.events_out.push(Event { time, kind });
        }
        for point in &self.out_params[..process.out_param_count.clamp(0, QUEUE as i32) as usize] {
            if !point.value.is_finite() {
                continue;
            }
            // A full queue (the main thread not polling) drops the controller's copy; the
            // event still carries the change.
            self.params_out.push((point.id, point.value));
            block.events_out.push(Event {
                time: base + point.offset.clamp(0, last) as u32,
                kind: EventKind::ParamValue {
                    param_id: point.id,
                    note: NoteTarget::ALL,
                    value: point.value,
                },
            });
        }
    }
}

/// VST3's note expression type IDs (`NoteExpressionTypeIDs`).
mod type_id {
    pub(super) const VOLUME: u32 = 0;
    pub(super) const PAN: u32 = 1;
    pub(super) const TUNING: u32 = 2;
    pub(super) const VIBRATO: u32 = 3;
    pub(super) const EXPRESSION: u32 = 4;
    pub(super) const BRIGHTNESS: u32 = 5;
}

/// A note expression as VST3's type ID and normalised value (0..1). Pressure has no type:
/// it goes as poly pressure.
fn expression_to_vst3(expression: Expression, value: f64) -> Option<(u32, f64)> {
    let (id, normalized) = match expression {
        Expression::Volume => (type_id::VOLUME, value / 4.0),
        Expression::Pan => (type_id::PAN, (value + 1.0) / 2.0),
        Expression::Tuning => (type_id::TUNING, 0.5 + value / 240.0),
        Expression::Vibrato => (type_id::VIBRATO, value),
        Expression::Expression => (type_id::EXPRESSION, value),
        Expression::Brightness => (type_id::BRIGHTNESS, value),
        Expression::Pressure => return None,
    };
    Some((id, normalized.clamp(0.0, 1.0)))
}

/// A VST3 note expression value as Nova's expression and its units.
fn expression_from_vst3(id: u32, value: f64) -> Option<(Expression, f64)> {
    Some(match id {
        type_id::VOLUME => (Expression::Volume, value * 4.0),
        type_id::PAN => (Expression::Pan, value * 2.0 - 1.0),
        type_id::TUNING => (Expression::Tuning, (value - 0.5) * 240.0),
        type_id::VIBRATO => (Expression::Vibrato, value),
        type_id::EXPRESSION => (Expression::Expression, value),
        type_id::BRIGHTNESS => (Expression::Brightness, value),
        _ => return None,
    })
}

impl std::fmt::Debug for Vst3Processor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vst3Processor")
            .field("name", &self.name)
            .field("sample_rate", &self.sample_rate)
            .field("max_block", &self.max_block)
            .field("input_channels", &self.input_channels)
            .field("output_channels", &self.output_channels)
            .field("latency", &self.latency)
            .field("precision", &self.precision)
            .field("errors", &self.errors)
            .finish_non_exhaustive()
    }
}

impl Drop for Vst3Processor {
    fn drop(&mut self) {
        self.plugin.release_processor();
    }
}

impl Node for Vst3Processor {
    fn layout(&self) -> NodeLayout {
        NodeLayout {
            audio_inputs: self.input_channels as u32,
            audio_outputs: self.output_channels as u32,
            event_input: true,
            event_output: true,
        }
    }

    fn latency(&self) -> u32 {
        self.latency
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn prepare(&mut self, sample_rate: f64, _max_block: usize) {
        self.mismatched = sample_rate != self.sample_rate;
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        self.run(&mut Block::from_context(context));
    }

    fn reset(&mut self) {
        // SAFETY: the processor keeps the plugin alive and active; restarting processing
        // is an audio-thread call between blocks, as this one is.
        unsafe { nova_vst3_reset(self.plugin.raw) };
    }
}

/// The song position in samples where a piece of a block starts, `offset` frames into it
/// (`projectTimeSamples`); `None` when the host gives no position.
pub(super) fn project_samples(
    transport: &Transport,
    sample_rate: f64,
    offset: usize,
) -> Option<i64> {
    let start = transport.position_seconds? * sample_rate;
    start
        .is_finite()
        .then(|| start.round() as i64 + offset as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_expressions_round_trip_through_vst3_type_ids() {
        for (expression, value) in [
            (Expression::Volume, 1.0),
            (Expression::Pan, -0.5),
            (Expression::Tuning, 60.0),
            (Expression::Vibrato, 0.25),
            (Expression::Expression, 0.5),
            (Expression::Brightness, 0.75),
        ] {
            let (id, normalized) = expression_to_vst3(expression, value).unwrap();
            assert_eq!(
                expression_from_vst3(id, normalized),
                Some((expression, value))
            );
        }
    }

    #[test]
    fn pressure_has_no_note_expression_type_and_type_6_is_text() {
        // VST3 numbers text 6 (`kTextTypeID`, values come as text events): pressure goes
        // as poly pressure instead.
        assert_eq!(expression_to_vst3(Expression::Pressure, 0.5), None);
        assert_eq!(expression_from_vst3(6, 0.5), None);
    }
}
