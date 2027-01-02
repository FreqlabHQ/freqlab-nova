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
pub use note_out::NoteOutput;
use note_out::{NoteMessage, NoteOut};

mod note_out;
use crate::routing::{PortRoute, Routing, channels_reached};
use crate::transport::{BlockClock, TransportClock, TransportControl};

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
    /// Frames the engine has run, over every stream: the transport's steady clock.
    pub steady_frames: AtomicU64,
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
            steady_frames: AtomicU64::new(0),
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

/// The plugin's audio ports, main port first: their channel counts, and the device
/// channel each starts at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PortLayout {
    /// Channels of each input port.
    pub inputs: Vec<u32>,
    /// Channels of each output port.
    pub outputs: Vec<u32>,
    /// The device channel each input port's first channel is; `None` for a port routed off.
    pub input_routes: Vec<Option<u32>>,
    /// The device channel each output port's first channel is; `None` for a port routed off.
    pub output_routes: Vec<Option<u32>>,
    /// A lone mono output, routed automatically, plays on both channels of the device.
    pub mono_to_stereo: bool,
}

impl PortLayout {
    /// Ports of these channel counts, routed as `routing` says.
    pub fn new(inputs: Vec<u32>, outputs: Vec<u32>, routing: &Routing) -> Self {
        Self {
            input_routes: routing.resolve(true, &inputs),
            output_routes: routing.resolve(false, &outputs),
            mono_to_stereo: outputs == [1] && routing.route(false, 0) == PortRoute::Auto,
            inputs,
            outputs,
        }
    }

    /// Input channels over every port.
    pub fn input_channels(&self) -> u32 {
        self.inputs.iter().sum()
    }

    /// Output channels over every port.
    pub fn output_channels(&self) -> u32 {
        self.outputs.iter().sum()
    }

    /// Device input channels the ports are routed to: one past the highest.
    pub fn device_inputs(&self) -> u32 {
        channels_reached(&self.input_routes, &self.inputs)
    }

    /// Device output channels the ports are routed to: one past the highest.
    pub fn device_outputs(&self) -> u32 {
        channels_reached(&self.output_routes, &self.outputs)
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
    /// The plugin's note events as MIDI.
    notes: NoteOut,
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
            notes: NoteOut::new(NoteOutput::default()),
        }
    }

    /// Sends the plugin's note events as `output` says: MIDI 2.0 or 1.0, MPE or not.
    pub fn with_note_output(mut self, output: NoteOutput) -> Self {
        self.notes = NoteOut::new(output);
        self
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

    /// One block of at most `frames` (at most `max_frames`), starting `offset` frames into
    /// the device's: the frames it ran, fewer when the transport's loop ends inside.
    fn process_part(
        &mut self,
        block: &mut DuplexBlock<'_>,
        offset: usize,
        frames: usize,
        time: PartTime,
    ) -> usize {
        let steady_frames = self.shared.steady_frames.load(Ordering::Relaxed);
        let (transport, frames) = self.clock.next_block(
            &self.transport,
            frames as u32,
            self.sample_rate,
            BlockClock {
                steady_frames,
                system_time_ns: time.device_ns,
            },
        );
        let frames = frames as usize;
        self.shared
            .steady_frames
            .store(steady_frames + frames as u64, Ordering::Relaxed);
        let mute = self.shared.mute_input.load(Ordering::Relaxed);
        let device_inputs = block.input.len();
        for (port_index, port) in self.inputs.iter_mut().enumerate() {
            let first = self.layout.input_routes.get(port_index).copied().flatten();
            for (index, channel) in port.channels.iter_mut().enumerate() {
                let target = &mut channel[..frames];
                // A mono device input feeds both channels of a main input routed to it,
                // and no other port.
                let source = first.map(|first| {
                    if device_inputs == 1 && port_index == 0 && first == 0 && index < 2 {
                        0
                    } else {
                        first as usize + index
                    }
                });
                match source.and_then(|source| block.input.get(source)) {
                    Some(input) if !mute => {
                        target.copy_from_slice(&input[offset..offset + frames]);
                    }
                    _ => target.fill(0.0),
                }
            }
        }
        for port in &mut self.outputs {
            for channel in &mut port.channels {
                channel[..frames].fill(0.0);
            }
        }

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

        // Ports routed to the same channels are mixed; channels no port reaches are silent.
        for output in block.output.iter_mut() {
            output[offset..offset + frames].fill(0.0);
        }
        for (port_index, port) in self.outputs.iter().enumerate() {
            let Some(first) = self.layout.output_routes.get(port_index).copied().flatten() else {
                continue;
            };
            for (index, channel) in port.channels.iter().enumerate() {
                if let Some(output) = block.output.get_mut(first as usize + index) {
                    for (out, sample) in output[offset..offset + frames]
                        .iter_mut()
                        .zip(&channel[..frames])
                    {
                        *out += sample;
                    }
                }
            }
        }
        if self.layout.mono_to_stereo && block.output.len() >= 2 {
            let (first, rest) = block.output.split_at_mut(1);
            rest[0][offset..offset + frames].copy_from_slice(&first[0][offset..offset + frames]);
        }
        frames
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
                OutputEvent::NoteOn(_)
                | OutputEvent::NoteOff(_)
                | OutputEvent::NoteChoke(_)
                | OutputEvent::NoteEnd(_)
                | OutputEvent::NoteExpression(_) => {
                    let (queue, dropped) = (&mut self.midi_out, &self.shared.midi_out_dropped);
                    self.notes.convert(&event, |port, time, message| {
                        let payload = match message {
                            NoteMessage::Midi1(bytes) => QueuedMidi::short(0, port, bytes).payload,
                            NoteMessage::Ump(words) => MidiPayload::Ump(words),
                        };
                        let queued = QueuedMidi {
                            time_ns: at(time),
                            port,
                            payload,
                        };
                        // A full queue (the output thread stalled) drops the message.
                        if queue.push(queued).is_err() {
                            dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                    continue;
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
                // Parameter changes and gestures: nothing records them here.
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
            let mut done = 0;
            while done < part {
                let at = offset + done;
                let offset_ns = frames_to_ns(at, self.sample_rate);
                let time = PartTime {
                    device_ns: device_ns + offset_ns,
                    arrivals_from_ns: arrivals_from_ns + offset_ns,
                };
                done += self.process_part(&mut block, at, part - done, time);
            }
        }
    }
}

#[cfg(test)]
mod tests;
