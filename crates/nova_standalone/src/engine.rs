//! The audio callback: device channels in and out of the plugin's ports, MIDI from the
//! input ports placed at the frames it arrived in, the transport, and the plugin's MIDI out.
//!
//! Two times run through a block. MIDI input is placed against the moment the callback
//! runs: what arrived during the last block's worth of time keeps its spacing in this
//! block. The plugin's MIDI output is scheduled against the device's time for the block
//! ([`BlockTime::host_time_ns`](nova_audio_device::BlockTime)), which is a capture time on
//! some devices and a playback time on others, and so says nothing about when input came.
//!
//! The [`Engine`] is opened with the stream before the plugin is active: the stream's rate
//! and period decide the activation. The processor then arrives through a lock-free slot
//! ([`EngineShared::processor`]); until it does, the engine plays silence. Closing the
//! stream hands the engine, and the processor, back for deactivation.
//!
//! The input ports queue MIDI whether or not anything plays it. What arrived before a
//! stream's first block, or while the engine had no processor, is taken off the queue
//! unplayed: played late it would all sound at once, notes without their note-offs.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use nova_audio_device::{DuplexBlock, DuplexCallback, StreamInfo, host_time_ns, pieces};
use nova_format_runtime::{FaultLatch, MAX_BLOCK_EVENTS, MAX_SYSEX_BYTES, Outcome};
use nova_plugin_api::{
    ActiveProcessor, AudioPortBuffer, AudioProcessBuffer, EventBuffer, EventLists, InputEvent,
    InputEventQueue, InputEvents, Midi2Event, MidiEvent, MidiSysexEvent, OutputEvent, OutputEvents,
    ProcessContext,
};
use nova_sync::BoxSlot;
use nova_sync::spsc::{Consumer, Producer};

use crate::midi::{MidiPayload, QueuedMidi};
use crate::transport::{TransportClock, TransportControl};

/// Messages taken from the MIDI input queue per block; the rest wait for the next.
const INPUT_MESSAGES: usize = 256;

/// The largest block the plugin is given for a stream: twice the period, so a device that
/// lengthens its period a little is served without splitting.
pub fn max_block(info: &StreamInfo) -> u32 {
    info.period.max(16) * 2
}

/// What the main thread and the engine share.
#[derive(Debug)]
pub struct EngineShared {
    /// The activated processor, handed to the audio thread.
    pub processor: BoxSlot<Box<dyn ActiveProcessor>>,
    /// Tripped when the processor panics: the engine plays silence and never calls it
    /// again. The main thread stops audio then, and rearms it with the next processor.
    pub fault: FaultLatch,
    /// The plugin hears silence instead of the device's input.
    pub mute_input: AtomicBool,
    /// Blocks the plugin has processed.
    pub blocks: AtomicU64,
    /// Frames in the last block the plugin processed.
    pub last_frames: AtomicU32,
    /// Input MIDI dropped because a block's event list or SysEx buffer was full.
    pub midi_dropped: AtomicU64,
    /// The plugin's MIDI output dropped, with an output port open, because the queue to
    /// the output thread, or its SysEx bytes, had no room.
    pub midi_out_dropped: AtomicU64,
    /// Blocks the plugin never saw because the core refused the engine's buffers. The
    /// device got silence.
    pub blocks_refused: AtomicU64,
    /// Blocks the plugin answered with an error. The device got silence.
    pub process_errors: AtomicU64,
}

impl EngineShared {
    /// No processor yet, nothing counted, input muted as `mute_input` says.
    pub fn new(mute_input: bool) -> Self {
        Self {
            processor: BoxSlot::new(),
            fault: FaultLatch::new(),
            mute_input: AtomicBool::new(mute_input),
            blocks: AtomicU64::new(0),
            last_frames: AtomicU32::new(0),
            midi_dropped: AtomicU64::new(0),
            midi_out_dropped: AtomicU64::new(0),
            blocks_refused: AtomicU64::new(0),
            process_errors: AtomicU64::new(0),
        }
    }

    /// What went wrong on the audio thread so far, for the main thread to report.
    pub fn faults(&self) -> EngineFaults {
        EngineFaults {
            midi_dropped: self.midi_dropped.load(Ordering::Relaxed),
            midi_out_dropped: self.midi_out_dropped.load(Ordering::Relaxed),
            blocks_refused: self.blocks_refused.load(Ordering::Relaxed),
            process_errors: self.process_errors.load(Ordering::Relaxed),
        }
    }
}

