//! What the unit calls back during render: input audio, the host's musical time and
//! transport, and its MIDI output.

use std::sync::atomic::{AtomicU32, AtomicU64};

use nova_midi::message::fixed_length;
use nova_midi::ump::{MessageType, packet_to_midi1};

use super::*;

/// What the render callbacks read, at a fixed address for the unit's life.
pub(super) struct RenderState {
    pub(super) scratch: Scratch,
    /// First channel of each input bus in the scratch.
    pub(super) input_offsets: Vec<usize>,
    pub(super) sample_time: f64,
    /// MIDI the unit sent during the current render (times within the chunk).
    pub(super) midi_out: EventBuffer,
    /// Frames of the chunk being rendered (MIDI output times are clamped to it).
    pub(super) frames: u32,
    /// A SysEx message arriving in UMP SysEx7 packets, framed with F0 and F7.
    pub(super) sysex: [u8; SYSEX_BYTES],
    pub(super) sysex_len: usize,
    /// Event lists the unit delivered through the UMP callback since activation.
    pub(super) event_lists: u32,
}

/// The host's musical time and transport, as the unit's host callbacks read them.
///
/// The render thread publishes it before each block. A unit may call its host callbacks
/// from any thread at any time (its editor, a timer), so every field is an atomic: such a
/// call may see two blocks' values side by side, but never a value half written.
#[derive(Debug)]
pub(super) struct HostTime {
    sample_rate: f64,
    /// Whether the host gave a transport for the block.
    known: AtomicBool,
    playing: AtomicBool,
    recording: AtomicBool,
    looping: AtomicBool,
    /// Whether `playing` differs from the block before.
    changed: AtomicBool,
    /// Whether `sample` is the transport's own position rather than a count of frames
    /// rendered.
    positioned: AtomicBool,
    numerator: AtomicU32,
    denominator: AtomicU32,
    // f64s, as their bits.
    tempo: AtomicU64,
    beats: AtomicU64,
    bar_start: AtomicU64,
    sample: AtomicU64,
    loop_start: AtomicU64,
    loop_end: AtomicU64,
}

impl HostTime {
    pub(super) fn new(sample_rate: f64) -> Self {
        let zero = || AtomicU64::new(0.0_f64.to_bits());
        Self {
            sample_rate,
            known: AtomicBool::new(false),
            playing: AtomicBool::new(false),
            recording: AtomicBool::new(false),
            looping: AtomicBool::new(false),
            changed: AtomicBool::new(false),
            positioned: AtomicBool::new(false),
            numerator: AtomicU32::new(4),
            denominator: AtomicU32::new(4),
            tempo: AtomicU64::new(120.0_f64.to_bits()),
            beats: zero(),
            bar_start: zero(),
            sample: zero(),
            loop_start: zero(),
            loop_end: zero(),
        }
    }

    /// The render thread, before a block: the block's transport (missing values as hosts
    /// default them) and the frames rendered so far.
    pub(super) fn publish(&self, transport: Option<&Transport>, sample_time: f64) {
        let was_playing = self.known.load(Ordering::Relaxed).then(|| self.playing());
        let now = transport.copied().unwrap_or_default();
        self.changed.store(
            was_playing != transport.map(|transport| transport.playing),
            Ordering::Relaxed,
        );
        self.known.store(transport.is_some(), Ordering::Relaxed);
        self.playing.store(now.playing, Ordering::Relaxed);
        self.recording.store(now.recording, Ordering::Relaxed);
        self.looping.store(now.looping, Ordering::Relaxed);
        let (numerator, denominator) = now.time_signature.unwrap_or((4, 4));
        self.numerator
            .store(u32::from(numerator), Ordering::Relaxed);
        self.denominator
            .store(u32::from(denominator), Ordering::Relaxed);
        let (loop_start, loop_end) = now.loop_beats.unwrap_or((0.0, 0.0));
        let position = now
            .position_seconds
            .map(|seconds| seconds * self.sample_rate);
        self.positioned.store(position.is_some(), Ordering::Relaxed);
        for (field, value) in [
            (&self.tempo, now.tempo.unwrap_or(120.0)),
            (&self.beats, now.position_beats.unwrap_or(0.0)),
            (&self.bar_start, now.bar_start_beats.unwrap_or(0.0)),
            (&self.sample, position.unwrap_or(sample_time)),
            (&self.loop_start, loop_start),
            (&self.loop_end, loop_end),
        ] {
            field.store(value.to_bits(), Ordering::Relaxed);
        }
    }

    /// The render thread, as rendering moves on within a block: without a position from
    /// the transport, the frames rendered are the position.
    pub(super) fn rendered_to(&self, sample_time: f64) {
        if !self.positioned.load(Ordering::Relaxed) {
            self.sample.store(sample_time.to_bits(), Ordering::Relaxed);
        }
    }

