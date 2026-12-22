//! Standard MIDI Files (`.mid`, SMF formats 0, 1 and 2): read and write, with the tempo
//! map to turn ticks into seconds. Parsing is bounded for untrusted files.

pub mod sequence;

use std::collections::VecDeque;

use crate::message;

/// Most events read from one file; more is refused.
pub const MAX_EVENTS: usize = 1 << 20;

/// What happens at a tick.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum TrackEvent {
    /// A channel message, `[status, data1, data2]` (`data2` is 0 for the two-byte
    /// messages). A track holds no other kind of MIDI message as an event: anything else
    /// here is left out when the file is written (system messages go in a
    /// [`SysExEscape`](Self::SysExEscape)).
    Midi([u8; 3]),
    /// SysEx bytes, including F0 (and F7 if the file had it).
    SysEx(Vec<u8>),
    /// An F7 "escape" event: bytes sent exactly as they are (a SysEx continuation packet,
    /// or system messages a file can't otherwise hold). Written back as an F7 event.
    SysExEscape(Vec<u8>),
    /// Microseconds per quarter note.
    Tempo(u32),
    /// `numerator / 2^denominator_power`, e.g. 6/8 is `(6, 3)`, with the metronome's
    /// period in MIDI clocks (24 for a click every quarter) and how many 32nd notes the
    /// file counts as a quarter (8, unless it redefines the beat).
    TimeSignature {
        /// Beats in a bar, as written: 6 for 6/8.
        numerator: u8,
        /// The beat's note value as a power of two: 2 for a quarter, 3 for an eighth.
        denominator_power: u8,
        /// MIDI clocks between metronome clicks; 24 is a click every quarter note.
        clocks_per_click: u8,
        /// 32nd notes in what the file counts as a quarter note: 8, unless it redefines the beat.
        thirty_seconds_per_quarter: u8,
    },
    /// Track name (meta 3).
    Name(String),
    /// A text meta event other than the track name: `kind` is one of [`text`] (text,
    /// copyright, instrument, lyric, marker, cue point, program and device name, or any
    /// other type up to 0x0F).
    Text {
        /// The meta event type, 0x01..=0x0F except 0x03: a [`text`] constant, or a type the
        /// format leaves unassigned.
        kind: u8,
        /// The event's bytes as UTF-8; bytes that aren't valid UTF-8 read as U+FFFD.
        text: String,
    },
    /// Key signature (meta 0x59): flats negative, sharps positive (-7..=7).
    KeySignature {
        /// Sharps in the signature, -7..=7; negative counts flats, 0 is C major or A minor.
        sharps: i8,
        /// Whether the key is minor rather than major.
        minor: bool,
    },
    /// SMPTE offset (meta 0x54): where the track starts. `rate` is the frame-rate code
    /// from the hours byte (0: 24, 1: 25, 2: 29.97 drop, 3: 30 fps).
    SmpteOffset {
        /// Frame-rate code, 0..=3 (bits 5 and 6 of the event's hours byte).
        rate: u8,
        /// Hours, 0..=23 (the low five bits of the hours byte).
        hours: u8,
        /// Minutes, 0..=59.
        minutes: u8,
        /// Seconds, 0..=59.
        seconds: u8,
        /// Frames within the second, below the frame rate.
        frames: u8,
        /// Hundredths of a frame.
        subframes: u8,
    },
    /// Any other meta event: `(type, data)`.
    Meta(u8, Vec<u8>),
    /// Where the track ends, when that is after its last event: the silence that closes a
    /// clip, which is how a file states the clip's length. Read from an end-of-track event
    /// that comes later than the event before it. Written as the track's end-of-track
    /// event, which otherwise sits at the last event; one that isn't the track's latest
    /// tick changes nothing.
    EndOfTrack,
}

