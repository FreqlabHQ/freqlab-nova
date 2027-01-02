//! [`AuProcessor`], the render half of an instance: rendering in chunks between events,
//! sending events to the unit, and the graph node.

use std::mem::ManuallyDrop;

use nova_graph::NoteTarget;
use nova_midi::message::{note_off_unit, note_on_unit};

use super::*;

/// The render half of an [`AuInstance`]: renders without allocating; a graph node.
pub struct AuProcessor {
    pub(crate) unit: Arc<Unit>,
    /// What the unit's callbacks point at. Taken out in `drop`, which hands it to the
    /// unit to free once the callbacks are gone.
    pub(super) state: ManuallyDrop<Box<RenderState>>,
    /// What the unit's host callbacks point at, from any thread.
    pub(super) time: Arc<HostTime>,
    output_buses: Vec<u32>,
    /// Backing storage of one AudioBufferList per output bus.
    lists: Vec<Vec<u64>>,
    input_channels: usize,
    output_channels: usize,
    chunk_events: EventBuffer,
    sample_rate: f64,
    max_block: usize,
    pub(super) latency: u32,
    pub(super) description: AuDescription,
    errors: u32,
    mismatched: bool,
    pub(super) name: String,
    /// The UMP output block given to the unit, while it holds it.
    pub(super) midi_block: Option<MidiBlock>,
    /// Whether the legacy packet-list MIDI output callback was installed.
    pub(super) midi_callback: bool,
    /// How MIDI 2.0 packets reach the unit, where this macOS has it.
    event_list: Option<midi::EventListFn>,
}

/// `AUMIDIEventListBlock`: `OSStatus (^)(AUEventSampleTime, uint8_t cable, const
/// MIDIEventList *)`.
pub(super) type MidiBlock = block2::RcBlock<dyn Fn(i64, u8, *const c_void) -> OSStatus>;

// SAFETY: the unit is rendered from whichever single thread owns the processor; the
// state box is only touched by that thread (and by the unit during render, on it).
unsafe impl Send for AuProcessor {}

impl AuProcessor {
    pub(super) fn new(
        unit: Arc<Unit>,
        info: &AuComponentInfo,
        inputs: &[u32],
        outputs: &[u32],
        sample_rate: f64,
        max_block: usize,
        precision: Precision,
    ) -> Self {
        let input_channels = inputs.iter().map(|&c| c as usize).sum();
        let output_channels = outputs.iter().map(|&c| c as usize).sum();
        let mut input_offsets = Vec::with_capacity(inputs.len());
        let mut next = 0;
        for &channels in inputs {
            input_offsets.push(next);
            next += channels as usize;
        }
        let lists = outputs
            .iter()
            .map(|&channels| vec![0_u64; 1 + 2 * (channels as usize).max(1)])
            .collect();
        Self {
            unit,
            state: ManuallyDrop::new(Box::new(RenderState {
                scratch: Scratch::new(precision, input_channels, output_channels, max_block),
                input_offsets,
                sample_time: 0.0,
                midi_out: EventBuffer::default(),
                frames: 0,
                sysex: [0; SYSEX_BYTES],
                sysex_len: 0,
                event_lists: 0,
            })),
            time: Arc::new(HostTime::new(sample_rate)),
            output_buses: outputs.to_vec(),
            lists,
            input_channels,
            output_channels,
            chunk_events: EventBuffer::default(),
            sample_rate,
            max_block,
            latency: 0,
            description: info.description,
            errors: 0,
            mismatched: false,
            name: info.vendor_and_name().1,
            midi_block: None,
            midi_callback: false,
            event_list: midi::event_list_fn(),
        }
    }

    /// Whether the unit's MIDI output comes as Universal MIDI Packets
    /// (`kAudioUnitProperty_MIDIOutputEventListCallback`, which units prefer when a host
    /// offers it) rather than through the legacy packet-list callback.
    pub fn midi_output_is_ump(&self) -> bool {
        self.midi_block.is_some()
    }

    /// MIDI event lists the unit delivered through the UMP callback since activation.
    pub fn midi_event_lists(&self) -> u32 {
        self.state.event_lists
    }

    /// Render calls that failed since activation (their output was silenced).
    pub fn render_errors(&self) -> u32 {
        self.errors
    }

    /// Renders `frames` frames (longer blocks are split), or as many as the shortest buffer
    /// holds; see [`ClapProcessor::process_block`](crate::ClapProcessor::process_block).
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

