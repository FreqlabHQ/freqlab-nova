//! Events in and out of `process` and `flush_params`.
//!
//! Each backend delivers the host's events in one of two ways, both behind [`InputEvents`]:
//! a list it reads in place on access ([`InputEventList`], CLAP's `clap_input_events`), or
//! a slice of events it translated before the call, sorted by time (VST3 and AU, which merge
//! their parameter queues and event lists into an [`InputEventQueue`] sized at activation).
//! Output works the same way: [`OutputEventList`] writes straight to the host, an
//! [`EventBuffer`] collects for the backend to translate after the call.
//!
//! Times are sample offsets from the start of the block. Values are in the core's units,
//! documented on each type; backends convert from their format's.

mod buffer;

use crate::ParamValueEvent;
use crate::types::flag_set;

pub use buffer::{EventBuffer, InputEventBlock, InputEventQueue};

/// The events of one `process` or `flush_params` call.
#[derive(Debug)]
pub struct EventLists<'a> {
    /// What the host sends, sorted by time.
    pub input: InputEvents<'a>,
    /// What the plugin sends back; times must not go backwards.
    pub output: OutputEvents<'a>,
}

/// A host event list a backend reads in place: each access decodes one event.
///
/// `get` is only called with `index < len()`. An event the backend can't decode (a
/// truncated or null entry) is `None`, and readers skip it.
pub trait InputEventList {
    /// How many entries the host's list has. `[realtime-safe]`
    fn len(&self) -> u32;

    /// `[realtime-safe]`
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Entry `index`, decoded. `[realtime-safe]`
    fn get(&self, index: u32) -> Option<InputEvent<'_>>;
}

/// A host event list a backend writes in place. `[realtime-safe]`
pub trait OutputEventList {
    /// False when the host refused the event or the list is full.
    fn try_push(&mut self, event: OutputEvent<'_>) -> bool;
}

/// The input events of one call, sorted by time. Valid only for the call.
#[derive(Clone, Copy)]
pub struct InputEvents<'a> {
    source: InputSource<'a>,
}

impl<'a> std::fmt::Debug for InputEvents<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputEvents")
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy)]
enum InputSource<'a> {
    Slice(&'a [InputEvent<'a>]),
    List(&'a (dyn InputEventList + 'a)),
}

impl<'a> InputEvents<'a> {
    /// No events.
    pub const fn empty() -> Self {
        Self::from_slice(&[])
    }

    /// Events a backend translated before the call. They must be sorted by time.
    pub const fn from_slice(events: &'a [InputEvent<'a>]) -> Self {
        Self {
            source: InputSource::Slice(events),
        }
    }

    /// A host list the backend reads in place.
    pub fn from_list(list: &'a (dyn InputEventList + 'a)) -> Self {
        Self {
            source: InputSource::List(list),
        }
    }

    /// How many entries there are, counting any the backend can't decode.
    pub fn len(&self) -> u32 {
        match self.source {
            InputSource::Slice(events) => events.len() as u32,
            InputSource::List(list) => list.len(),
        }
    }

    /// Whether the call has no entries (ones the backend can't decode count as entries).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Entry `index`; `None` past the end or for one the backend can't decode.
    pub fn get(&self, index: u32) -> Option<InputEvent<'a>> {
        match self.source {
            InputSource::Slice(events) => events.get(index as usize).cloned(),
            // A list's `get` is only for indices below its length.
            InputSource::List(list) => (index < list.len()).then(|| list.get(index)).flatten(),
        }
    }

    /// Every event, skipping any the backend couldn't decode.
    pub fn iter(&self) -> InputEventsIter<'a> {
        InputEventsIter {
            source: self.source,
            index: 0,
            len: self.len(),
        }
    }

    /// The parameter value events, in order.
    pub fn parameter_values(&self) -> impl Iterator<Item = ParamValueEvent> + 'a {
        self.iter().filter_map(|event| match event {
            InputEvent::ParamValue(event) => Some(event),
            _ => None,
        })
    }
}

/// Iterator over a call's input events ([`InputEvents::iter`]).
pub struct InputEventsIter<'a> {
    source: InputSource<'a>,
    index: u32,
    len: u32,
}