    fn playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }
}

fn load(field: &AtomicU64) -> f64 {
    f64::from_bits(field.load(Ordering::Relaxed))
}

/// The longest SysEx message reassembled from UMP packets (longer ones are dropped).
pub(super) const SYSEX_BYTES: usize = 1024;

/// The most words in a `MIDIEventPacket` (the length of its `words` array).
const EVENT_PACKET_WORDS: usize = 64;

/// The unit's MIDI output as Universal MIDI Packets
/// (`kAudioUnitProperty_MIDIOutputEventListCallback`, macOS 12+), during render. Called
/// from the block [`AuInstance::activate`] installs.
///
/// # Safety
///
/// `list` is null or a `MIDIEventList` valid for the call.
pub(super) unsafe fn midi_event_list(
    state: &mut RenderState,
    cable: u8,
    list: *const c_void,
) -> OSStatus {
    if list.is_null() {
        return -50;
    }
    state.event_lists = state.event_lists.saturating_add(1);
    // MIDIEventList: protocol (i32), packet count (u32), then packets: u64 timestamp, u32
    // word count, the words (MIDIEventPacketNext is the word after the last).
    let base = list as *const u8;
    // SAFETY: a valid event list for the call.
    let count = unsafe { ptr::read_unaligned(base.add(4) as *const u32) };
    // SAFETY: the packets start 8 bytes into the list the unit passed, which is valid for the call.
    let mut packet = unsafe { base.add(8) };
    for _ in 0..count.min(1024) {
        // SAFETY: inside the list the unit handed over.
        let (stamp, words) = unsafe {
            (
                ptr::read_unaligned(packet as *const u64),
                ptr::read_unaligned(packet.add(8) as *const u32) as usize,
            )
        };
        if words > EVENT_PACKET_WORDS {
            // No packet is that long, so the list is broken, and where its next packet
            // starts is anyone's guess: nothing more of it is read.
            break;
        }
        let mut data = [0_u32; EVENT_PACKET_WORDS];
        for (index, word) in data[..words].iter_mut().enumerate() {
            // SAFETY: `words` words follow the header.
            *word = unsafe { ptr::read_unaligned(packet.add(12 + 4 * index) as *const u32) };
        }
        let time = stamp.min(u64::from(state.frames.saturating_sub(1))) as u32;
        push_ump(state, time, u16::from(cable), &data[..words]);
        // SAFETY: the next packet follows this one's header and `words` words, inside the list (or
        // one past its end, which is only read if the count says another packet is there).
        packet = unsafe { packet.add(12 + 4 * words) };
    }
    0
}

/// Splits UMP words into events: MIDI 1.0 channel voice and system messages become MIDI
/// 1.0 events, SysEx7 is reassembled into SysEx, other message types (MIDI 2.0 channel
/// voice, stream, flex data) are passed on as MIDI 2.0 packets; utility messages are
/// dropped, as are system and channel-voice packets whose status isn't one.
fn push_ump(state: &mut RenderState, time: u32, port: u16, mut words: &[u32]) {
    while let Some(&first) = words.first() {
        let message_type = first >> 28;
        let size = MessageType::of(first).words().min(words.len());
        let packet = &words[..size];
        words = &words[size..];
        match message_type {
            0x0 => {}
            0x1 | 0x2 => {
                if let Some((data, _)) = packet_to_midi1(packet) {
                    state.midi_out.push(nova_graph::Event {
                        time,
                        kind: EventKind::Midi { port, data },
                    });
                }
            }
            0x3 if size == 2 => {
                let status = (first >> 20) & 0xf;
                let count = ((first >> 16) & 0xf).min(6) as usize;
                let second = packet[1];
                let bytes = [
                    (first >> 8) as u8,
                    first as u8,
                    (second >> 24) as u8,
                    (second >> 16) as u8,
                    (second >> 8) as u8,
                    second as u8,
                ];
                if matches!(status, 0 | 1) {
                    // Complete in one packet, or the start of one.
                    state.sysex[0] = 0xF0;
                    state.sysex_len = 1;
                }
                if state.sysex_len == 0 {
                    // A continuation without a start: drop it.
                    continue;
                }
                if state.sysex_len + count + 1 > SYSEX_BYTES {
                    state.sysex_len = 0;
                    continue;
                }
                let start = state.sysex_len;
                state.sysex[start..start + count].copy_from_slice(&bytes[..count]);
                state.sysex_len += count;
                if matches!(status, 0 | 3) {
                    let end = state.sysex_len;
                    state.sysex[end] = 0xF7;
                    state
                        .midi_out
                        .push_sysex(time, port, &state.sysex[..end + 1]);
                    state.sysex_len = 0;
                }
            }
            _ => {
                let mut data = [0_u32; 4];
                data[..size].copy_from_slice(packet);
                state.midi_out.push(nova_graph::Event {
                    time,
                    kind: EventKind::Midi2 { port, data },
                });
            }
        }
    }
}