    /// As [`process_block`](Self::process_block) with 64-bit buffers: handed to the unit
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
            || !self.unit.initialized.load(Ordering::Acquire)
            || self.unit.faults.overran()
        {
            block.silence(0, frames);
            return;
        }
        self.time.publish(block.transport, self.state.sample_time);
        for chunk in block_chunks(frames, self.max_block) {
            self.chunk_events
                .assign_window(block.events_in, chunk.clone());
            self.render_chunk(block, chunk.start, chunk.len());
        }
    }

    fn send_events(&self) {
        let unit = self.unit.unit;
        let midi = self.description.takes_midi();
        for event in &self.chunk_events {
            let offset = event.time;
            let send = |[status, data1, data2]: [u8; 3]| {
                if midi {
                    // SAFETY: the live, initialised unit this processor renders, on its
                    // render thread; the bytes are passed by value.
                    unsafe {
                        MusicDeviceMIDIEvent(
                            unit,
                            u32::from(status),
                            u32::from(data1),
                            u32::from(data2),
                            offset,
                        );
                    }
                }
            };
            // A note as the MIDI 1.0 message `message` builds; none for a note without a
            // key MIDI has a number for.
            let note = |message: fn(u8, u8, f64) -> [u8; 3], target: NoteTarget, velocity| {
                if let Ok(key @ 0..=127) = u8::try_from(target.key) {
                    send(message(target.channel.clamp(0, 15) as u8, key, velocity));
                }
            };
            match event.kind {
                EventKind::NoteOn { note: n, velocity } => note(note_on_unit, n, velocity),
                EventKind::NoteOff { note: n, velocity } => note(note_off_unit, n, velocity),
                EventKind::NoteChoke { note: n } => note(note_off_unit, n, 0.0),
                EventKind::Midi { data, .. } => send(data),
                // The unit gets it in its own protocol (the system converts).
                EventKind::Midi2 { data, .. } if midi => {
                    if let Some(send_list) = self.event_list {
                        let list = midi::OneEventList::midi2(data);
                        // SAFETY: the live, initialised unit this processor renders, on
                        // its render thread; the list outlives the call.
                        unsafe { send_list(unit, offset, &list) };
                    }
                }
                EventKind::SysEx { .. } if midi => {
                    if let Some(bytes) = self.chunk_events.sysex(event) {
                        // SAFETY: valid bytes for the call.
                        unsafe { MusicDeviceSysEx(unit, bytes.as_ptr(), bytes.len() as u32) };
                    }
                }
                EventKind::ParamValue {
                    param_id, value, ..
                // SAFETY: the live, initialised unit this processor renders, on its render thread;
                // every argument is passed by value.
                } => unsafe {
                    AudioUnitSetParameter(
                        unit,
                        param_id,
                        kAudioUnitScope_Global,
                        0,
                        value as f32,
                        offset,
                    );
                },
                _ => {}
            }
        }
    }

    fn render_chunk(&mut self, block: &mut Block<'_>, offset: usize, frames: usize) {
        self.state.scratch.load(&block.audio, offset, frames);
        self.send_events();
        let timestamp = AudioTimeStamp {
            mSampleTime: self.state.sample_time,
            mFlags: kAudioTimeStampSampleTimeValid,
            ..AudioTimeStamp::default()
        };
        let mut first = 0;
        let mut failed = false;
        let size = self.state.scratch.sample_size();
        self.state.midi_out.clear();
        self.state.frames = frames as u32;
        for (bus, &channels) in self.output_buses.iter().enumerate() {
            let channels = channels as usize;
            let list = self.lists[bus].as_mut_ptr() as *mut AudioBufferList;
            // SAFETY: the storage holds a header and `channels` buffers.
            unsafe {
                (*list).mNumberBuffers = channels as u32;
                let buffers =
                    std::slice::from_raw_parts_mut((*list).mBuffers.as_mut_ptr(), channels);
                for (index, buffer) in buffers.iter_mut().enumerate() {
                    *buffer = AudioBuffer {
                        mNumberChannels: 1,
                        mDataByteSize: (frames * size) as u32,
                        mData: self
                            .state
                            .scratch
                            .channel_ptr(false, first + index)
                            .map_or(ptr::null_mut(), |(pointer, _)| pointer),
                    };
                }
            }
            let mut flags = 0;
            // SAFETY: an initialized unit; the list points at `frames` samples per channel.
            let result = self.unit.faults.during_process(|| unsafe {
                AudioUnitRender(
                    self.unit.unit,
                    &mut flags,
                    &timestamp,
                    bus as u32,
                    frames as u32,
                    list,
                )
            });
            if result != 0 {
                failed = true;
            } else {
                // The unit may hand back its own buffers instead of filling ours.
                // SAFETY: as above; buffers it substituted hold `frames` samples.
                unsafe {
                    let buffers = std::slice::from_raw_parts((*list).mBuffers.as_ptr(), channels);
                    for (index, buffer) in buffers.iter().enumerate() {
                        if let Some((ours, _)) =
                            self.state.scratch.channel_ptr(false, first + index)
                            && buffer.mData != ours
                            && !buffer.mData.is_null()
                        {
                            // A buffer of its own shorter than the block can't be read.
                            if (buffer.mDataByteSize as usize) < frames * size {
                                failed = true;
                                continue;
                            }
                            ptr::copy_nonoverlapping(
                                buffer.mData as *const u8,
                                ours as *mut u8,
                                frames * size,
                            );
                        }
                    }
                }
            }
            first += channels;
        }
        self.state.sample_time += frames as f64;
        self.time.rendered_to(self.state.sample_time);
        let base = offset as u32;
        let midi = &self.state.midi_out;
        for event in midi {
            block.events_out.push_from(midi, event, event.time + base);
        }
        if !self.state.scratch.verify_output(frames, &self.unit.faults) {
            block.silence(offset, frames);
        } else if failed {
            self.errors = self.errors.saturating_add(1);
            block.silence(offset, frames);
        } else {
            self.state.scratch.store(&mut block.audio, offset, frames);
        }
    }
}