/// The engine's fault counts ([`EngineShared::faults`]), each a running total.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EngineFaults {
    /// [`EngineShared::midi_dropped`].
    pub midi_dropped: u64,
    /// [`EngineShared::midi_out_dropped`].
    pub midi_out_dropped: u64,
    /// [`EngineShared::blocks_refused`].
    pub blocks_refused: u64,
    /// [`EngineShared::process_errors`].
    pub process_errors: u64,
}

/// The channel counts of the plugin's audio ports, main port first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PortLayout {
    /// Channels of each input port.
    pub inputs: Vec<u32>,
    /// Channels of each output port.
    pub outputs: Vec<u32>,
}

impl PortLayout {
    /// Input channels over every port.
    pub fn input_channels(&self) -> u32 {
        self.inputs.iter().sum()
    }

    /// Output channels over every port.
    pub fn output_channels(&self) -> u32 {
        self.outputs.iter().sum()
    }
}

/// One port's channel buffers and the pointers the plugin is given.
struct PortBuffers {
    channels: Vec<Vec<f32>>,
    pointers: Vec<*mut f32>,
}

impl PortBuffers {
    fn new(channels: u32, frames: usize) -> Self {
        let mut channels: Vec<Vec<f32>> = (0..channels).map(|_| vec![0.0; frames]).collect();
        let pointers = channels
            .iter_mut()
            .map(|channel| channel.as_mut_ptr())
            .collect();
        Self { channels, pointers }
    }
}

/// The stream's callback: runs the plugin's processor on the device's real-time thread,
/// splitting device blocks longer than [`max_block`].
pub struct Engine {
    shared: Arc<EngineShared>,
    transport: Arc<TransportControl>,
    clock: TransportClock,
    layout: PortLayout,
    processor: Option<Box<Box<dyn ActiveProcessor>>>,
    sample_rate: f64,
    max_frames: usize,
    /// One device period: how long after a block starts its MIDI output is due.
    output_delay_ns: u64,
    inputs: Vec<PortBuffers>,
    outputs: Vec<PortBuffers>,
    input_ports: Vec<AudioPortBuffer>,
    output_ports: Vec<AudioPortBuffer>,
    events: InputEventQueue,
    output_events: EventBuffer,
    midi_in: Consumer<QueuedMidi>,
    sysex_in: Consumer<u8>,
    /// A message taken from the queue that belongs to a later block.
    held: Option<QueuedMidi>,
    /// Whether this stream has run a block. Until it has, the queue may hold MIDI from
    /// before the stream.
    started: bool,
    /// This block's messages off the queue, at most [`INPUT_MESSAGES`].
    messages: Vec<QueuedMidi>,
    /// SysEx bytes of this block's input events.
    sysex: Vec<u8>,
    midi_out: Producer<QueuedMidi>,
    sysex_out: Producer<u8>,
    midi_out_open: Arc<AtomicBool>,
}

// SAFETY: the raw pointers point into the engine's own buffers, which move with it; the
// processor is `Send` behind its box, as the plugin core requires of active processors.
unsafe impl Send for Engine {}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("layout", &self.layout)
            .field("has_processor", &self.processor.is_some())
            .field("sample_rate", &self.sample_rate)
            .field("max_frames", &self.max_frames)
            .field("output_delay_ns", &self.output_delay_ns)
            .field("started", &self.started)
            .finish_non_exhaustive()
    }
}

/// The queues between the MIDI threads and the engine.
#[derive(Debug)]
pub struct EngineMidi {
    /// Messages from the input ports, in arrival order.
    pub input: Consumer<QueuedMidi>,
    /// The bytes of the SysEx messages in `input`, in the same order.
    pub input_sysex: Consumer<u8>,
    /// A message already taken from `input` that no block has played yet. A SysEx's bytes
    /// are still in `input_sysex`.
    pub input_held: Option<QueuedMidi>,
    /// The plugin's MIDI output, to the output thread.
    pub output: Producer<QueuedMidi>,
    /// The bytes of the SysEx messages in `output`, pushed before their message.
    pub output_sysex: Producer<u8>,
    /// Whether a MIDI output port is open. While none is, the engine queues nothing:
    /// output kept for a port opened later would arrive late and all at once.
    pub output_open: Arc<AtomicBool>,
}

/// When one part of a device block happens.
#[derive(Clone, Copy)]
struct PartTime {
    /// The device's time for the part's first frame, which MIDI output is scheduled from.
    device_ns: u64,
    /// MIDI input that arrived from here on, for the length of the part, belongs in it.
    arrivals_from_ns: u64,
}