/// Text meta event kinds ([`TrackEvent::Text`]).
pub mod text {
    /// Any text: a comment, or at the start of a track its description (meta 0x01).
    pub const TEXT: u8 = 0x01;
    /// Copyright notice (meta 0x02).
    pub const COPYRIGHT: u8 = 0x02;
    /// Instrument name: what the track is meant to be played on (meta 0x04).
    pub const INSTRUMENT: u8 = 0x04;
    /// A lyric, usually one syllable at the tick it is sung (meta 0x05).
    pub const LYRIC: u8 = 0x05;
    /// A marker naming a point in the sequence: a rehearsal letter or section (meta 0x06).
    pub const MARKER: u8 = 0x06;
    /// A cue point: something happening on film or stage at that tick (meta 0x07).
    pub const CUE_POINT: u8 = 0x07;
    /// Program name: the patch the track's next program change selects (meta 0x08).
    pub const PROGRAM_NAME: u8 = 0x08;
    /// Device name: the port or device the track plays on (meta 0x09).
    pub const DEVICE_NAME: u8 = 0x09;
}

/// A note on and the note off that ends it ([`MidiFile::notes`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Note {
    /// MIDI channel, 0..=15.
    pub channel: u8,
    /// Note number, 0..=127; 60 is middle C.
    pub key: u8,
    /// Note-on velocity, 1..=127.
    pub velocity: u8,
    /// Tick of the note on.
    pub start: u64,
    /// `None` for a note never switched off.
    pub end: Option<u64>,
    /// Velocity of the note off, 0..=127; 0 when a note on with velocity 0 ended the note, or
    /// nothing did.
    pub release_velocity: u8,
}

/// An event and its absolute time in ticks.
#[derive(Debug, Clone, PartialEq)]
pub struct TimedEvent {
    /// Ticks from the start of the track, in the file's [`Division`].
    pub tick: u64,
    /// What happens then.
    pub event: TrackEvent,
}

/// How a file counts time: the division word of its header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Division {
    /// Ticks per quarter note (1..=32767). Tempo events say how long a quarter lasts
    /// (120 BPM until the first).
    Ppq(u16),
    /// SMPTE time: `ticks_per_frame` ticks in each frame, `frames_per_second` frames a
    /// second (24, 25, 29 for 29.97 drop-frame, or 30; 1..=128). Ticks are absolute time:
    /// tempo events don't move them.
    Smpte {
        /// Nominal frames per second: 24, 25, 29 (29.97 drop-frame) or 30.
        frames_per_second: u8,
        /// Ticks in each frame, 0..=255; 40 with 25 frames makes a tick a millisecond.
        ticks_per_frame: u8,
    },
}

impl Division {
    fn from_word(word: u16) -> Self {
        if word & 0x8000 == 0 {
            Self::Ppq(word.max(1))
        } else {
            // The high byte is the frame rate, negated.
            Self::Smpte {
                frames_per_second: ((word >> 8) as u8 as i8).unsigned_abs(),
                ticks_per_frame: word as u8,
            }
        }
    }

    fn word(self) -> u16 {
        match self {
            Self::Ppq(ticks) => ticks.clamp(1, 0x7fff),
            Self::Smpte {
                frames_per_second,
                ticks_per_frame,
            } => {
                let rate = (frames_per_second.clamp(1, 128) as i8).wrapping_neg() as u8;
                (u16::from(rate) << 8) | u16::from(ticks_per_frame)
            }
        }
    }

    /// Ticks per quarter note; `None` for SMPTE time, which has no quarter.
    pub fn ticks_per_quarter(self) -> Option<u16> {
        match self {
            Self::Ppq(ticks) => Some(ticks),
            Self::Smpte { .. } => None,
        }
    }

    /// Seconds per tick while a quarter note lasts `tempo` microseconds (SMPTE time
    /// ignores it). The nominal frame rate counts: 29 for 29.97 drop-frame.
    fn seconds_per_tick(self, tempo: u32) -> f64 {
        match self {
            Self::Ppq(ticks) => f64::from(tempo) * 1e-6 / f64::from(ticks.max(1)),
            Self::Smpte {
                frames_per_second,
                ticks_per_frame,
            } => {
                let per_second = u32::from(frames_per_second) * u32::from(ticks_per_frame);
                1.0 / f64::from(per_second.max(1))
            }
        }
    }
}

