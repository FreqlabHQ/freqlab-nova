//! The shared memory one remote plugin's audio crosses: a control header with the
//! handshake words, then the block's events, SysEx bytes, transport and audio, both ways.
//!
//! The host writes a block's inputs and bumps `request`; the child processes and sets
//! `done` to the same number. Each side reads the other's fields only after the
//! acquiring load of that word, so the plain fields need no atomics; they are still read
//! with volatile reads and every count is bounds-checked, because the other process may
//! be broken and write anything at any time. For the same reason no reference is ever
//! made to a plain field or to the audio: only the atomic words ([`Control`]) are
//! borrowed, and everything else is reached through raw pointers.

use std::ops::Range;
use std::ptr;
use std::sync::atomic::AtomicU32;

use nova_graph::{Event, EventBuffer, EventKind, Expression, NoteTarget, Transport};

use crate::ipc::SharedMemory;

const MAGIC: u32 = u32::from_le_bytes(*b"NvRm");
const VERSION: u32 = 2;
/// Events per block each way (as [`nova_graph::DEFAULT_EVENT_CAPACITY`]).
pub(crate) const EVENTS: usize = 1024;
/// SysEx bytes per block each way.
pub(crate) const SYSEX: usize = 16 * 1024;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct WireTransport {
    present: u32,
    flags: u32,
    has: u32,
    numerator: u16,
    denominator: u16,
    tempo: f64,
    position_beats: f64,
    position_seconds: f64,
    bar_start_beats: f64,
    loop_start: f64,
    loop_end: f64,
    bar_number: i32,
    _pad: u32,
}

/// The handshake words: the part of the region both processes may write at any time.
#[repr(C)]
pub(crate) struct Control {
    /// The block the host asks for (counts up).
    pub(crate) request: AtomicU32,
    /// The last block the child finished.
    pub(crate) done: AtomicU32,
    /// 1 while the host waits on `done` in the kernel (the child wakes it only then).
    pub(crate) host_sleeping: AtomicU32,
    /// 1 while the child waits on `request` in the kernel.
    pub(crate) child_sleeping: AtomicU32,
    /// 1 while a child serves this block; the host's main thread clears it when the
    /// child dies, so the audio thread stops waiting for one. The child wakes it when it
    /// sets it, for the host's main thread waiting after an attach.
    pub(crate) ready: AtomicU32,
    /// Set by the child's main thread to end its audio thread. The host clears it before
    /// another child attaches to the block (a restart).
    pub(crate) stop: AtomicU32,
}

/// The start of the region. The plain fields have one writer at a time (see the module
/// docs) and are only touched through [`get`] and [`set`].
#[repr(C)]
struct Header {
    magic: u32,
    version: u32,
    control: Control,
    inputs: u32,
    outputs: u32,
    max_block: u32,
    frames: u32,
    events_in: u32,
    sysex_in: u32,
    reset: u32,
    events_out: u32,
    sysex_out: u32,
    transport: WireTransport,
}

/// What a [`WireEvent`] is: its `kind` word. The numbers are part of the region's format.
mod kind {
    pub(super) const NOTE_ON: u32 = 1;
    pub(super) const NOTE_OFF: u32 = 2;
    pub(super) const NOTE_CHOKE: u32 = 3;
    pub(super) const NOTE_END: u32 = 4;
    pub(super) const NOTE_EXPRESSION: u32 = 5;
    pub(super) const PARAM_VALUE: u32 = 6;
    pub(super) const PARAM_MOD: u32 = 7;
    pub(super) const PARAM_GESTURE: u32 = 8;
    pub(super) const MIDI: u32 = 9;
    /// `data[0]` and `data[1]` are the message's offset and length in the SysEx pool.
    pub(super) const SYSEX: u32 = 10;
    pub(super) const MIDI2: u32 = 11;
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WireEvent {
    time: u32,
    kind: u32,
    port: i32,
    channel: i32,
    key: i32,
    note_id: i32,
    id: u32,
    flag: u32,
    value: f64,
    data: [u32; 4],
}

/// Where each part lives in the region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Layout {
    pub(crate) inputs: usize,
    pub(crate) outputs: usize,
    pub(crate) max_block: usize,
    events_in: usize,
    events_out: usize,
    sysex_in: usize,
    sysex_out: usize,
    audio_in: usize,
    audio_out: usize,
    pub(crate) len: usize,
}