/// The unit's MIDI output (`kAudioUnitProperty_MIDIOutputCallback`), during render:
/// packets (each stamped with its sample offset) are split into MIDI 1.0 messages and
/// SysEx.
pub(super) unsafe extern "C" fn midi_output(
    user_data: *mut c_void,
    _timestamp: *const AudioTimeStamp,
    _output: u32,
    packets: *const c_void,
) -> OSStatus {
    // SAFETY: the user data is the processor's RenderState, rendering on this thread.
    let (Some(state), false) = (
        unsafe { (user_data as *mut RenderState).as_mut() },
        packets.is_null(),
    ) else {
        return -50;
    };
    // MIDIPacketList: u32 count, then packets packed to 4 bytes: u64 timestamp, u16
    // length, bytes; on ARM each next packet starts 4-byte aligned (MIDIPacketNext).
    let base = packets as *const u8;
    // SAFETY: a valid packet list for the call.
    let count = unsafe { ptr::read_unaligned(base as *const u32) };
    // SAFETY: the packets start 4 bytes into the list the unit passed, which is valid for the call.
    let mut packet = unsafe { base.add(4) };
    for _ in 0..count.min(1024) {
        // SAFETY: inside the list the unit handed over.
        let (stamp, length) = unsafe {
            (
                ptr::read_unaligned(packet as *const u64),
                ptr::read_unaligned(packet.add(8) as *const u16) as usize,
            )
        };
        // SAFETY: a packet's `length` bytes follow its 10-byte header inside the list the unit
        // passed; they are only read during the call.
        let data = unsafe { std::slice::from_raw_parts(packet.add(10), length) };
        let time = (stamp.min(u64::from(state.frames.saturating_sub(1)))) as u32;
        push_midi(&mut state.midi_out, time, data);
        let end = packet as usize + 10 + length;
        let next = if cfg!(any(target_arch = "aarch64", target_arch = "arm")) {
            (end + 3) & !3
        } else {
            end
        };
        packet = next as *const u8;
    }
    0
}

/// Splits raw MIDI bytes into events: channel messages, SysEx, system messages. A byte
/// that starts no message (data without a status, an undefined status, a stray F7) is
/// skipped; a message cut short at the end is filled with zeroes.
pub(super) fn push_midi(out: &mut EventBuffer, time: u32, mut data: &[u8]) {
    while let Some(&status) = data.first() {
        if status == 0xF0 {
            let end = data
                .iter()
                .position(|&b| b == 0xF7)
                .map_or(data.len(), |i| i + 1);
            out.push_sysex(time, 0, &data[..end]);
            data = &data[end..];
            continue;
        }
        let Some(length) = fixed_length(status) else {
            data = &data[1..];
            continue;
        };
        let length = length.min(data.len());
        let mut message = [0_u8; 3];
        message[..length].copy_from_slice(&data[..length]);
        out.push(nova_graph::Event {
            time,
            kind: EventKind::Midi {
                port: 0,
                data: message,
            },
        });
        data = &data[length..];
    }
}

pub(super) unsafe extern "C" fn render_input(
    refcon: *mut c_void,
    _flags: *mut u32,
    _timestamp: *const AudioTimeStamp,
    bus: u32,
    frames: u32,
    data: *mut AudioBufferList,
) -> OSStatus {
    // SAFETY: the refcon is the processor's boxed RenderState; the list is the unit's.
    let (Some(state), Some(list)) = (unsafe { (refcon as *mut RenderState).as_mut() }, unsafe {
        data.as_mut()
    }) else {
        return -50; // paramErr
    };
    let size = state.scratch.sample_size();
    // A bus the host never described has no channels: its buffers are silenced.
    let first = state.input_offsets.get(bus as usize).copied();
    let count = list.mNumberBuffers as usize;
    // SAFETY: the list holds `mNumberBuffers` buffers.
    let buffers = unsafe { std::slice::from_raw_parts_mut(list.mBuffers.as_mut_ptr(), count) };
    let frames = frames as usize;
    for (index, buffer) in buffers.iter_mut().enumerate() {
        match first.and_then(|first| state.scratch.channel_ptr(true, first + index)) {
            Some((channel, len)) if len >= frames => {
                if buffer.mData.is_null() {
                    buffer.mData = channel;
                } else {
                    let bytes = (buffer.mDataByteSize as usize).min(frames * size);
                    // SAFETY: the unit's buffer holds `mDataByteSize` bytes, ours `len`
                    // samples.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            channel as *const u8,
                            buffer.mData as *mut u8,
                            bytes,
                        )
                    };
                }
                buffer.mDataByteSize = (frames * size) as u32;
            }
            _ => {
                if !buffer.mData.is_null() {
                    // SAFETY: as above.
                    unsafe {
                        ptr::write_bytes(buffer.mData as *mut u8, 0, buffer.mDataByteSize as usize)
                    };
                }
            }
        }
    }
    0
}