/// A MIDI file. Ticks count as [`MidiFile::division`] says, and a file read and written
/// back keeps its division, its ticks, every event and where each track ends (text that
/// isn't UTF-8 is read with the bad bytes replaced, so it alone can differ).
#[derive(Debug, Clone, PartialEq)]
pub struct MidiFile {
    /// 0: one track; 1: simultaneous tracks (the first holds the tempo map); 2: independent
    /// sequences.
    pub format: u16,
    /// How long a tick is: a fraction of a quarter note, or of an SMPTE frame.
    pub division: Division,
    /// Each track's events in time order.
    pub tracks: Vec<Vec<TimedEvent>>,
}

/// Why bytes weren't read as a MIDI file. `at` is the offset in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ParseError {
    /// The bytes don't start with a MIDI file header (`MThd`).
    NotMidi,
    /// The header chunk is shorter than its six bytes.
    HeaderTooShort,
    /// A format other than 0, 1 or 2.
    UnknownFormat(u16),
    /// The file ends inside a chunk or an event.
    Truncated {
        /// Offset of the first byte of the read that ran past the end.
        at: usize,
    },
    /// A variable-length number runs past four bytes.
    NumberTooLong {
        /// Offset just past the number's fourth byte.
        at: usize,
    },
    /// A system common or real-time status byte, which a track can't hold.
    SystemStatus {
        /// The status byte found, 0xF1..=0xFE.
        status: u8,
        /// Offset of that status byte.
        at: usize,
    },
    /// A data byte where a status byte was due, with no running status to use.
    DataWithoutStatus {
        /// Offset of the data byte.
        at: usize,
    },
    /// More than [`MAX_EVENTS`] events.
    TooManyEvents,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::NotMidi => f.write_str("not a MIDI file (no MThd)"),
            Self::HeaderTooShort => f.write_str("MIDI header too short"),
            Self::UnknownFormat(format) => write!(f, "unknown MIDI file format {format}"),
            Self::Truncated { at } => write!(f, "truncated at byte {at}"),
            Self::NumberTooLong { at } => {
                write!(f, "variable-length number too long at byte {at}")
            }
            Self::SystemStatus { status, at } => {
                write!(f, "unexpected system status 0x{status:02x} at byte {at}")
            }
            Self::DataWithoutStatus { at } => write!(f, "data byte with no status at byte {at}"),
            Self::TooManyEvents => write!(f, "more than {MAX_EVENTS} events"),
        }
    }
}

impl std::error::Error for ParseError {}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    /// Where `bytes` starts in the file, for error positions.
    base: usize,
}

impl<'a> Reader<'a> {
    /// The offset in the file of the next byte.
    fn position(&self) -> usize {
        self.base + self.at
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], ParseError> {
        let end = self
            .at
            .checked_add(count)
            .filter(|end| *end <= self.bytes.len())
            .ok_or(ParseError::Truncated {
                at: self.position(),
            })?;
        let slice = &self.bytes[self.at..end];
        self.at = end;
        Ok(slice)
    }

    fn byte(&mut self) -> Result<u8, ParseError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, ParseError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, ParseError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// A variable-length quantity: at most 4 bytes (28 bits), as the format allows.
    fn vlq(&mut self) -> Result<u32, ParseError> {
        let mut value = 0u32;
        for _ in 0..4 {
            let byte = self.byte()?;
            value = (value << 7) | u32::from(byte & 0x7f);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(ParseError::NumberTooLong {
            at: self.position(),
        })
    }
}

impl MidiFile {
    /// An empty file: format 1, 480 ticks per quarter.
    pub fn new() -> Self {
        Self {
            format: 1,
            division: Division::Ppq(480),
            tracks: Vec::new(),
        }
    }