fn align(offset: usize) -> usize {
    offset.next_multiple_of(64)
}

impl Layout {
    pub(crate) fn new(inputs: usize, outputs: usize, max_block: usize) -> Self {
        let events_in = align(size_of::<Header>());
        let events_out = align(events_in + EVENTS * size_of::<WireEvent>());
        let sysex_in = align(events_out + EVENTS * size_of::<WireEvent>());
        let sysex_out = align(sysex_in + SYSEX);
        let audio_in = align(sysex_out + SYSEX);
        let audio_out = align(audio_in + inputs * max_block * 4);
        let len = align(audio_out + outputs * max_block * 4);
        Self {
            inputs,
            outputs,
            max_block,
            events_in,
            events_out,
            sysex_in,
            sysex_out,
            audio_in,
            audio_out,
            len,
        }
    }
}

/// A mapped block region and its layout.
pub(crate) struct Block {
    memory: SharedMemory,
    layout: Layout,
}

/// Reads a field the other process writes.
///
/// # Safety
///
/// `field` points at a field of a mapped [`Header`].
unsafe fn get<T: Copy>(field: *const T) -> T {
    // SAFETY: inside the mapping (the caller's promise), aligned by the repr(C) layout.
    unsafe { ptr::read_volatile(field) }
}

/// Writes a field the other process reads.
///
/// # Safety
///
/// As [`get`].
unsafe fn set<T: Copy>(field: *mut T, value: T) {
    // SAFETY: as in `get`.
    unsafe { ptr::write_volatile(field, value) }
}

impl Block {
    /// A new region for this layout (host side).
    pub(crate) fn create(layout: Layout) -> std::io::Result<Self> {
        let memory = SharedMemory::create(layout.len)?;
        let block = Self { memory, layout };
        let header = block.header();
        // SAFETY: the header is at the start of the region, which nobody else maps yet.
        unsafe {
            set(&raw mut (*header).magic, MAGIC);
            set(&raw mut (*header).version, VERSION);
            set(&raw mut (*header).inputs, layout.inputs as u32);
            set(&raw mut (*header).outputs, layout.outputs as u32);
            set(&raw mut (*header).max_block, layout.max_block as u32);
        }
        Ok(block)
    }