/// Writes `value` through an out-pointer a unit may have left null.
///
/// # Safety
///
/// `target` is null or valid for a write of `T`.
unsafe fn write<T>(target: *mut T, value: T) {
    // SAFETY: valid when not null, as the caller promises.
    if let Some(target) = unsafe { target.as_mut() } {
        *target = value;
    }
}

/// `paramErr`.
const NO_HOST_TIME: OSStatus = -50;
/// `kAudioUnitErr_CannotDoInCurrentContext`: the host has no transport to report.
const NO_TRANSPORT: OSStatus = -10879;

/// The host callbacks below are `HostCallbackInfo`'s: `data` is the `hostUserData` given
/// with them, a [`HostTime`] that outlives their registration, and the other pointers are
/// the calling unit's out-parameters, each null or writable.
pub(super) unsafe extern "C" fn beat_and_tempo(
    data: *mut c_void,
    beat: *mut f64,
    tempo: *mut f64,
) -> OSStatus {
    // SAFETY: the registered `HostTime` (or null), shared with the render thread through
    // atomics only.
    let Some(time) = (unsafe { (data as *const HostTime).as_ref() }) else {
        return NO_HOST_TIME;
    };
    if !time.known.load(Ordering::Relaxed) {
        return NO_TRANSPORT;
    }
    // SAFETY: the unit's out-pointers.
    unsafe {
        write(beat, load(&time.beats));
        write(tempo, load(&time.tempo));
    }
    0
}

pub(super) unsafe extern "C" fn musical_time(
    data: *mut c_void,
    delta: *mut u32,
    numerator: *mut f32,
    denominator: *mut u32,
    downbeat: *mut f64,
) -> OSStatus {
    // SAFETY: as in `beat_and_tempo`.
    let Some(time) = (unsafe { (data as *const HostTime).as_ref() }) else {
        return NO_HOST_TIME;
    };
    if !time.known.load(Ordering::Relaxed) {
        return NO_TRANSPORT;
    }
    let beats = load(&time.beats);
    let tempo = load(&time.tempo).max(1.0);
    let to_next = (beats.ceil() - beats) * 60.0 / tempo * time.sample_rate;
    // SAFETY: the unit's out-pointers.
    unsafe {
        write(delta, to_next.round() as u32);
        write(numerator, time.numerator.load(Ordering::Relaxed) as f32);
        write(denominator, time.denominator.load(Ordering::Relaxed));
        write(downbeat, load(&time.bar_start));
    }
    0
}

pub(super) unsafe extern "C" fn transport_state2(
    data: *mut c_void,
    playing: *mut u8,
    recording: *mut u8,
    changed: *mut u8,
    sample: *mut f64,
    cycling: *mut u8,
    cycle_start: *mut f64,
    cycle_end: *mut f64,
) -> OSStatus {
    // SAFETY: as in `beat_and_tempo`.
    let Some(time) = (unsafe { (data as *const HostTime).as_ref() }) else {
        return NO_HOST_TIME;
    };
    let flag = |flag: &AtomicBool| u8::from(flag.load(Ordering::Relaxed));
    // SAFETY: the unit's out-pointers.
    unsafe {
        write(playing, flag(&time.playing));
        write(recording, flag(&time.recording));
        write(changed, flag(&time.changed));
        write(sample, load(&time.sample));
        write(cycling, flag(&time.looping));
        write(cycle_start, load(&time.loop_start));
        write(cycle_end, load(&time.loop_end));
    }
    0
}

pub(super) unsafe extern "C" fn transport_state(
    data: *mut c_void,
    playing: *mut u8,
    changed: *mut u8,
    sample: *mut f64,
    cycling: *mut u8,
    cycle_start: *mut f64,
    cycle_end: *mut f64,
) -> OSStatus {
    // SAFETY: forwarded unchanged.
    unsafe {
        transport_state2(
            data,
            playing,
            ptr::null_mut(),
            changed,
            sample,
            cycling,
            cycle_start,
            cycle_end,
        )
    }
}