    /// Reads a file's bytes. Unknown chunks are skipped; running status, SysEx (including
    /// F7 escapes) and meta events are understood.
    ///
    /// # Errors
    ///
    /// A [`ParseError`] when the bytes don't start with a valid `MThd` header, the format
    /// isn't 0, 1 or 2, a chunk or event runs past the end of the file, a variable-length
    /// number is longer than four bytes, a track holds a system common or real-time status
    /// or data with no running status, or the file has more than [`MAX_EVENTS`] events.
    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let mut reader = Reader {
            bytes,
            at: 0,
            base: 0,
        };
        if reader.take(4)? != b"MThd" {
            return Err(ParseError::NotMidi);
        }
        let header_len = reader.u32()? as usize;
        if header_len < 6 {
            return Err(ParseError::HeaderTooShort);
        }
        let format = reader.u16()?;
        let track_count = reader.u16()?;
        let division = Division::from_word(reader.u16()?);
        reader.take(header_len - 6)?;
        if format > 2 {
            return Err(ParseError::UnknownFormat(format));
        }
        let mut tracks = Vec::new();
        let mut total = 0usize;
        while tracks.len() < track_count as usize && reader.at < bytes.len() {
            let id = reader.take(4)?;
            let len = reader.u32()? as usize;
            let base = reader.at;
            let chunk = reader.take(len)?;
            if id != b"MTrk" {
                continue;
            }
            let track = Self::parse_track(chunk, base, &mut total)?;
            tracks.push(track);
        }
        Ok(Self {
            format,
            division,
            tracks,
        })
    }

    fn parse_track(
        chunk: &[u8],
        base: usize,
        total: &mut usize,
    ) -> Result<Vec<TimedEvent>, ParseError> {
        let mut reader = Reader {
            bytes: chunk,
            at: 0,
            base,
        };
        let mut events = Vec::new();
        let mut tick = 0u64;
        let mut running = 0u8;
        let mut ended = false;
        while !ended && reader.at < chunk.len() {
            let previous = tick;
            tick += u64::from(reader.vlq()?);
            let mut status = reader.byte()?;
            let event = match status {
                0xff => {
                    let kind = reader.byte()?;
                    let len = reader.vlq()? as usize;
                    let data = reader.take(len)?;
                    match kind {
                        // An end of track at the last event's tick says nothing new.
                        0x2f if tick == previous => break,
                        0x2f => {
                            ended = true;
                            TrackEvent::EndOfTrack
                        }
                        0x51 if len == 3 => TrackEvent::Tempo(
                            (u32::from(data[0]) << 16)
                                | (u32::from(data[1]) << 8)
                                | u32::from(data[2]),
                        ),
                        0x58 if len == 4 => TrackEvent::TimeSignature {
                            numerator: data[0],
                            denominator_power: data[1],
                            clocks_per_click: data[2],
                            thirty_seconds_per_quarter: data[3],
                        },
                        0x03 => TrackEvent::Name(String::from_utf8_lossy(data).into_owned()),
                        0x01..=0x0f => TrackEvent::Text {
                            kind,
                            text: String::from_utf8_lossy(data).into_owned(),
                        },
                        0x59 if len == 2 => TrackEvent::KeySignature {
                            sharps: data[0] as i8,
                            minor: data[1] != 0,
                        },
                        0x54 if len == 5 => TrackEvent::SmpteOffset {
                            rate: (data[0] >> 5) & 3,
                            hours: data[0] & 0x1f,
                            minutes: data[1],
                            seconds: data[2],
                            frames: data[3],
                            subframes: data[4],
                        },
                        _ => TrackEvent::Meta(kind, data.to_vec()),
                    }
                }
                0xf0 | 0xf7 => {
                    let len = reader.vlq()? as usize;
                    let data = reader.take(len)?;
                    // System messages cancel running status.
                    running = 0;
                    if status == 0xf0 {
                        let mut sysex = Vec::with_capacity(len + 1);
                        sysex.push(0xf0);
                        sysex.extend_from_slice(data);
                        TrackEvent::SysEx(sysex)
                    } else {
                        TrackEvent::SysExEscape(data.to_vec())
                    }
                }
                // System common and real-time bytes don't belong in a file's track.
                0xf1..=0xfe => {
                    return Err(ParseError::SystemStatus {
                        status,
                        at: reader.position() - 1,
                    });
                }
                _ => {
                    let first = if status < 0x80 {
                        // Running status: this byte is data.
                        if running == 0 {
                            return Err(ParseError::DataWithoutStatus {
                                at: reader.position() - 1,
                            });
                        }
                        let data = status;
                        status = running;
                        Some(data)
                    } else {
                        running = status;
                        None
                    };
                    let d1 = match first {
                        Some(data) => data,
                        None => reader.byte()?,
                    };
                    let d2 = if message::length(status) == 3 {
                        reader.byte()?
                    } else {
                        0
                    };
                    TrackEvent::Midi([status, d1 & 0x7f, d2 & 0x7f])
                }
            };
            *total += 1;
            if *total > MAX_EVENTS {
                return Err(ParseError::TooManyEvents);
            }
            events.push(TimedEvent { tick, event });
        }
        Ok(events)
    }