    /// The region the host sent (child side), checked against the layout the child
    /// expects.
    pub(crate) fn attach(memory: SharedMemory, layout: Layout) -> std::io::Result<Self> {
        let invalid =
            |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_owned());
        if memory.len() < layout.len {
            return Err(invalid("the audio region is too small"));
        }
        let block = Self { memory, layout };
        let header = block.header();
        // SAFETY: the header is inside the region (checked above).
        let (magic, version, inputs, outputs, max_block) = unsafe {
            (
                get(&raw const (*header).magic),
                get(&raw const (*header).version),
                get(&raw const (*header).inputs),
                get(&raw const (*header).outputs),
                get(&raw const (*header).max_block),
            )
        };
        if magic != MAGIC || version != VERSION {
            return Err(invalid("not a Nova audio region of this version"));
        }
        if (inputs, outputs, max_block)
            != (
                layout.inputs as u32,
                layout.outputs as u32,
                layout.max_block as u32,
            )
        {
            return Err(invalid("the audio region was made for another layout"));
        }
        Ok(block)
    }

    pub(crate) fn memory(&self) -> &SharedMemory {
        &self.memory
    }

    pub(crate) fn layout(&self) -> Layout {
        self.layout
    }

    fn header(&self) -> *mut Header {
        self.memory.as_ptr() as *mut Header
    }

    pub(crate) fn control(&self) -> &Control {
        // SAFETY: the header is at the start of the mapping, which lives as long as self.
        // The reference covers atomics only, which both processes may write under it.
        unsafe { &(*self.header()).control }
    }

    fn at<T>(&self, offset: usize) -> *mut T {
        // SAFETY: offsets from the layout, inside the mapping.
        unsafe { self.memory.as_ptr().add(offset) as *mut T }
    }

    fn channel(&self, input: bool, channel: usize) -> *mut f32 {
        let base = if input {
            self.layout.audio_in
        } else {
            self.layout.audio_out
        };
        self.at::<f32>(base + channel * self.layout.max_block * 4)
    }

    /// Host: one block for the helper, before bumping `request`: the frames `window` of
    /// `inputs` (at most the layout's `max_block`), the events for those frames timed
    /// from the window's start, and the transport. Returns whether the events set a
    /// parameter.
    pub(crate) fn write_request(
        &self,
        window: Range<usize>,
        inputs: &[Vec<f32>],
        events: &EventBuffer,
        transport: Option<&Transport>,
        reset: bool,
    ) -> bool {
        let frames = window.len().min(self.layout.max_block);
        let window = window.start..window.start + frames;
        for channel in 0..self.layout.inputs {
            let from = inputs
                .get(channel)
                .and_then(|from| from.get(window.clone()));
            // SAFETY: each channel of the region holds max_block samples, `frames` is at
            // most that, and `from` is exactly `frames` long.
            unsafe { copy_in(from, self.channel(true, channel), frames) };
        }
        let (count, sysex) = self.write_events(true, events);
        let header = self.header();
        // SAFETY: header fields this side owns until it bumps `request`.
        unsafe {
            set(&raw mut (*header).frames, frames as u32);
            set(&raw mut (*header).events_in, count);
            set(&raw mut (*header).sysex_in, sysex);
            set(&raw mut (*header).reset, u32::from(reset));
            set(&raw mut (*header).transport, encode_transport(transport));
        }
        events
            .iter()
            .any(|event| matches!(event.kind, EventKind::ParamValue { .. }))
    }

    /// Child: reads the block the host asked for into its own buffers. Returns the frames
    /// and whether the host asked for a reset.
    pub(crate) fn read_request(
        &self,
        inputs: &mut [Vec<f32>],
        events: &mut EventBuffer,
        transport: &mut Option<Transport>,
    ) -> (usize, bool) {
        let header = self.header();
        // SAFETY: fields the host wrote before its release of `request`.
        let (frames, count, sysex, reset, wire) = unsafe {
            (
                get(&raw const (*header).frames) as usize,
                get(&raw const (*header).events_in),
                get(&raw const (*header).sysex_in),
                get(&raw const (*header).reset) != 0,
                get(&raw const (*header).transport),
            )
        };
        let frames = frames.min(self.layout.max_block);
        for (channel, to) in inputs.iter_mut().enumerate().take(self.layout.inputs) {
            let len = frames.min(to.len());
            // SAFETY: each channel holds max_block samples.
            unsafe { copy_out(self.channel(true, channel), &mut to[..len]) };
        }
        events.clear();
        self.read_events(true, 0..frames, count, sysex, events);
        *transport = decode_transport(&wire);
        (frames, reset)
    }

    /// Child: the processed block, before setting `done`.
    pub(crate) fn write_reply(&self, frames: usize, outputs: &[Vec<f32>], events: &EventBuffer) {
        let frames = frames.min(self.layout.max_block);
        for channel in 0..self.layout.outputs {
            let from = outputs.get(channel).filter(|from| from.len() >= frames);
            // SAFETY: each channel holds max_block samples.
            unsafe {
                copy_in(
                    from.map(|from| &from[..frames]),
                    self.channel(false, channel),
                    frames,
                )
            };
        }
        let (count, sysex) = self.write_events(false, events);
        let header = self.header();
        // SAFETY: header fields this side owns until it sets `done`.
        unsafe {
            set(&raw mut (*header).events_out, count);
            set(&raw mut (*header).sysex_out, sysex);
        }
    }

    /// Host: the child's output for the block, after the acquiring load of `done`, into
    /// the frames `window` of `outputs`. Its events are added to `events` at their times
    /// within the window.
    pub(crate) fn read_reply(
        &self,
        window: Range<usize>,
        outputs: &mut [Vec<f32>],
        events: &mut EventBuffer,
    ) {
        let frames = window.len().min(self.layout.max_block);
        let window = window.start..window.start + frames;
        for (channel, to) in outputs.iter_mut().enumerate().take(self.layout.outputs) {
            let end = window.end.min(to.len());
            let to = &mut to[window.start.min(end)..end];
            // SAFETY: each channel holds max_block samples.
            unsafe { copy_out(self.channel(false, channel), to) };
            for y in to {
                // The child is another program: never pass on what no plugin should send.
                if !y.is_finite() {
                    *y = 0.0;
                }
            }
        }
        let header = self.header();
        // SAFETY: fields the child wrote before its release of `done`.
        let (count, sysex) = unsafe {
            (
                get(&raw const (*header).events_out),
                get(&raw const (*header).sysex_out),
            )
        };
        self.read_events(false, window, count, sysex, events);
    }

    fn write_events(&self, input: bool, events: &EventBuffer) -> (u32, u32) {
        let (events_at, sysex_at) = if input {
            (self.layout.events_in, self.layout.sysex_in)
        } else {
            (self.layout.events_out, self.layout.sysex_out)
        };
        let slots = self.at::<WireEvent>(events_at);
        let pool = self.at::<u8>(sysex_at);
        let (mut count, mut bytes) = (0_usize, 0_usize);
        for event in events.iter().take(EVENTS) {
            let wire = match (event.kind, events.sysex(event)) {
                (EventKind::SysEx { port, .. }, Some(data)) => {
                    if bytes + data.len() > SYSEX {
                        continue;
                    }
                    // SAFETY: inside the pool (checked above).
                    unsafe { ptr::copy_nonoverlapping(data.as_ptr(), pool.add(bytes), data.len()) };
                    let wire = WireEvent {
                        time: event.time,
                        kind: kind::SYSEX,
                        port: i32::from(port),
                        data: [bytes as u32, data.len() as u32, 0, 0],
                        ..WireEvent::default()
                    };
                    bytes += data.len();
                    wire
                }
                (EventKind::SysEx { .. }, None) => continue,
                _ => encode(event),
            };
            // SAFETY: count < EVENTS slots.
            unsafe { ptr::write_volatile(slots.add(count), wire) };
            count += 1;
        }
        (count as u32, bytes as u32)
    }

    /// Adds the events of a block to `into`, timed from `window.start`; an event timed
    /// past the block lands on the window's last frame.
    fn read_events(
        &self,
        input: bool,
        window: Range<usize>,
        count: u32,
        bytes: u32,
        into: &mut EventBuffer,
    ) {
        let first = window.start as u32;
        let last = window.len().saturating_sub(1) as u32;
        let (events_at, sysex_at) = if input {
            (self.layout.events_in, self.layout.sysex_in)
        } else {
            (self.layout.events_out, self.layout.sysex_out)
        };
        let slots = self.at::<WireEvent>(events_at);
        let pool = self.at::<u8>(sysex_at);
        let bytes = (bytes as usize).min(SYSEX);
        for index in 0..(count as usize).min(EVENTS) {
            // SAFETY: index < EVENTS slots.
            let wire = unsafe { ptr::read_volatile(slots.add(index)) };
            let time = first.saturating_add(wire.time.min(last));
            if wire.kind == kind::SYSEX {
                let (start, len) = (wire.data[0] as usize, wire.data[1] as usize);
                if let Ok(port) = u16::try_from(wire.port)
                    && start.checked_add(len).is_some_and(|end| end <= bytes)
                {
                    into.push_sysex_with(time, port, len, |data| {
                        // SAFETY: `start + len` is inside the pool (checked above; `bytes`
                        // is at most SYSEX), and `data` is `len` bytes long.
                        unsafe { copy_out(pool.add(start), data) };
                    });
                }
            } else if let Some(kind) = decode(&wire) {
                into.push(Event { time, kind });
            }
        }
    }
}