impl Engine {
    /// An engine with no processor yet (it plays silence until one arrives through
    /// [`EngineShared::processor`]), playing `transport` and `midi`. Allocates; buffers are
    /// sized when the stream prepares it.
    pub fn new(
        shared: Arc<EngineShared>,
        transport: Arc<TransportControl>,
        layout: PortLayout,
        midi: EngineMidi,
    ) -> Self {
        Self {
            shared,
            transport,
            clock: TransportClock::default(),
            layout,
            processor: None,
            sample_rate: 48_000.0,
            max_frames: 0,
            output_delay_ns: 0,
            inputs: Vec::new(),
            outputs: Vec::new(),
            input_ports: Vec::new(),
            output_ports: Vec::new(),
            events: InputEventQueue::with_capacity(MAX_BLOCK_EVENTS),
            output_events: EventBuffer::with_capacity(MAX_BLOCK_EVENTS, MAX_SYSEX_BYTES),
            midi_in: midi.input,
            sysex_in: midi.input_sysex,
            held: midi.input_held,
            started: false,
            messages: Vec::with_capacity(INPUT_MESSAGES),
            // Room for one message of the longest SysEx the MIDI ports deliver.
            sysex: Vec::with_capacity(MAX_SYSEX_BYTES),
            midi_out: midi.output,
            sysex_out: midi.output_sysex,
            midi_out_open: midi.output_open,
        }
    }

    /// The processor, taken back after the stream closed (from the engine, or from the
    /// slot when the audio thread never picked it up).
    pub fn take_processor(&mut self) -> Option<Box<dyn ActiveProcessor>> {
        self.processor
            .take()
            .or_else(|| self.shared.processor.take())
            .map(|processor| *processor)
    }

    /// The MIDI queues, to open the next stream's engine with.
    pub fn into_midi(self) -> EngineMidi {
        EngineMidi {
            input: self.midi_in,
            input_sysex: self.sysex_in,
            input_held: self.held,
            output: self.midi_out,
            output_sysex: self.sysex_out,
            output_open: self.midi_out_open,
        }
    }