    /// The file's bytes, without running status. Every track gets an end-of-track event,
    /// at its last event or at a later [`TrackEvent::EndOfTrack`].
    ///
    /// What the format can't hold is cut to what it can: tracks past the 65535th are left
    /// out, a gap between events longer than 0x0FFF_FFFF ticks is shortened to that (later
    /// events move up with it), and SysEx or meta data past 0x0FFF_FFFF bytes is dropped.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"MThd");
        out.extend_from_slice(&6u32.to_be_bytes());
        let tracks = &self.tracks[..self.tracks.len().min(usize::from(u16::MAX))];
        let format = if tracks.len() > 1 {
            self.format.max(1)
        } else {
            self.format
        };
        out.extend_from_slice(&format.to_be_bytes());
        out.extend_from_slice(&(tracks.len() as u16).to_be_bytes());
        out.extend_from_slice(&self.division.word().to_be_bytes());
        for track in tracks {
            let mut body = Vec::new();
            let mut last = 0u64;
            let mut sorted: Vec<&TimedEvent> = track.iter().collect();
            sorted.sort_by_key(|event| event.tick);
            let mut end = 0u64;
            for event in sorted {
                end = event.tick;
                if matches!(event.event, TrackEvent::EndOfTrack)
                    || matches!(event.event, TrackEvent::Midi([status, ..]) if !message::is_channel_message(status))
                {
                    continue;
                }
                write_delta(&mut body, event.tick - last);
                last = event.tick;
                match &event.event {
                    TrackEvent::Midi([status, data1, data2]) => {
                        let bytes = [*status, data1 & 0x7f, data2 & 0x7f];
                        body.extend_from_slice(&bytes[..message::length(*status)]);
                    }
                    TrackEvent::SysEx(data) => {
                        body.push(0xf0);
                        write_data(&mut body, data.strip_prefix(&[0xf0]).unwrap_or(data));
                    }
                    TrackEvent::SysExEscape(data) => {
                        body.push(0xf7);
                        write_data(&mut body, data);
                    }
                    TrackEvent::Tempo(tempo) => {
                        body.extend_from_slice(&[0xff, 0x51, 3]);
                        body.extend_from_slice(&tempo.to_be_bytes()[1..]);
                    }
                    TrackEvent::TimeSignature {
                        numerator,
                        denominator_power,
                        clocks_per_click,
                        thirty_seconds_per_quarter,
                    } => meta(
                        &mut body,
                        0x58,
                        &[
                            *numerator,
                            *denominator_power,
                            *clocks_per_click,
                            *thirty_seconds_per_quarter,
                        ],
                    ),
                    TrackEvent::Name(name) => meta(&mut body, 0x03, name.as_bytes()),
                    TrackEvent::Text { kind, text } => meta(&mut body, *kind, text.as_bytes()),
                    TrackEvent::KeySignature { sharps, minor } => {
                        meta(&mut body, 0x59, &[*sharps as u8, u8::from(*minor)]);
                    }
                    TrackEvent::SmpteOffset {
                        rate,
                        hours,
                        minutes,
                        seconds,
                        frames,
                        subframes,
                    } => meta(
                        &mut body,
                        0x54,
                        &[
                            ((rate & 3) << 5) | (hours & 0x1f),
                            *minutes,
                            *seconds,
                            *frames,
                            *subframes,
                        ],
                    ),
                    TrackEvent::Meta(kind, data) => meta(&mut body, *kind, data),
                    // Skipped above: it is the end-of-track event written below.
                    TrackEvent::EndOfTrack => {}
                }
            }
            // The events are in tick order, so `end` is the latest tick of them all: the
            // last event's, or that of an end of track after it.
            write_delta(&mut body, end - last);
            body.extend_from_slice(&[0xff, 0x2f, 0]);
            out.extend_from_slice(b"MTrk");
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            out.extend_from_slice(&body);
        }
        out
    }

    /// The tempo changes that time the file, `(tick, microseconds per quarter)` in time
    /// order, from every track (format 1 keeps them in the first); 120 BPM until the
    /// first. Empty for a file in SMPTE time, whose tempo events time nothing. A format 2
    /// file's tracks are independent sequences, each with its own tempo: see
    /// [`track_tempo_map`](Self::track_tempo_map).
    pub fn tempo_map(&self) -> Vec<(u64, u32)> {
        self.tempos(self.tracks.iter().flatten())
    }

    /// The tempo map that times `track`: its own in a format 2 file, the file's otherwise.
    pub fn track_tempo_map(&self, track: usize) -> Vec<(u64, u32)> {
        if self.format == 2 {
            self.tempos(self.tracks.get(track).into_iter().flatten())
        } else {
            self.tempo_map()
        }
    }

    /// Seconds from the start of `track` to `tick` (its own tempo in a format 2 file).
    pub fn track_seconds_at(&self, track: usize, tick: u64) -> f64 {
        self.seconds_with(&self.track_tempo_map(track), tick)
    }

    /// The notes of `track`, each note on paired with the next note off for its channel
    /// and key, in start order.
    pub fn notes(&self, track: usize) -> Vec<Note> {
        let mut notes: Vec<Note> = Vec::new();
        // Per channel and key, the notes still waiting for their note off, oldest first.
        let mut open: Vec<VecDeque<usize>> = vec![VecDeque::new(); 16 * 128];
        for event in self.tracks.get(track).into_iter().flatten() {
            let TrackEvent::Midi([status, key, velocity]) = event.event else {
                continue;
            };
            let channel = status & 15;
            let slot = usize::from(channel) * 128 + usize::from(key & 0x7f);
            match status & 0xf0 {
                0x90 if velocity > 0 => {
                    open[slot].push_back(notes.len());
                    notes.push(Note {
                        channel,
                        key,
                        velocity,
                        start: event.tick,
                        end: None,
                        release_velocity: 0,
                    });
                }
                0x80 | 0x90 => {
                    if let Some(index) = open[slot].pop_front() {
                        notes[index].end = Some(event.tick);
                        notes[index].release_velocity =
                            if status & 0xf0 == 0x80 { velocity } else { 0 };
                    }
                }
                _ => {}
            }
        }
        notes
    }

    fn tempos<'a>(&self, events: impl Iterator<Item = &'a TimedEvent>) -> Vec<(u64, u32)> {
        if matches!(self.division, Division::Smpte { .. }) {
            return Vec::new();
        }
        let mut map: Vec<(u64, u32)> = events
            .filter_map(|event| match event.event {
                TrackEvent::Tempo(tempo) if tempo > 0 => Some((event.tick, tempo)),
                _ => None,
            })
            .collect();
        map.sort_by_key(|(tick, _)| *tick);
        map
    }

    /// Seconds from the start to `tick`: through the tempo map, or straight from the
    /// frame rate in SMPTE time.
    pub fn seconds_at(&self, tick: u64) -> f64 {
        self.seconds_with(&self.tempo_map(), tick)
    }

    fn seconds_with(&self, map: &[(u64, u32)], tick: u64) -> f64 {
        TempoSegments::new(map, self.division).seconds(tick)
    }

    /// Every channel message in every track, merged in time order, with its time in
    /// seconds: what a player or `nova render --notes` plays. A format 2 file's tracks
    /// each run on their own tempo map, all from 0.
    pub fn messages(&self) -> Vec<(f64, [u8; 3])> {
        let mut all: Vec<(f64, usize, [u8; 3])> = Vec::new();
        let shared =
            (self.format != 2).then(|| TempoSegments::new(&self.tempo_map(), self.division));
        for (index, track) in self.tracks.iter().enumerate() {
            // The tempo map's segments once, then a binary search per message: a file
            // with as many tempo changes as notes stays O(n log n).
            let own;
            let segments = match &shared {
                Some(segments) => segments,
                None => {
                    own = TempoSegments::new(&self.track_tempo_map(index), self.division);
                    &own
                }
            };
            for event in track {
                if let TrackEvent::Midi(bytes) = event.event {
                    all.push((segments.seconds(event.tick), all.len(), bytes));
                }
            }
        }
        all.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        all.into_iter()
            .map(|(seconds, _, bytes)| (seconds, bytes))
            .collect()
    }
}