/// Copies `to.len()` values out of the region without making a reference into it: the
/// other process may write there at any time.
///
/// # Safety
/// `from` is valid for reading `to.len()` values.
unsafe fn copy_out<T: Copy>(from: *const T, to: &mut [T]) {
    for (index, value) in to.iter_mut().enumerate() {
        // SAFETY: inside what the caller vouches for.
        *value = unsafe { ptr::read_volatile(from.add(index)) };
    }
}

/// Writes `len` samples into the region, silence without `from`, without making a
/// reference into it.
///
/// # Safety
/// `to` is valid for writing `len` samples, and `from` holds as many.
unsafe fn copy_in(from: Option<&[f32]>, to: *mut f32, len: usize) {
    for index in 0..len {
        let sample = from.map_or(0.0, |from| from[index]);
        // SAFETY: inside what the caller vouches for.
        unsafe { ptr::write_volatile(to.add(index), sample) };
    }
}

fn note_fields(note: NoteTarget) -> (i32, i32, i32, i32) {
    (
        i32::from(note.port),
        i32::from(note.channel),
        i32::from(note.key),
        note.note_id,
    )
}

fn encode(event: &Event) -> WireEvent {
    let with_note = |kind: u32, note: NoteTarget, id: u32, flag: u32, value: f64| {
        let (port, channel, key, note_id) = note_fields(note);
        WireEvent {
            time: event.time,
            kind,
            port,
            channel,
            key,
            note_id,
            id,
            flag,
            value,
            data: [0; 4],
        }
    };
    match event.kind {
        EventKind::NoteOn { note, velocity } => with_note(kind::NOTE_ON, note, 0, 0, velocity),
        EventKind::NoteOff { note, velocity } => with_note(kind::NOTE_OFF, note, 0, 0, velocity),
        EventKind::NoteChoke { note } => with_note(kind::NOTE_CHOKE, note, 0, 0, 0.0),
        EventKind::NoteEnd { note } => with_note(kind::NOTE_END, note, 0, 0, 0.0),
        EventKind::NoteExpression {
            expression,
            note,
            value,
        } => with_note(
            kind::NOTE_EXPRESSION,
            note,
            expression.clap_id() as u32,
            0,
            value,
        ),
        EventKind::ParamValue {
            param_id,
            note,
            value,
        } => with_note(kind::PARAM_VALUE, note, param_id, 0, value),
        EventKind::ParamMod {
            param_id,
            note,
            amount,
        } => with_note(kind::PARAM_MOD, note, param_id, 0, amount),
        EventKind::ParamGesture { param_id, begin } => with_note(
            kind::PARAM_GESTURE,
            NoteTarget::ALL,
            param_id,
            u32::from(begin),
            0.0,
        ),
        EventKind::Midi { port, data } => WireEvent {
            time: event.time,
            kind: kind::MIDI,
            port: i32::from(port),
            data: [
                u32::from(data[0]),
                u32::from(data[1]),
                u32::from(data[2]),
                0,
            ],
            ..WireEvent::default()
        },
        EventKind::Midi2 { port, data } => WireEvent {
            time: event.time,
            kind: kind::MIDI2,
            port: i32::from(port),
            data,
            ..WireEvent::default()
        },
        // Written with its bytes by `write_events`.
        EventKind::SysEx { .. } => WireEvent::default(),
    }
}