impl<'a> std::fmt::Debug for InputEventsIter<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputEventsIter")
            .field("index", &self.index)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl<'a> Iterator for InputEventsIter<'a> {
    type Item = InputEvent<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        while self.index < self.len {
            let index = self.index;
            self.index += 1;
            let event = match self.source {
                InputSource::Slice(events) => events.get(index as usize).cloned(),
                InputSource::List(list) => list.get(index),
            };
            if event.is_some() {
                return event;
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.len.saturating_sub(self.index) as usize;
        (0, Some(remaining))
    }
}

/// Where a call's output events go. Valid only for the call.
pub struct OutputEvents<'a> {
    sink: OutputSink<'a>,
}

impl<'a> std::fmt::Debug for OutputEvents<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sink = match self.sink {
            OutputSink::List(_) => "host list",
            OutputSink::Buffer(_) => "buffer",
        };
        f.debug_struct("OutputEvents").field("sink", &sink).finish()
    }
}

enum OutputSink<'a> {
    List(&'a mut (dyn OutputEventList + 'a)),
    Buffer(&'a mut EventBuffer),
}

impl<'a> OutputEvents<'a> {
    /// The host's list, written in place.
    pub fn from_list(list: &'a mut (dyn OutputEventList + 'a)) -> Self {
        Self {
            sink: OutputSink::List(list),
        }
    }

    /// A buffer the backend drains after the call.
    pub fn from_buffer(buffer: &'a mut EventBuffer) -> Self {
        Self {
            sink: OutputSink::Buffer(buffer),
        }
    }

    /// False when the event was not taken (the host refused it, or the buffer is full).
    /// Nothing is logged: a host that refuses one event tends to refuse the block's, so
    /// the caller counts refusals and reports them at its own pace.
    pub fn try_push(&mut self, event: OutputEvent<'_>) -> bool {
        match &mut self.sink {
            OutputSink::List(list) => list.try_push(event),
            OutputSink::Buffer(buffer) => buffer.try_push(event),
        }
    }
}

/// One event from the host.
#[derive(Debug, Clone)]
pub enum InputEvent<'a> {
    /// A note starts. A MIDI note on with a velocity above 0 arrives as this too.
    NoteOn(HostNote),
    /// A released note; its velocity is the release velocity.
    NoteOff(HostNote),
    /// Stop the note's voice at once, without a release.
    NoteChoke(HostNote),
    /// A voice finished. Plugins send these; a host only passes one on from another
    /// plugin.
    NoteEnd(HostNote),
    /// A per-note expression changed (CLAP note expressions, VST3 note expression value
    /// events, MPE and polyphonic pressure where the port asks for notes).
    NoteExpression(NoteExpressionEvent),
    /// A MIDI 1.0 channel message that isn't a note on or off
    /// ([`InputEvent::from_midi1`]).
    Midi(MidiEvent),
    /// A SysEx message, its bytes borrowed from the host for the call.
    MidiSysex(MidiSysexEvent<'a>),
    /// A MIDI 2.0 Universal MIDI Packet, on a port with the MIDI 2.0 dialect.
    Midi2(Midi2Event),
    /// The host set a parameter at `time`: automation, a host control, a mapped controller.
    ParamValue(ParamValueEvent),
    /// The host modulates a parameter: an offset on top of its value, which stays (CLAP
    /// `clap_event_param_mod`; other formats send none).
    ParamMod(ParamModEvent),
    /// The user took hold of a parameter's control in the host.
    ParamGestureBegin(ParamGestureEvent),
    /// The user let go of it.
    ParamGestureEnd(ParamGestureEvent),
    /// The transport changed inside the block (the block's own transport is in the
    /// process context).
    Transport(TransportEvent),
    /// An event the core has no type for (a CLAP event of another space or type).
    Unknown(UnknownEvent),
}