/// Each tempo change's tick, the seconds elapsed at it, and seconds per tick from there.
struct TempoSegments(Vec<(u64, f64, f64)>);

impl TempoSegments {
    fn new(map: &[(u64, u32)], division: Division) -> Self {
        let per_tick = |tempo: u32| division.seconds_per_tick(tempo);
        let mut segments = vec![(0u64, 0.0, per_tick(500_000))];
        for &(tick, tempo) in map {
            let &(at, seconds, rate) = segments.last().unwrap_or(&(0, 0.0, 0.0));
            let start = seconds + tick.saturating_sub(at) as f64 * rate;
            if tick == at {
                // Same tick: the later change wins.
                if let Some(last) = segments.last_mut() {
                    last.2 = per_tick(tempo);
                }
            } else {
                segments.push((tick, start, per_tick(tempo)));
            }
        }
        Self(segments)
    }

    fn seconds(&self, tick: u64) -> f64 {
        let index = self
            .0
            .partition_point(|&(at, _, _)| at <= tick)
            .saturating_sub(1);
        let (at, seconds, rate) = self.0[index];
        seconds + tick.saturating_sub(at) as f64 * rate
    }
}

impl Default for MidiFile {
    fn default() -> Self {
        Self::new()
    }
}

/// The largest variable-length quantity: 28 bits in four bytes.
const MAX_VLQ: u32 = 0x0fff_ffff;