fn decode(wire: &WireEvent) -> Option<EventKind> {
    let note = NoteTarget {
        port: i16::try_from(wire.port).ok()?,
        channel: i16::try_from(wire.channel).ok()?,
        key: i16::try_from(wire.key).ok()?,
        note_id: wire.note_id,
    };
    let finite = |value: f64| value.is_finite().then_some(value);
    Some(match wire.kind {
        kind::NOTE_ON => EventKind::NoteOn {
            note,
            velocity: finite(wire.value)?,
        },
        kind::NOTE_OFF => EventKind::NoteOff {
            note,
            velocity: finite(wire.value)?,
        },
        kind::NOTE_CHOKE => EventKind::NoteChoke { note },
        kind::NOTE_END => EventKind::NoteEnd { note },
        kind::NOTE_EXPRESSION => EventKind::NoteExpression {
            expression: Expression::from_clap_id(wire.id as i32)?,
            note,
            value: finite(wire.value)?,
        },
        kind::PARAM_VALUE => EventKind::ParamValue {
            param_id: wire.id,
            note,
            value: finite(wire.value)?,
        },
        kind::PARAM_MOD => EventKind::ParamMod {
            param_id: wire.id,
            note,
            amount: finite(wire.value)?,
        },
        kind::PARAM_GESTURE => EventKind::ParamGesture {
            param_id: wire.id,
            begin: wire.flag != 0,
        },
        kind::MIDI => EventKind::Midi {
            port: u16::try_from(wire.port).ok()?,
            data: [wire.data[0] as u8, wire.data[1] as u8, wire.data[2] as u8],
        },
        kind::MIDI2 => EventKind::Midi2 {
            port: u16::try_from(wire.port).ok()?,
            data: wire.data,
        },
        _ => return None,
    })
}

