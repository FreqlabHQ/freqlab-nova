//! MIDI between the ports and the engine. Input ports (on their APIs' threads) push
//! timestamped messages into one queue the audio thread drains; the plugin's output goes
//! through another queue to an output thread that sends it to every open output port.
//!
//! The audio thread can't wake the output thread (that would be a system call), so the
//! output thread looks at the queue every millisecond while an output port is open and
//! sleeps until one opens otherwise. Each message carries the time it is due, which APIs
//! that schedule (CoreMIDI) send it at; the others send it when the thread gets to it.
//! While no output port is open the engine queues nothing, so a port opened later gets
//! only what the plugin sends from then on.
//!
//! Ports are chosen by ID or name (`--midi-input`, the settings page). A chosen port that
//! isn't there yet opens when it appears: the port list is checked on every hot-plug
//! notification and, for APIs without notifications, every two seconds.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use nova_midi_device::{
    MidiBackend, MidiInputEvent, MidiInputPort, MidiOutputMessage, MidiOutputPort, MidiPortInfo,
    MidiResult, find_port,
};
use nova_sync::spsc::{self, Consumer, Producer};
use parking_lot::{Condvar, Mutex, MutexGuard};

use crate::engine::EngineMidi;
use crate::settings::Endpoint;

/// Messages and SysEx bytes each queue holds.
const QUEUE_MESSAGES: usize = 4096;
const QUEUE_SYSEX_BYTES: usize = 256 * 1024;

/// A message's content in a queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MidiPayload {
    /// A MIDI 1.0 message other than SysEx.
    Short {
        /// The message, status byte first; bytes past `len` are zero.
        bytes: [u8; 3],
        /// How many of `bytes` the message has, 1 to 3.
        len: u8,
    },
    /// `len` bytes follow in the SysEx queue.
    Sysex {
        /// The SysEx's length in bytes, `F0` to `F7`.
        len: u32,
    },
    /// A SysEx's bytes within the engine's block buffer (engine-internal).
    SysexAt {
        /// The first byte's index.
        start: u32,
        /// One past the last byte's index.
        end: u32,
    },
    /// One Universal MIDI Packet; words past its size are zero.
    Ump([u32; 4]),
}

/// A message from or to a port, with the time (nanoseconds on the host clock) it arrived
/// or is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueuedMidi {
    /// When it arrived or is due, in nanoseconds on the host clock.
    pub time_ns: u64,
    /// The plugin's note port it came from or goes to (0 for everything from the input
    /// ports).
    pub port: u16,
    /// The message.
    pub payload: MidiPayload,
}

impl QueuedMidi {
    /// A MIDI 1.0 message of up to three bytes, its length from its status byte (3 for a
    /// status byte with no fixed length).
    pub fn short(time_ns: u64, port: u16, bytes: [u8; 3]) -> Self {
        let len = nova_midi::message::fixed_length(bytes[0]).unwrap_or(3) as u8;
        Self {
            time_ns,
            port,
            payload: MidiPayload::Short { bytes, len },
        }
    }
}

/// The input queue's producer side, shared by every input port's handler.
struct InputQueue {
    messages: Producer<QueuedMidi>,
    sysex: Producer<u8>,
    /// Messages that found the queue, or its SysEx bytes, full.
    dropped: Arc<AtomicU64>,
}