    /// One block of at most `max_frames`, starting `offset` frames into the device's.
    fn process_part(
        &mut self,
        block: &mut DuplexBlock<'_>,
        offset: usize,
        frames: usize,
        time: PartTime,
    ) {
        let mute = self.shared.mute_input.load(Ordering::Relaxed);
        let mut device_channel = 0usize;
        let device_inputs = block.input.len();
        for (port_index, port) in self.inputs.iter_mut().enumerate() {
            for channel in &mut port.channels {
                let target = &mut channel[..frames];
                // A mono device input feeds both channels of the plugin's main input, and
                // no other port.
                let source = if device_inputs == 1 && port_index == 0 && device_channel < 2 {
                    0
                } else {
                    device_channel
                };
                match block.input.get(source) {
                    Some(input) if !mute && source < device_inputs => {
                        target.copy_from_slice(&input[offset..offset + frames]);
                    }
                    _ => target.fill(0.0),
                }
                device_channel += 1;
            }
        }
        for port in &mut self.outputs {
            for channel in &mut port.channels {
                channel[..frames].fill(0.0);
            }
        }

        let transport = self
            .clock
            .next_block(&self.transport, frames as u32, self.sample_rate);
        let arrivals_until_ns = time.arrivals_from_ns + frames_to_ns(frames, self.sample_rate);

        if self.processor.is_none() {
            self.processor = self.shared.processor.take();
        }
        if let Some(processor) = self.processor.as_mut() {
            self.sysex.clear();
            self.messages.clear();
            // Messages that arrived during the part's stretch of time go at their place in
            // it, a block late: the timing between them is kept. Later ones wait.
            while self.messages.len() < INPUT_MESSAGES {
                let Some(message) = self.held.take().or_else(|| self.midi_in.pop()) else {
                    break;
                };
                if message.time_ns >= arrivals_until_ns {
                    self.held = Some(message);
                    break;
                }
                let mut message = message;
                if let MidiPayload::Sysex { len } = message.payload {
                    let start = self.sysex.len();
                    let len = len as usize;
                    // Whole or not at all: a SysEx this block's buffer has no room for is
                    // taken off the queue and dropped, never passed on cut short.
                    let fits = start + len <= self.sysex.capacity();
                    let mut taken = 0;
                    while taken < len {
                        let Some(byte) = self.sysex_in.pop() else {
                            break;
                        };
                        taken += 1;
                        if fits {
                            self.sysex.push(byte);
                        }
                    }
                    if !fits || taken < len {
                        self.sysex.truncate(start);
                        self.shared.midi_dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    message.payload = MidiPayload::SysexAt {
                        start: start as u32,
                        end: self.sysex.len() as u32,
                    };
                }
                // Within the capacity reserved in `new`: no allocation.
                self.messages.push(message);
            }

            let sysex = &self.sysex;
            let mut events = self.events.begin();
            for message in &self.messages {
                // One that arrived before the stretch (the callback ran late) goes first.
                let waited_ns = message.time_ns.saturating_sub(time.arrivals_from_ns);
                let time =
                    ((waited_ns as f64) * self.sample_rate / 1e9).min((frames - 1) as f64) as u32;
                let event = match message.payload {
                    MidiPayload::Short { bytes, .. } => InputEvent::Midi(MidiEvent {
                        time,
                        port_index: message.port,
                        data: bytes,
                    }),
                    MidiPayload::SysexAt { start, end } => InputEvent::MidiSysex(MidiSysexEvent {
                        time,
                        port_index: message.port,
                        data: &sysex[start as usize..end as usize],
                    }),
                    MidiPayload::Ump(words) => InputEvent::Midi2(Midi2Event {
                        time,
                        port_index: message.port,
                        data: words,
                    }),
                    MidiPayload::Sysex { .. } => continue,
                };
                events.push(event);
            }
            if events.dropped() > 0 {
                self.shared
                    .midi_dropped
                    .fetch_add(u64::from(events.dropped()), Ordering::Relaxed);
            }
            let input = InputEvents::from_slice(events.events());

            self.output_events.clear();
            // SAFETY: every pointer points at a channel buffer of `max_frames` samples owned
            // by the engine, alive for the call, and no two overlap.
            let audio = unsafe {
                AudioProcessBuffer::from_raw_buffers(
                    &self.input_ports,
                    &mut self.output_ports,
                    frames as u32,
                )
            };
            match audio {
                Ok(audio) => {
                    let context = ProcessContext::new(
                        frames as u32,
                        audio,
                        EventLists {
                            input,
                            output: OutputEvents::from_buffer(&mut self.output_events),
                        },
                        Some(transport),
                    );
                    let processed = self
                        .shared
                        .fault
                        .run("standalone process", || processor.process(context));
                    let played = match processed {
                        Outcome::Ran(Ok(_)) => true,
                        Outcome::Ran(Err(_)) => {
                            self.shared.process_errors.fetch_add(1, Ordering::Relaxed);
                            false
                        }
                        Outcome::Panicked | Outcome::Latched => false,
                    };
                    if !played {
                        for port in &mut self.outputs {
                            for channel in &mut port.channels {
                                channel[..frames].fill(0.0);
                            }
                        }
                    }
                }
                // The outputs were zeroed above: the device gets silence.
                Err(_) => {
                    self.shared.blocks_refused.fetch_add(1, Ordering::Relaxed);
                }
            }
            self.send_output_events(time.device_ns);
            self.shared.blocks.fetch_add(1, Ordering::Relaxed);
            self.shared
                .last_frames
                .store(frames as u32, Ordering::Relaxed);
        } else {
            // Nothing plays this stretch's MIDI.
            self.discard_input_before(arrivals_until_ns);
        }

        let mut device_channel = 0usize;
        let device_outputs = block.output.len();
        let mono_main = self.layout.outputs.first() == Some(&1);
        for port in &self.outputs {
            for channel in &port.channels {
                if let Some(output) = block.output.get_mut(device_channel) {
                    output[offset..offset + frames].copy_from_slice(&channel[..frames]);
                }
                device_channel += 1;
            }
        }
        // A mono plugin plays on both channels of a stereo device.
        if mono_main && device_outputs >= 2 && self.layout.outputs.len() == 1 {
            let (first, rest) = block.output.split_at_mut(1);
            rest[0][offset..offset + frames].copy_from_slice(&first[0][offset..offset + frames]);
        }
    }

    /// Takes the input messages that arrived before `cutoff_ns` off the queue unplayed,
    /// each SysEx with its bytes.
    fn discard_input_before(&mut self, cutoff_ns: u64) {
        while let Some(message) = self.held.take().or_else(|| self.midi_in.pop()) {
            if message.time_ns >= cutoff_ns {
                self.held = Some(message);
                break;
            }
            if let MidiPayload::Sysex { len } = message.payload {
                for _ in 0..len {
                    let _ = self.sysex_in.pop();
                }
            }
        }
    }

    /// The plugin's MIDI output, to the output thread. Each event is due one device period
    /// after its place in the block, when the block's audio is first on its way out too:
    /// ports that schedule keep the spacing within the block, and the output thread has
    /// the period to get to it. Nothing is queued, or counted as dropped, while no output
    /// port is open.
    fn send_output_events(&mut self, block_start_ns: u64) {
        if !self.midi_out_open.load(Ordering::Relaxed) {
            return;
        }
        let rate = self.sample_rate;
        let delay = self.output_delay_ns;
        for event in self.output_events.iter() {
            let at = |time: u32| block_start_ns + delay + frames_to_ns(time as usize, rate);
            let message = match event {
                OutputEvent::Midi(midi) => {
                    QueuedMidi::short(at(midi.time), midi.port_index, midi.data)
                }
                OutputEvent::Midi2(midi) => QueuedMidi {
                    time_ns: at(midi.time),
                    port: midi.port_index,
                    payload: MidiPayload::Ump(midi.data),
                },
                OutputEvent::NoteOn(note) | OutputEvent::NoteOff(note) => {
                    let channel = note.channel.clamp(0, 15) as u8;
                    let key = note.key.clamp(0, 127) as u8;
                    let message = if matches!(event, OutputEvent::NoteOn(_)) {
                        nova_midi::message::note_on_unit(channel, key, note.velocity)
                    } else {
                        nova_midi::message::note_off_unit(channel, key, note.velocity)
                    };
                    QueuedMidi::short(at(note.time), note.port_index.max(0) as u16, message)
                }
                OutputEvent::MidiSysex(sysex) => {
                    if self.sysex_out.free_slots() < sysex.data.len()
                        || self.midi_out.free_slots() == 0
                    {
                        self.shared.midi_out_dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    for &byte in sysex.data {
                        let _ = self.sysex_out.push(byte);
                    }
                    QueuedMidi {
                        time_ns: at(sysex.time),
                        port: sysex.port_index,
                        payload: MidiPayload::Sysex {
                            len: sysex.data.len() as u32,
                        },
                    }
                }
                _ => continue,
            };
            // A full queue (the output thread stalled) drops the message.
            if self.midi_out.push(message).is_err() {
                self.shared.midi_out_dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

fn frames_to_ns(frames: usize, sample_rate: f64) -> u64 {
    (frames as f64 * 1e9 / sample_rate) as u64
}

impl DuplexCallback for Engine {
    fn prepare(&mut self, info: &StreamInfo) {
        self.sample_rate = f64::from(info.sample_rate);
        self.max_frames = max_block(info) as usize;
        self.output_delay_ns = frames_to_ns(info.period as usize, self.sample_rate);
        self.started = false;
        self.inputs = self
            .layout
            .inputs
            .iter()
            .map(|&channels| PortBuffers::new(channels, self.max_frames))
            .collect();
        self.outputs = self
            .layout
            .outputs
            .iter()
            .map(|&channels| PortBuffers::new(channels, self.max_frames))
            .collect();
        let port = |buffers: &mut PortBuffers| AudioPortBuffer {
            data32: buffers.pointers.as_mut_ptr(),
            data64: std::ptr::null_mut(),
            channel_count: buffers.pointers.len() as u32,
            latency: 0,
            constant_mask: 0,
        };
        self.input_ports = self.inputs.iter_mut().map(port).collect();
        self.output_ports = self.outputs.iter_mut().map(port).collect();
    }

    fn process(&mut self, block: DuplexBlock<'_>) {
        self.process_at(block, host_time_ns());
    }
}

impl Engine {
    /// One device cycle, run at `now_ns` on the host clock.
    fn process_at(&mut self, mut block: DuplexBlock<'_>, now_ns: u64) {
        let frames = block.frames;
        let device_ns = block.time.host_time_ns;
        // The block stands for the stretch of time that ends now.
        let arrivals_from_ns = now_ns.saturating_sub(frames_to_ns(frames, self.sample_rate));
        if !self.started {
            self.started = true;
            self.discard_input_before(arrivals_from_ns);
        }
        for (offset, part) in pieces(frames, self.max_frames) {
            let offset_ns = frames_to_ns(offset, self.sample_rate);
            let time = PartTime {
                device_ns: device_ns + offset_ns,
                arrivals_from_ns: arrivals_from_ns + offset_ns,
            };
            self.process_part(&mut block, offset, part, time);
        }
    }
}

#[cfg(test)]
mod tests;