const PLAYING: u32 = 1;
const RECORDING: u32 = 2;
const LOOPING: u32 = 4;
const HAS_TEMPO: u32 = 1;
const HAS_BEATS: u32 = 2;
const HAS_SECONDS: u32 = 4;
const HAS_SIGNATURE: u32 = 8;
const HAS_BAR_START: u32 = 16;
const HAS_BAR_NUMBER: u32 = 32;
const HAS_LOOP: u32 = 64;

fn encode_transport(transport: Option<&Transport>) -> WireTransport {
    let Some(t) = transport else {
        return WireTransport::default();
    };
    let mut wire = WireTransport {
        present: 1,
        flags: (u32::from(t.playing) * PLAYING)
            | (u32::from(t.recording) * RECORDING)
            | (u32::from(t.looping) * LOOPING),
        ..WireTransport::default()
    };
    let mut has = |bit: u32| wire.has |= bit;
    if t.tempo.is_some() {
        has(HAS_TEMPO);
    }
    if t.position_beats.is_some() {
        has(HAS_BEATS);
    }
    if t.position_seconds.is_some() {
        has(HAS_SECONDS);
    }
    if t.time_signature.is_some() {
        has(HAS_SIGNATURE);
    }
    if t.bar_start_beats.is_some() {
        has(HAS_BAR_START);
    }
    if t.bar_number.is_some() {
        has(HAS_BAR_NUMBER);
    }
    if t.loop_beats.is_some() {
        has(HAS_LOOP);
    }
    wire.tempo = t.tempo.unwrap_or(0.0);
    wire.position_beats = t.position_beats.unwrap_or(0.0);
    wire.position_seconds = t.position_seconds.unwrap_or(0.0);
    (wire.numerator, wire.denominator) = t.time_signature.unwrap_or((0, 0));
    wire.bar_start_beats = t.bar_start_beats.unwrap_or(0.0);
    wire.bar_number = t.bar_number.unwrap_or(0);
    (wire.loop_start, wire.loop_end) = t.loop_beats.unwrap_or((0.0, 0.0));
    wire
}