impl InputEvent<'_> {
    /// A MIDI 1.0 channel message as the core takes it: note on and note off become
    /// [`InputEvent::NoteOn`] and [`InputEvent::NoteOff`] (note on with velocity 0 is a note
    /// off), anything else stays [`InputEvent::Midi`]. Every backend's MIDI input goes
    /// through this, so a plugin never has to tell a MIDI note from a note event.
    pub fn from_midi1(time: u32, port_index: u16, data: [u8; 3]) -> InputEvent<'static> {
        let status = data[0] & 0xF0;
        let velocity = data[2];
        let note = HostNote {
            time,
            note_id: -1,
            port_index: port_index as i16,
            channel: i16::from(data[0] & 0x0F),
            key: i16::from(data[1]),
            velocity: f64::from(velocity) / 127.0,
        };
        match status {
            0x80 => InputEvent::NoteOff(note),
            0x90 if velocity == 0 => InputEvent::NoteOff(note),
            0x90 => InputEvent::NoteOn(note),
            _ => InputEvent::Midi(MidiEvent {
                time,
                port_index,
                data,
            }),
        }
    }

    /// Sample offset within the block.
    pub fn time(&self) -> u32 {
        match self {
            Self::NoteOn(event)
            | Self::NoteOff(event)
            | Self::NoteChoke(event)
            | Self::NoteEnd(event) => event.time,
            Self::NoteExpression(event) => event.time,
            Self::Midi(event) => event.time,
            Self::MidiSysex(event) => event.time,
            Self::Midi2(event) => event.time,
            Self::ParamValue(event) => event.time,
            Self::ParamMod(event) => event.time,
            Self::ParamGestureBegin(event) | Self::ParamGestureEnd(event) => event.time,
            Self::Transport(event) => event.time,
            Self::Unknown(event) => event.time,
        }
    }

    /// The same event at `time` (a backend splitting a block moves events into the part
    /// they fall in).
    pub fn at(mut self, time: u32) -> Self {
        match &mut self {
            Self::NoteOn(event)
            | Self::NoteOff(event)
            | Self::NoteChoke(event)
            | Self::NoteEnd(event) => event.time = time,
            Self::NoteExpression(event) => event.time = time,
            Self::Midi(event) => event.time = time,
            Self::MidiSysex(event) => event.time = time,
            Self::Midi2(event) => event.time = time,
            Self::ParamValue(event) => event.time = time,
            Self::ParamMod(event) => event.time = time,
            Self::ParamGestureBegin(event) | Self::ParamGestureEnd(event) => event.time = time,
            Self::Transport(event) => event.time = time,
            Self::Unknown(event) => event.time = time,
        }
        self
    }
}

/// One event from the plugin to the host.
#[derive(Debug, Clone)]
pub enum OutputEvent<'a> {
    /// A note the plugin starts on an output note port (a note effect, an arpeggiator).
    NoteOn(HostNote),
    /// A note the plugin releases; its velocity is the release velocity.
    NoteOff(HostNote),
    /// A note the plugin cuts off at once, without a release.
    NoteChoke(HostNote),
    /// One of the plugin's voices finished, so the host can stop tracking the note.
    NoteEnd(HostNote),
    /// A per-note expression for a note the plugin sent.
    NoteExpression(NoteExpressionEvent),
    /// A MIDI 1.0 channel message on an output note port with the MIDI dialect.
    Midi(MidiEvent),
    /// A SysEx message. The bytes are copied (by the buffer, or by the host) before the
    /// push returns.
    MidiSysex(MidiSysexEvent<'a>),
    /// A Universal MIDI Packet on an output note port with the MIDI 2.0 dialect.
    Midi2(Midi2Event),
    /// The plugin changed a parameter (from its editor, or an output parameter).
    ParamValue(ParamValueEvent),
    /// A modulation offset, passed to a CLAP host; VST3 and AU have no such event and
    /// drop it.
    ParamMod(ParamModEvent),
    /// The user took hold of a control in the plugin's editor; value events follow until
    /// the matching end.
    ParamGestureBegin(ParamGestureEvent),
    /// The user let go of the control: the gesture's last value event came before this.
    ParamGestureEnd(ParamGestureEvent),
}

impl OutputEvent<'_> {
    /// Sample offset within the block.
    pub fn time(&self) -> u32 {
        match self {
            Self::NoteOn(event)
            | Self::NoteOff(event)
            | Self::NoteChoke(event)
            | Self::NoteEnd(event) => event.time,
            Self::NoteExpression(event) => event.time,
            Self::Midi(event) => event.time,
            Self::MidiSysex(event) => event.time,
            Self::Midi2(event) => event.time,
            Self::ParamValue(event) => event.time,
            Self::ParamMod(event) => event.time,
            Self::ParamGestureBegin(event) | Self::ParamGestureEnd(event) => event.time,
        }
    }
}