impl InputQueue {
    fn push(&mut self, event: MidiInputEvent<'_>) {
        let message = match event {
            MidiInputEvent::Midi1 { time_ns, bytes } if bytes.first() == Some(&0xF0) => {
                if self.sysex.free_slots() < bytes.len() || self.messages.free_slots() == 0 {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                for &byte in bytes {
                    let _ = self.sysex.push(byte);
                }
                QueuedMidi {
                    time_ns,
                    port: 0,
                    payload: MidiPayload::Sysex {
                        len: bytes.len() as u32,
                    },
                }
            }
            MidiInputEvent::Midi1 { time_ns, bytes } => {
                let mut short = [0u8; 3];
                let len = bytes.len().min(3);
                short[..len].copy_from_slice(&bytes[..len]);
                QueuedMidi {
                    time_ns,
                    port: 0,
                    payload: MidiPayload::Short {
                        bytes: short,
                        len: len as u8,
                    },
                }
            }
            MidiInputEvent::Ump { time_ns, words } => {
                let mut ump = [0u32; 4];
                let len = words.len().min(4);
                ump[..len].copy_from_slice(&words[..len]);
                QueuedMidi {
                    time_ns,
                    port: 0,
                    payload: MidiPayload::Ump(ump),
                }
            }
        };
        // A full queue (the audio thread stopped) drops the message.
        if self.messages.push(message).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The plugin's output, taken by the output thread.
struct OutputQueue {
    messages: Consumer<QueuedMidi>,
    sysex: Consumer<u8>,
}

impl OutputQueue {
    /// Drops every message queued, a SysEx with its bytes. The engine may be queueing
    /// meanwhile (bytes first, then their message): bytes whose message isn't here yet
    /// stay for it, so the two queues keep in step.
    fn discard(&mut self) {
        while let Some(message) = self.messages.pop() {
            if let MidiPayload::Sysex { len } = message.payload {
                for _ in 0..len {
                    let _ = self.sysex.pop();
                }
            }
        }
    }
}

/// An open output port. The output thread sends through `port` with the router's lock
/// released, so a driver that blocks in a send holds up nothing but the next message;
/// the main thread reads `info` and never waits for the port.
struct OpenOutput {
    info: MidiPortInfo,
    port: Arc<Mutex<Box<dyn MidiOutputPort>>>,
}

impl OpenOutput {
    fn new(port: Box<dyn MidiOutputPort>) -> Self {
        Self {
            info: port.info().clone(),
            port: Arc::new(Mutex::new(port)),
        }
    }
}

/// What the output thread and the main thread share, under one lock.
struct Output {
    queue: OutputQueue,
    ports: Vec<OpenOutput>,
    /// Whether `ports` has any, for the engine ([`EngineMidi::output_open`]).
    open: Arc<AtomicBool>,
    stop: bool,
}

impl Output {
    /// Tells the engine whether a port is open now; call after every change to `ports`.
    fn ports_changed(&mut self) {
        let open = !self.ports.is_empty();
        if open && !self.open.load(Ordering::Relaxed) {
            // The engine may have queued a block's worth as the last port closed. It is
            // old by now, and its note-offs never went out.
            self.queue.discard();
        }
        self.open.store(open, Ordering::Relaxed);
    }
}

/// The output side: its state, and what wakes the thread when a port opens or the router
/// goes.
#[derive(Clone)]
struct OutputShared {
    state: Arc<Mutex<Output>>,
    changed: Arc<Condvar>,
}

/// How often the output thread looks at the queue while a port is open.
const OUTPUT_POLL: Duration = Duration::from_millis(1);

/// The ports wanted and the ports open, and the threads that move MIDI.
pub struct MidiRouter {
    backend: Option<Box<dyn MidiBackend>>,
    input_queue: Arc<Mutex<InputQueue>>,
    input_dropped: Arc<AtomicU64>,
    wanted_inputs: Vec<Endpoint>,
    wanted_outputs: Vec<Endpoint>,
    inputs: Vec<Box<dyn MidiInputPort>>,
    output: OutputShared,
    output_thread: Option<JoinHandle<()>>,
}

/// New queues: the router's ends and the engine's. The counter and the flag outlive them.
fn queues(
    input_dropped: Arc<AtomicU64>,
    output_open: Arc<AtomicBool>,
) -> (InputQueue, OutputQueue, EngineMidi) {
    let (input, input_consumer) = spsc::channel(QUEUE_MESSAGES);
    let (input_sysex, input_sysex_consumer) = spsc::channel(QUEUE_SYSEX_BYTES);
    let (output_producer, output) = spsc::channel(QUEUE_MESSAGES);
    let (output_sysex_producer, output_sysex) = spsc::channel(QUEUE_SYSEX_BYTES);
    (
        InputQueue {
            messages: input,
            sysex: input_sysex,
            dropped: input_dropped,
        },
        OutputQueue {
            messages: output,
            sysex: output_sysex,
        },
        EngineMidi {
            input: input_consumer,
            input_sysex: input_sysex_consumer,
            input_held: None,
            output: output_producer,
            output_sysex: output_sysex_producer,
            output_open,
        },
    )
}

/// The output thread: sends what the plugin queued while a port is open, and sleeps until
/// one opens otherwise.
fn run_output(output: &OutputShared) {
    let mut batch = OutputBatch::default();
    let mut state = output.state.lock();
    while !state.stop {
        if state.ports.is_empty() {
            // Nothing to send to, and the engine queues nothing meanwhile.
            output.changed.wait(&mut state);
            continue;
        }
        batch.take(&mut state);
        if !batch.messages.is_empty() {
            // Sent with the lock released: the main thread opens and closes ports under
            // it, and a driver may block in a send.
            MutexGuard::unlocked(&mut state, || batch.send());
        }
        // Released while asleep too.
        output.changed.wait_for(&mut state, OUTPUT_POLL);
    }
}

/// What the output thread took off the queue in one pass and the ports to send it to,
/// kept between passes so a pass allocates nothing once it has grown.
#[derive(Default)]
struct OutputBatch {
    /// A SysEx's payload here is [`MidiPayload::SysexAt`], into `sysex`.
    messages: Vec<QueuedMidi>,
    sysex: Vec<u8>,
    ports: Vec<Arc<Mutex<Box<dyn MidiOutputPort>>>>,
}

impl OutputBatch {
    /// Empties the queue into the batch, with the ports open now.
    fn take(&mut self, output: &mut Output) {
        self.messages.clear();
        self.sysex.clear();
        self.ports.clear();
        while let Some(mut message) = output.queue.messages.pop() {
            if let MidiPayload::Sysex { len } = message.payload {
                let start = self.sysex.len();
                self.sysex
                    .extend((0..len).map_while(|_| output.queue.sysex.pop()));
                // The engine queues a SysEx's bytes before its message, all or none.
                if self.sysex.len() - start != len as usize {
                    self.sysex.truncate(start);
                    continue;
                }
                message.payload = MidiPayload::SysexAt {
                    start: start as u32,
                    end: self.sysex.len() as u32,
                };
            }
            self.messages.push(message);
        }
        if !self.messages.is_empty() {
            self.ports
                .extend(output.ports.iter().map(|open| open.port.clone()));
        }
    }

    /// Sends the batch to every port, each message at the time it is due.
    fn send(&self) {
        for message in &self.messages {
            let words;
            let content = match &message.payload {
                MidiPayload::Short { bytes, len } => {
                    MidiOutputMessage::Midi1(&bytes[..*len as usize])
                }
                MidiPayload::SysexAt { start, end } => {
                    MidiOutputMessage::Midi1(&self.sysex[*start as usize..*end as usize])
                }
                MidiPayload::Ump(ump) => {
                    words = *ump;
                    let size = nova_midi::ump::MessageType::of(words[0]).words();
                    MidiOutputMessage::Ump(&words[..size])
                }
                // Resolved by `take`.
                MidiPayload::Sysex { .. } => continue,
            };
            for port in &self.ports {
                let mut port = port.lock();
                if let Err(error) = port.send(content, Some(message.time_ns)) {
                    log::debug!("MIDI to {} not sent: {error}", port.info().name);
                }
            }
        }
    }
}

impl MidiRouter {
    /// A router on `backend` (none when MIDI didn't start) and the engine's ends of its
    /// queues.
    pub fn new(backend: Option<Box<dyn MidiBackend>>) -> (Self, EngineMidi) {
        let input_dropped = Arc::new(AtomicU64::new(0));
        let output_open = Arc::new(AtomicBool::new(false));
        let (input_queue, output_queue, engine) =
            queues(input_dropped.clone(), output_open.clone());
        let output = OutputShared {
            state: Arc::new(Mutex::new(Output {
                queue: output_queue,
                ports: Vec::new(),
                open: output_open,
                stop: false,
            })),
            changed: Arc::new(Condvar::new()),
        };
        let thread = {
            let output = output.clone();
            std::thread::Builder::new()
                .name("nova midi out".into())
                .spawn(move || run_output(&output))
        };
        let output_thread = match thread {
            Ok(thread) => Some(thread),
            Err(error) => {
                log::error!("couldn't start the MIDI output thread: {error}");
                None
            }
        };
        let router = Self {
            backend,
            input_queue: Arc::new(Mutex::new(input_queue)),
            input_dropped,
            wanted_inputs: Vec::new(),
            wanted_outputs: Vec::new(),
            inputs: Vec::new(),
            output,
            output_thread,
        };
        (router, engine)
    }

    /// Replaces the queues to and from the engine, for when an audio stream ended without
    /// handing its engine (and so the engine's ends of the old queues) back. The open
    /// ports carry on with the new ones; messages still in the old ones are lost.
    pub fn replace_queues(&mut self) -> EngineMidi {
        let mut output = self.output.state.lock();
        let (input_queue, output_queue, engine) =
            queues(self.input_dropped.clone(), output.open.clone());
        *self.input_queue.lock() = input_queue;
        output.queue = output_queue;
        engine
    }

    /// Input messages dropped so far because the queue to the engine was full.
    pub fn input_dropped(&self) -> u64 {
        self.input_dropped.load(Ordering::Relaxed)
    }

    /// The MIDI API; `None` when it didn't start.
    pub fn backend(&self) -> Option<&dyn MidiBackend> {
        self.backend.as_deref()
    }

    /// The input ports the system has now; empty with no API or when they can't be listed
    /// (the settings still show the open and chosen ports, and [`connect`](Self::connect)
    /// logs the failure).
    pub fn available_inputs(&self) -> Vec<MidiPortInfo> {
        self.backend
            .as_ref()
            .and_then(|backend| backend.inputs().ok())
            .unwrap_or_default()
    }

    /// The output ports the system has now; empty with no API or when they can't be listed.
    pub fn available_outputs(&self) -> Vec<MidiPortInfo> {
        self.backend
            .as_ref()
            .and_then(|backend| backend.outputs().ok())
            .unwrap_or_default()
    }

    /// The input ports chosen, open or not ([`MidiRouter::set_wanted`]).
    pub fn wanted_inputs(&self) -> &[Endpoint] {
        &self.wanted_inputs
    }

    /// The output ports chosen, open or not.
    pub fn wanted_outputs(&self) -> &[Endpoint] {
        &self.wanted_outputs
    }

    /// The input ports open now.
    pub fn open_inputs(&self) -> Vec<MidiPortInfo> {
        self.inputs.iter().map(|port| port.info().clone()).collect()
    }

    /// The output ports open now. Takes the lock the output thread holds between messages.
    pub fn open_outputs(&self) -> Vec<MidiPortInfo> {
        self.output
            .state
            .lock()
            .ports
            .iter()
            .map(|open| open.info.clone())
            .collect()
    }

    /// Chooses the ports to keep open, and opens those that are there.
    pub fn set_wanted(&mut self, inputs: Vec<Endpoint>, outputs: Vec<Endpoint>) {
        self.wanted_inputs = inputs;
        self.wanted_outputs = outputs;
        // A list that can't be read is stood in for by the open ports themselves, so a
        // port is only closed for no longer being chosen.
        let listed = |list: Option<MidiResult<Vec<MidiPortInfo>>>, open: Vec<MidiPortInfo>| {
            list.and_then(Result::ok).unwrap_or(open)
        };
        let backend = self.backend.as_ref();
        let inputs = listed(backend.map(|backend| backend.inputs()), self.open_inputs());
        let outputs = listed(
            backend.map(|backend| backend.outputs()),
            self.open_outputs(),
        );
        self.inputs
            .retain(|port| is_wanted(&inputs, &self.wanted_inputs, port.info()));
        {
            let mut output = self.output.state.lock();
            let wanted = &self.wanted_outputs;
            output
                .ports
                .retain(|open| is_wanted(&outputs, wanted, &open.info));
            output.ports_changed();
        }
        self.connect();
    }

    /// Opens the wanted ports that are there and not open yet; after a hot-plug
    /// notification, and on a timer for APIs without notifications.
    pub fn connect(&mut self) {
        let Some(backend) = self.backend.as_ref() else {
            return;
        };
        // A list that can't be read says nothing about which ports went away: the open
        // ports stay open, and the next pass tries again.
        if !self.wanted_inputs.is_empty() {
            match backend.inputs() {
                Ok(available) => connect_inputs(
                    backend.as_ref(),
                    &available,
                    &self.wanted_inputs,
                    &self.input_queue,
                    &mut self.inputs,
                ),
                Err(error) => log::warn!("MIDI inputs not listed: {error}"),
            }
        }
        if !self.wanted_outputs.is_empty() {
            match backend.outputs() {
                Ok(available) => connect_outputs(
                    backend.as_ref(),
                    &available,
                    &self.wanted_outputs,
                    &self.output,
                ),
                Err(error) => log::warn!("MIDI outputs not listed: {error}"),
            }
        }
    }
}

/// Closes the open inputs that are no longer `available` (they reopen when they're back),
/// and opens the `wanted` ones that are.
fn connect_inputs(
    backend: &dyn MidiBackend,
    available: &[MidiPortInfo],
    wanted: &[Endpoint],
    queue: &Arc<Mutex<InputQueue>>,
    open: &mut Vec<Box<dyn MidiInputPort>>,
) {
    open.retain(|port| available.iter().any(|info| info.id == port.info().id));
    for want in wanted {
        let Some(port) = resolve(available, want) else {
            continue;
        };
        if open.iter().any(|open| open.info().id == port.id) {
            continue;
        }
        let queue = queue.clone();
        match backend.open_input(&port.id, Box::new(move |event| queue.lock().push(event))) {
            Ok(opened) => {
                log::info!("MIDI input {} open", port.name);
                open.push(opened);
            }
            Err(error) => log::warn!("couldn't open MIDI input {}: {error}", port.name),
        }
    }
}

/// [`connect_inputs`] for the outputs.
fn connect_outputs(
    backend: &dyn MidiBackend,
    available: &[MidiPortInfo],
    wanted: &[Endpoint],
    output: &OutputShared,
) {
    let mut state = output.state.lock();
    state
        .ports
        .retain(|open| available.iter().any(|info| info.id == open.info.id));
    for want in wanted {
        let Some(port) = resolve(available, want) else {
            continue;
        };
        if state.ports.iter().any(|open| open.info.id == port.id) {
            continue;
        }
        match backend.open_output(&port.id) {
            Ok(opened) => {
                log::info!("MIDI output {} open", port.name);
                state.ports.push(OpenOutput::new(opened));
            }
            Err(error) => log::warn!("couldn't open MIDI output {}: {error}", port.name),
        }
    }
    state.ports_changed();
    // The output thread sleeps while no port is open.
    output.changed.notify_one();
}

impl std::fmt::Debug for MidiRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let open_inputs: Vec<&str> = self.inputs.iter().map(|port| &*port.info().name).collect();
        f.debug_struct("MidiRouter")
            .field("api", &self.backend.as_ref().map(|backend| backend.api()))
            .field("wanted_inputs", &self.wanted_inputs)
            .field("wanted_outputs", &self.wanted_outputs)
            .field("open_inputs", &open_inputs)
            .field("input_dropped", &self.input_dropped())
            .field("output_thread", &self.output_thread.is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for MidiRouter {
    fn drop(&mut self) {
        self.inputs.clear();
        self.output.state.lock().stop = true;
        self.output.changed.notify_one();
        if let Some(thread) = self.output_thread.take()
            && thread.join().is_err()
        {
            log::error!("the MIDI output thread panicked");
        }
        self.output.state.lock().ports.clear();
    }
}

/// The port for a saved or command-line choice: by ID, then by exact name, then as
/// `--midi-input` matches names.
pub(crate) fn resolve<'a>(
    available: &'a [MidiPortInfo],
    want: &Endpoint,
) -> Option<&'a MidiPortInfo> {
    available
        .iter()
        .find(|port| !want.id.is_empty() && port.id == want.id)
        .or_else(|| find_port(available, &want.name))
}

/// Whether `port` is one of the `wanted`: the port, among those `available`, that one of
/// them opens ([`resolve`]). The one rule for which ports stay open and which the
/// settings show as chosen, so a port opened by part of its name (`--midi-input keys`)
/// is neither closed by the next settings change nor shown unchecked.
pub(crate) fn is_wanted(
    available: &[MidiPortInfo],
    wanted: &[Endpoint],
    port: &MidiPortInfo,
) -> bool {
    wanted
        .iter()
        .any(|want| resolve(available, want).is_some_and(|found| found.id == port.id))
}

#[cfg(test)]
mod tests;