impl std::fmt::Debug for AuProcessor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuProcessor")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("sample_rate", &self.sample_rate)
            .field("max_block", &self.max_block)
            .field("input_channels", &self.input_channels)
            .field("output_channels", &self.output_channels)
            .field("latency", &self.latency)
            .field("errors", &self.errors)
            .finish_non_exhaustive()
    }
}

impl Drop for AuProcessor {
    fn drop(&mut self) {
        // SAFETY: the processor is going; nothing reads `state` through it after this.
        let state = unsafe { ManuallyDrop::take(&mut self.state) };
        self.unit.release_processor(Released {
            input_buses: state.input_offsets.len() as u32,
            state,
            time: self.time.clone(),
            midi_block: self.midi_block.take(),
            midi_callback: self.midi_callback,
        });
    }
}

/// What a dropped processor leaves installed in its unit: the callbacks, and the state
/// they point at.
pub(super) struct Released {
    state: Box<RenderState>,
    time: Arc<HostTime>,
    input_buses: u32,
    midi_block: Option<MidiBlock>,
    midi_callback: bool,
}

// SAFETY: the state and the block are only touched again by `undo`, on one thread.
unsafe impl Send for Released {}

impl Released {
    /// Uninitialises the unit and takes every callback that points at the processor's
    /// state out of it, then frees the state. A unit may call its host callbacks outside
    /// render (from its editor or a timer), so none may outlive what it points at.
    pub(super) fn undo(self, unit: &Unit) {
        unit.uninitialize();
        let raw = unit.unit;
        for bus in 0..self.input_buses {
            let none = AURenderCallbackStruct {
                inputProc: None,
                inputProcRefCon: ptr::null_mut(),
            };
            set(
                raw,
                kAudioUnitProperty_SetRenderCallback,
                kAudioUnitScope_Input,
                bus,
                &none,
            );
        }
        let none = HostCallbackInfo {
            hostUserData: ptr::null_mut(),
            beatAndTempoProc: None,
            musicalTimeLocationProc: None,
            transportStateProc: None,
            transportStateProc2: None,
        };
        set(
            raw,
            kAudioUnitProperty_HostCallbacks,
            kAudioUnitScope_Global,
            0,
            &none,
        );
        if self.midi_block.is_some() {
            let none: *const c_void = ptr::null();
            set(
                raw,
                kAudioUnitProperty_MIDIOutputEventListCallback,
                kAudioUnitScope_Global,
                0,
                &none,
            );
        }
        if self.midi_callback {
            let none = AUMIDIOutputCallbackStruct {
                midiOutputCallback: None,
                userData: ptr::null_mut(),
            };
            set(
                raw,
                kAudioUnitProperty_MIDIOutputCallback,
                kAudioUnitScope_Global,
                0,
                &none,
            );
        }
        // Only now: nothing in the unit points at them any more.
        drop(self.midi_block);
        drop(self.state);
        drop(self.time);
    }
}

impl Node for AuProcessor {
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
        // SAFETY: a live unit; reset is a render-thread call.
        unsafe { AudioUnitReset(self.unit.unit, kAudioUnitScope_Global, 0) };
    }
}