/// A note. `-1` in `note_id`, `port_index`, `channel` or `key` is a wildcard (any).
/// `velocity` is 0..=1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostNote {
    /// Sample offset within the block.
    pub time: u32,
    /// The host's note ID, or -1 when it gives none (a note that came as MIDI).
    pub note_id: i32,
    /// Index of the note port the event arrived on or leaves by.
    pub port_index: i16,
    /// MIDI channel, 0..=15.
    pub channel: i16,
    /// MIDI key, 0..=127.
    pub key: i16,
    /// 0..=1 (MIDI's 0..=127 over 127); the release velocity for a note off.
    pub velocity: f64,
}

/// A MIDI 1.0 channel message: status byte and two data bytes (the second 0 for
/// two-byte messages).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiEvent {
    /// Sample offset within the block.
    pub time: u32,
    /// Index of the note port the message arrived on or leaves by.
    pub port_index: u16,
    /// The status byte (message type in the high nibble, channel in the low), then the
    /// two data bytes.
    pub data: [u8; 3],
}

/// A SysEx message. `data` borrows the host's buffer for the call (input) or the plugin's
/// (output), so no message is copied on the audio thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MidiSysexEvent<'a> {
    /// Sample offset within the block.
    pub time: u32,
    /// Index of the note port the message arrived on or leaves by.
    pub port_index: u16,
    /// The whole message, F0 to F7.
    pub data: &'a [u8],
}

/// One Universal MIDI Packet (up to four words).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Midi2Event {
    /// Sample offset within the block.
    pub time: u32,
    /// Index of the note port the packet arrived on or leaves by.
    pub port_index: u16,
    /// The packet's words; those past its length are 0.
    pub data: [u32; 4],
}

/// The per-note expressions, with the units [`NoteExpressionEvent::value`] carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoteExpression {
    /// Linear gain, 0..=4 (1 is unity).
    Volume,
    /// 0 (left) to 1 (right), 0.5 centred.
    Pan,
    /// Semitones, -120..=120.
    Tuning,
    /// 0..=1.
    Vibrato,
    /// 0..=1.
    Expression,
    /// 0..=1.
    Brightness,
    /// 0..=1 (polyphonic aftertouch).
    Pressure,
}

/// A per-note expression set to a value. `-1` in `note_id`, `port_index`, `channel` or
/// `key` is a wildcard (any).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoteExpressionEvent {
    /// Sample offset within the block.
    pub time: u32,
    /// Which expression; it fixes the unit and range of `value`.
    pub expression: NoteExpression,
    /// The note the value is for, or -1 to match by port, channel and key instead.
    pub note_id: i32,
    /// The note port, or -1 for every port.
    pub port_index: i16,
    /// The MIDI channel 0..=15, or -1 for every channel.
    pub channel: i16,
    /// The key 0..=127, or -1 for every key.
    pub key: i16,
    /// In the expression's own unit ([`NoteExpression`]).
    pub value: f64,
}

/// A modulation offset added on top of a parameter's value, in the parameter's host
/// units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamModEvent {
    /// Sample offset within the block.
    pub time: u32,
    /// The parameter's stable ID ([`ParamInfo::id`](crate::ParamInfo::id)).
    pub param_id: u32,
    /// The offset; 0 ends the modulation.
    pub amount: f64,
    /// The note the event is for, or -1 for every note.
    pub note_id: i32,
    /// The note port, or -1 for every port.
    pub port_index: i16,
    /// The MIDI channel 0..=15, or -1 for every channel.
    pub channel: i16,
    /// The key 0..=127, or -1 for every key.
    pub key: i16,
}

/// The start or end of a user's hold on one parameter's control.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamGestureEvent {
    /// Sample offset within the block.
    pub time: u32,
    /// ID of the parameter whose control is held ([`ParamInfo::id`](crate::ParamInfo::id)).
    pub param_id: u32,
}

flag_set! {
    /// Which [`TransportEvent`] fields the host filled, and its play state.
    TransportFlags {
        /// `tempo` and `tempo_inc` are filled.
        HAS_TEMPO = 1 << 0,
        /// The positions, loop points and bar in beats are filled.
        HAS_BEATS_TIMELINE = 1 << 1,
        /// The position and loop points in seconds are filled.
        HAS_SECONDS_TIMELINE = 1 << 2,
        /// `tsig_num` and `tsig_denom` are filled.
        HAS_TIME_SIGNATURE = 1 << 3,
        /// The transport is running.
        IS_PLAYING = 1 << 4,
        /// The host is recording.
        IS_RECORDING = 1 << 5,
        /// The host is cycling between the loop points.
        IS_LOOP_ACTIVE = 1 << 6,
        /// Playing the count-in before a recording starts.
        IS_WITHIN_PRE_ROLL = 1 << 7,
    }
}