fn meta(body: &mut Vec<u8>, kind: u8, data: &[u8]) {
    body.extend_from_slice(&[0xff, kind]);
    write_data(body, data);
}

/// `data` behind its length, cut to the longest a length can state.
fn write_data(body: &mut Vec<u8>, data: &[u8]) {
    let data = &data[..data.len().min(MAX_VLQ as usize)];
    write_vlq(body, data.len() as u32);
    body.extend_from_slice(data);
}

/// The ticks since the event before, cut to the longest gap a delta can state.
fn write_delta(body: &mut Vec<u8>, ticks: u64) {
    write_vlq(body, ticks.min(u64::from(MAX_VLQ)) as u32);
}

/// `value` (at most [`MAX_VLQ`]) as a variable-length quantity.
fn write_vlq(out: &mut Vec<u8>, value: u32) {
    debug_assert!(value <= MAX_VLQ);
    let mut bytes = [0u8; 4];
    let mut count = 0;
    let mut rest = value;
    loop {
        bytes[count] = (rest & 0x7f) as u8;
        count += 1;
        rest >>= 7;
        if rest == 0 {
            break;
        }
    }
    for index in (0..count).rev() {
        out.push(bytes[index] | if index > 0 { 0x80 } else { 0 });
    }
}

#[cfg(test)]
mod tests;