fn decode_transport(wire: &WireTransport) -> Option<Transport> {
    if wire.present == 0 {
        return None;
    }
    let when = |bit: u32, value: f64| (wire.has & bit != 0 && value.is_finite()).then_some(value);
    Some(Transport {
        playing: wire.flags & PLAYING != 0,
        recording: wire.flags & RECORDING != 0,
        looping: wire.flags & LOOPING != 0,
        tempo: when(HAS_TEMPO, wire.tempo),
        position_beats: when(HAS_BEATS, wire.position_beats),
        position_seconds: when(HAS_SECONDS, wire.position_seconds),
        time_signature: (wire.has & HAS_SIGNATURE != 0)
            .then_some((wire.numerator, wire.denominator)),
        bar_start_beats: when(HAS_BAR_START, wire.bar_start_beats),
        bar_number: (wire.has & HAS_BAR_NUMBER != 0).then_some(wire.bar_number),
        loop_beats: (wire.has & HAS_LOOP != 0
            && wire.loop_start.is_finite()
            && wire.loop_end.is_finite())
        .then_some((wire.loop_start, wire.loop_end)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_of_event_and_the_transport_cross_the_block() {
        let layout = Layout::new(2, 1, 64);
        let host = Block::create(layout).unwrap();
        let fd = host.memory().fd();
        // SAFETY: a duplicate of a descriptor this test owns.
        let duplicate = unsafe { std::os::fd::OwnedFd::from_raw_fd(libc::dup(fd)) };
        use std::os::fd::FromRawFd;
        let child = Block::attach(
            SharedMemory::from_fd(duplicate, layout.len).unwrap(),
            layout,
        )
        .unwrap();
        let mut events = EventBuffer::default();
        let note = NoteTarget {
            port: 0,
            channel: 3,
            key: 60,
            note_id: 7,
        };
        let kinds = [
            EventKind::NoteOn {
                note,
                velocity: 0.5,
            },
            EventKind::NoteOff {
                note,
                velocity: 0.25,
            },
            EventKind::NoteChoke { note },
            EventKind::NoteEnd { note },
            EventKind::NoteExpression {
                expression: Expression::Tuning,
                note,
                value: -2.0,
            },
            EventKind::ParamMod {
                param_id: 4,
                note,
                amount: 0.1,
            },
            EventKind::ParamGesture {
                param_id: 4,
                begin: true,
            },
            EventKind::Midi {
                port: 1,
                data: [0x90, 60, 100],
            },
            EventKind::Midi2 {
                port: 0,
                data: [1, 2, 3, 4],
            },
        ];
        for (time, kind) in kinds.iter().enumerate() {
            events.push(Event {
                time: time as u32,
                kind: *kind,
            });
        }
        events.push_sysex(9, 2, &[0xf0, 1, 2, 0xf7]);
        let transport = Transport {
            playing: true,
            tempo: Some(128.0),
            position_beats: Some(4.5),
            time_signature: Some((7, 8)),
            loop_beats: Some((0.0, 16.0)),
            ..Transport::default()
        };
        let inputs = vec![vec![0.5_f32; 64], vec![-0.5; 64]];
        host.write_request(0..32, &inputs, &events, Some(&transport), true);
        let (mut read_inputs, mut read_events, mut read_transport) =
            (vec![vec![0.0; 64]; 2], EventBuffer::default(), None);
        let (frames, reset) =
            child.read_request(&mut read_inputs, &mut read_events, &mut read_transport);
        assert_eq!((frames, reset), (32, true));
        assert_eq!(read_inputs[1][..32], [-0.5; 32]);
        assert_eq!(read_transport, Some(transport));
        let read: Vec<_> = read_events.iter().map(|event| event.kind).collect();
        assert_eq!(read[..kinds.len()], kinds);
        let sysex = read_events.iter().last().unwrap();
        assert_eq!(read_events.sysex(sysex), Some(&[0xf0, 1, 2, 0xf7][..]));

        let outputs = vec![vec![f32::NAN; 64]];
        child.write_reply(16, &outputs, &read_events);
        let mut host_outputs = vec![vec![1.0; 64]];
        let mut back = EventBuffer::default();
        host.read_reply(0..16, &mut host_outputs, &mut back);
        assert_eq!(
            host_outputs[0][..16],
            [0.0; 16],
            "non-finite samples never pass"
        );
        assert_eq!(back.len(), read_events.len());
    }

    /// The child is another program and may be broken or hostile: whatever it leaves in
    /// the region, the host reads a block within its own buffers and the block's bounds.
    #[test]
    fn a_reply_of_garbage_is_read_within_bounds() {
        let layout = Layout::new(1, 2, 64);
        let host = Block::create(layout).unwrap();
        let region = host.memory().as_ptr();
        let mut seed: u64 = 0x0bad_c0de_5eed;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..200 {
            // Everything after the handshake words, as a child could scribble it.
            let from = std::mem::offset_of!(Header, frames);
            for at in from..layout.len {
                // SAFETY: inside the region.
                unsafe { region.add(at).write_volatile(next() as u8) };
            }
            let header = host.header();
            // SAFETY: header fields; no child is attached.
            unsafe {
                set(
                    &raw mut (*header).events_out,
                    if round % 2 == 0 {
                        u32::MAX
                    } else {
                        next() as u32
                    },
                );
                set(&raw mut (*header).sysex_out, u32::MAX);
            }
            // A SysEx event pointing past the pool, one inside it, and events timed far
            // past the block.
            let slots = host.at::<WireEvent>(layout.events_out);
            let sysex = |start: u32, len: u32| WireEvent {
                time: u32::MAX,
                kind: kind::SYSEX,
                data: [start, len, 0, 0],
                ..WireEvent::default()
            };
            // SAFETY: the first slots of the event area.
            unsafe {
                slots.write_volatile(sysex(u32::MAX - 2, 8));
                slots.add(1).write_volatile(sysex(SYSEX as u32 - 4, 8));
                slots.add(2).write_volatile(sysex(8, 16));
                slots.add(3).write_volatile(WireEvent {
                    time: u32::MAX,
                    kind: kind::PARAM_VALUE,
                    value: f64::NAN,
                    ..WireEvent::default()
                });
                slots.add(4).write_volatile(WireEvent {
                    time: 1 << 30,
                    kind: kind::MIDI,
                    port: 0,
                    ..WireEvent::default()
                });
            }
            let mut outputs = vec![vec![0.0_f32; 64]; 3];
            let mut events = EventBuffer::default();
            host.read_reply(0..48, &mut outputs, &mut events);
            assert!(outputs.iter().flatten().all(|sample| sample.is_finite()));
            assert_eq!(outputs[2], [0.0; 64], "a channel the block doesn't have");
            assert!(events.len() <= EVENTS);
            for event in events.iter() {
                assert!(event.time < 48, "{event:?}");
                match event.kind {
                    EventKind::ParamValue { value, .. } => assert!(value.is_finite()),
                    EventKind::SysEx { .. } => {
                        assert!(
                            events
                                .sysex(event)
                                .is_some_and(|bytes| bytes.len() <= SYSEX)
                        );
                    }
                    _ => {}
                }
            }
            assert!(
                events
                    .iter()
                    .any(|event| events.sysex(event).is_some_and(|bytes| bytes.len() == 16)),
                "the SysEx inside the pool is read"
            );
        }
    }

    #[test]
    fn a_region_for_another_layout_is_refused() {
        use std::os::fd::FromRawFd;
        let host = Block::create(Layout::new(2, 2, 64)).unwrap();
        let other = Layout::new(1, 2, 64);
        // SAFETY: a duplicate of a descriptor this test owns.
        let duplicate = unsafe { std::os::fd::OwnedFd::from_raw_fd(libc::dup(host.memory().fd())) };
        let memory = SharedMemory::from_fd(duplicate, other.len).unwrap();
        assert!(Block::attach(memory, other).is_err());
    }
}