impl TransportFlags {
    /// Whether [`TransportEvent::tempo`] and `tempo_inc` are filled.
    pub const fn has_tempo(self) -> bool {
        self.contains(Self::HAS_TEMPO)
    }

    /// Whether the positions, loop points and bar start in beats are filled.
    pub const fn has_beats_timeline(self) -> bool {
        self.contains(Self::HAS_BEATS_TIMELINE)
    }

    /// Whether the position and loop points in seconds are filled.
    pub const fn has_seconds_timeline(self) -> bool {
        self.contains(Self::HAS_SECONDS_TIMELINE)
    }

    /// Whether [`TransportEvent::tsig_num`] and `tsig_denom` are filled.
    pub const fn has_time_signature(self) -> bool {
        self.contains(Self::HAS_TIME_SIGNATURE)
    }

    /// Whether the transport is running; positions only move on while it is.
    pub const fn is_playing(self) -> bool {
        self.contains(Self::IS_PLAYING)
    }

    /// Whether the host is cycling between the loop points.
    pub const fn is_loop_active(self) -> bool {
        self.contains(Self::IS_LOOP_ACTIVE)
    }

    /// Whether the host is recording.
    pub const fn is_recording(self) -> bool {
        self.contains(Self::IS_RECORDING)
    }

    /// Whether the host is playing the count-in before a recording.
    pub const fn is_within_pre_roll(self) -> bool {
        self.contains(Self::IS_WITHIN_PRE_ROLL)
    }
}

/// A frame rate for SMPTE timecode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRate {
    /// Whole frames per second: 24, 25, 30, 48, 50, 60...
    pub frames_per_second: u32,
    /// 0.1 % slower (29.97 for 30, 23.976 for 24): NTSC pull-down.
    pub pull_down: bool,
    /// Drop-frame counting (29.97 drop).
    pub drop_frame: bool,
}

/// The project's timecode: where the timeline's start sits on the SMPTE clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timecode {
    /// The project's frame rate.
    pub frame_rate: FrameRate,
    /// The SMPTE offset of the song start, in subframes (80 per frame), as VST3's
    /// `smpteOffsetSubframes`. With the song position this gives the SMPTE time of a sample.
    pub offset_subframes: i32,
}

/// Pitch classes as a 12-bit mask: bit 0 the root, bit `n` the note `n` semitones above it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PitchSet {
    /// The root's pitch class, 0 (C) to 11 (B).
    pub root: u8,
    /// The 12 bits.
    pub mask: u16,
}

/// The chord the host's chord track holds now (VST3 `Chord`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chord {
    /// The chord's root and its notes.
    pub notes: PitchSet,
    /// The bass note's pitch class when it isn't the root (a slash chord), 0 to 11.
    pub bass: Option<u8>,
}

/// The host's transport at `time`. Positions are in quarter notes (beats) and seconds;
/// the flags say which were filled. What a format may lack is an `Option`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransportEvent {
    /// Sample offset within the block.
    pub time: u32,
    /// Which of the fields below the host filled, and the play state.
    pub flags: TransportFlags,
    /// Beats per minute.
    pub tempo: f64,
    /// Tempo change per sample.
    pub tempo_inc: f64,
    /// The playhead in quarter notes from the song's start; filled with
    /// [`TransportFlags::HAS_BEATS_TIMELINE`].
    pub song_position_beats: f64,
    /// The playhead in seconds from the song's start; filled with
    /// [`TransportFlags::HAS_SECONDS_TIMELINE`].
    pub song_position_seconds: f64,
    /// Where the loop starts, in quarter notes; filled with the beats timeline.
    pub loop_start_beats: f64,
    /// Where the loop ends, in quarter notes; filled with the beats timeline.
    pub loop_end_beats: f64,
    /// Where the loop starts, in seconds; filled with the seconds timeline.
    pub loop_start_seconds: f64,
    /// Where the loop ends, in seconds; filled with the seconds timeline.
    pub loop_end_seconds: f64,
    /// Where the current bar starts, in beats from the song's start.
    pub bar_start_beats: f64,
    /// The current bar, counting from 0 at the song's start.
    pub bar_number: i32,
    /// The time signature's numerator.
    pub tsig_num: u16,
    /// The time signature's denominator.
    pub tsig_denom: u16,
    /// Samples on a clock that runs whenever the host processes, never jumps and is
    /// independent of the transport (CLAP `steady_time`, VST3 `continousTimeSamples`, AU
    /// `mSampleTime`).
    pub steady_time: Option<i64>,
    /// The host's system time at the block's start, in nanoseconds (VST3 `systemTime`, AU
    /// `mHostTime`).
    pub system_time_ns: Option<u64>,
    /// The project's frame rate and SMPTE offset (VST3).
    pub timecode: Option<Timecode>,
    /// The chord track's chord here (VST3 `chord` and `kChordEvent`).
    pub chord: Option<Chord>,
    /// The scale the host's scale or chord track sets (VST3 `kScaleEvent`).
    pub scale: Option<PitchSet>,
    /// Samples from `time` to the next MIDI clock tick (24 per quarter note), when the
    /// host says (VST3 `samplesToNextClock`).
    pub samples_to_next_clock: Option<u32>,
}

impl Default for TransportEvent {
    /// Nothing known: no flags, every position 0, every optional field `None`.
    fn default() -> Self {
        Self {
            time: 0,
            flags: TransportFlags::empty(),
            tempo: 0.0,
            tempo_inc: 0.0,
            song_position_beats: 0.0,
            song_position_seconds: 0.0,
            loop_start_beats: 0.0,
            loop_end_beats: 0.0,
            loop_start_seconds: 0.0,
            loop_end_seconds: 0.0,
            bar_start_beats: 0.0,
            bar_number: 0,
            tsig_num: 0,
            tsig_denom: 0,
            steady_time: None,
            system_time_ns: None,
            timecode: None,
            chord: None,
            scale: None,
            samples_to_next_clock: None,
        }
    }
}

impl TransportEvent {
    /// The bar a bar starting at `bar_start_beats` is, counting from 0 at the song's start
    /// (CLAP's numbering), for formats that say only where the bar starts (VST3, AU): exact
    /// while the time signature hasn't changed since the start.
    pub fn bar_number_at(bar_start_beats: f64, numerator: u16, denominator: u16) -> i32 {
        let bar_beats = 4.0 * f64::from(numerator) / f64::from(denominator.max(1));
        if bar_beats <= 0.0 || !bar_start_beats.is_finite() {
            return 0;
        }
        (bar_start_beats / bar_beats).round() as i32
    }

    /// The same transport `frames` later at `sample_rate`: positions and the clocks move on
    /// at the current tempo (for a block a backend splits). The bar and loop stay.
    pub fn advanced(self, frames: u32, sample_rate: f64) -> Self {
        if frames == 0 || sample_rate <= 0.0 {
            return self;
        }
        let seconds = f64::from(frames) / sample_rate;
        let mut next = self;
        if self.flags.is_playing() {
            next.song_position_seconds += seconds;
            next.song_position_beats += seconds * self.tempo / 60.0;
        }
        next.tempo += self.tempo_inc * f64::from(frames);
        // The host's clocks, as it sent them: one at the end of its range stays there
        // instead of overflowing on the audio thread.
        next.steady_time = self
            .steady_time
            .map(|time| time.saturating_add(i64::from(frames)));
        next.system_time_ns = self
            .system_time_ns
            .map(|time| time.saturating_add((seconds * 1e9) as u64));
        next.samples_to_next_clock = self.samples_to_next_clock.and_then(|clock| {
            let per_tick = sample_rate * 60.0 / self.tempo.max(f64::MIN_POSITIVE) / 24.0;
            if !per_tick.is_finite() || per_tick < 1.0 {
                return None;
            }
            let ahead = (f64::from(clock) - f64::from(frames)).rem_euclid(per_tick);
            Some(ahead.round() as u32)
        });
        next
    }
}

/// An event with no typed form here, passed on so plugins that forward events can. The
/// two identifiers are the format's own (CLAP: event space and type).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownEvent {
    /// Sample offset within the block.
    pub time: u32,
    /// The format's event namespace (CLAP `clap_event_header.space_id`).
    pub space_id: u16,
    /// The event's type within that namespace (CLAP `clap_event_header.type`).
    pub event_type: u16,
}

#[cfg(test)]
mod tests;
