//! OSC argument values: borrowed ([`OscArgRef`], what decoding hands out without
//! allocating) and owned ([`OscArg`]), plus the small fixed-size types.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Seconds between the NTP epoch (1900-01-01) and the Unix epoch (1970-01-01).
const NTP_UNIX_OFFSET: u64 = 2_208_988_800;

/// An OSC time tag: a 64-bit NTP timestamp (32 bits of seconds since 1900, 32 bits of
/// fraction). The value 1 means "immediately".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OscTimeTag(pub u64);

impl OscTimeTag {
    /// The special time tag meaning "process as soon as it arrives".
    pub const IMMEDIATELY: Self = Self(1);

    /// The whole seconds since 1900-01-01 (the high 32 bits).
    pub const fn seconds(self) -> u32 {
        (self.0 >> 32) as u32
    }

    /// The fraction of a second in units of 2^-32 s (the low 32 bits).
    pub const fn fraction(self) -> u32 {
        self.0 as u32
    }

    /// Builds a time tag from seconds since 1900 and a 2^-32 s fraction.
    pub const fn from_parts(seconds: u32, fraction: u32) -> Self {
        Self(((seconds as u64) << 32) | fraction as u64)
    }

    /// True for [`OscTimeTag::IMMEDIATELY`].
    pub const fn is_immediate(self) -> bool {
        self.0 == 1
    }

    /// The time tag for a wall-clock time. Times before 1970 or after the NTP era ends
    /// (2036) wrap as NTP's 32-bit seconds do.
    pub fn from_system_time(time: SystemTime) -> Self {
        let since_unix = time.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
        let seconds = since_unix.as_secs().wrapping_add(NTP_UNIX_OFFSET) as u32;
        let fraction = ((u64::from(since_unix.subsec_nanos()) << 32) / 1_000_000_000) as u32;
        Self::from_parts(seconds, fraction)
    }

    /// The wall-clock time of this tag, assuming the current NTP era (1900–2036).
    /// `None` for [`OscTimeTag::IMMEDIATELY`] and for times before 1970.
    pub fn to_system_time(self) -> Option<SystemTime> {
        if self.is_immediate() {
            return None;
        }
        let seconds = u64::from(self.seconds()).checked_sub(NTP_UNIX_OFFSET)?;
        let nanos = (u64::from(self.fraction()) * 1_000_000_000) >> 32;
        UNIX_EPOCH.checked_add(Duration::new(seconds, nanos as u32))
    }

    /// The current wall-clock time as a time tag. Not for the audio thread (it reads the
    /// system clock).
    pub fn now() -> Self {
        Self::from_system_time(SystemTime::now())
    }
}

impl Default for OscTimeTag {
    fn default() -> Self {
        Self::IMMEDIATELY
    }
}

/// An OSC `r` argument: a 32-bit RGBA colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct OscColor {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// Alpha.
    pub a: u8,
}

/// An OSC `m` argument: a four-byte MIDI message (port id, status, data 1, data 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct OscMidi {
    /// Port id.
    pub port: u8,
    /// Status byte.
    pub status: u8,
    /// First data byte.
    pub data1: u8,
    /// Second data byte.
    pub data2: u8,
}

/// One argument of a decoded message, borrowing strings and blobs from the packet.
/// Decoding never allocates, so these can be read on the audio thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OscArgRef<'a> {
    /// `i`: 32-bit integer.
    Int(i32),
    /// `f`: 32-bit float.
    Float(f32),
    /// `s`: string.
    Str(&'a str),
    /// `b`: blob.
    Blob(&'a [u8]),
    /// `h`: 64-bit integer.
    Int64(i64),
    /// `d`: 64-bit float.
    Double(f64),
    /// `t`: time tag.
    TimeTag(OscTimeTag),
    /// `c`: a character (sent as a 32-bit code point).
    Char(char),
    /// `r`: RGBA colour.
    Color(OscColor),
    /// `m`: MIDI message.
    Midi(OscMidi),
    /// `T`: true (no data).
    True,
    /// `F`: false (no data).
    False,
    /// `N`: nil (no data).
    Nil,
    /// `I`: impulse, "infinitum" in OSC 1.0 (no data).
    Impulse,
}

impl<'a> OscArgRef<'a> {
    /// The argument's type tag character.
    pub const fn tag(&self) -> u8 {
        match self {
            Self::Int(_) => b'i',
            Self::Float(_) => b'f',
            Self::Str(_) => b's',
            Self::Blob(_) => b'b',
            Self::Int64(_) => b'h',
            Self::Double(_) => b'd',
            Self::TimeTag(_) => b't',
            Self::Char(_) => b'c',
            Self::Color(_) => b'r',
            Self::Midi(_) => b'm',
            Self::True => b'T',
            Self::False => b'F',
            Self::Nil => b'N',
            Self::Impulse => b'I',
        }
    }

    /// A number as `f32`: floats, doubles and integers (rounded to the nearest `f32`).
    pub fn as_f32(&self) -> Option<f32> {
        match *self {
            Self::Float(v) => Some(v),
            Self::Double(v) => Some(v as f32),
            Self::Int(v) => Some(v as f32),
            Self::Int64(v) => Some(v as f32),
            _ => None,
        }
    }

    /// A number as `f64`: floats, doubles and integers.
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::Float(v) => Some(f64::from(v)),
            Self::Double(v) => Some(v),
            Self::Int(v) => Some(f64::from(v)),
            Self::Int64(v) => Some(v as f64),
            _ => None,
        }
    }

    /// An integer as `i32` (`i`, or `h` when it fits).
    pub fn as_i32(&self) -> Option<i32> {
        match *self {
            Self::Int(v) => Some(v),
            Self::Int64(v) => i32::try_from(v).ok(),
            _ => None,
        }
    }

    /// An integer as `i64` (`i` or `h`).
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::Int(v) => Some(i64::from(v)),
            Self::Int64(v) => Some(v),
            _ => None,
        }
    }

    /// `T` or `F`, or an integer (non-zero is true), as many controllers send toggles.
    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Self::True => Some(true),
            Self::False => Some(false),
            Self::Int(v) => Some(v != 0),
            Self::Int64(v) => Some(v != 0),
            _ => None,
        }
    }

    /// A string argument.
    pub fn as_str(&self) -> Option<&'a str> {
        match *self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    /// A blob argument.
    pub fn as_blob(&self) -> Option<&'a [u8]> {
        match *self {
            Self::Blob(b) => Some(b),
            _ => None,
        }
    }

    /// An owned copy (allocates for strings and blobs).
    pub fn to_owned_arg(&self) -> OscArg {
        match *self {
            Self::Int(v) => OscArg::Int(v),
            Self::Float(v) => OscArg::Float(v),
            Self::Str(s) => OscArg::Str(s.to_string()),
            Self::Blob(b) => OscArg::Blob(b.to_vec()),
            Self::Int64(v) => OscArg::Int64(v),
            Self::Double(v) => OscArg::Double(v),
            Self::TimeTag(v) => OscArg::TimeTag(v),
            Self::Char(v) => OscArg::Char(v),
            Self::Color(v) => OscArg::Color(v),
            Self::Midi(v) => OscArg::Midi(v),
            Self::True => OscArg::True,
            Self::False => OscArg::False,
            Self::Nil => OscArg::Nil,
            Self::Impulse => OscArg::Impulse,
        }
    }
}

/// One argument of an owned message ([`crate::OscMessage`]).
#[derive(Debug, Clone, PartialEq)]
pub enum OscArg {
    /// `i`: 32-bit integer.
    Int(i32),
    /// `f`: 32-bit float.
    Float(f32),
    /// `s`: string.
    Str(String),
    /// `b`: blob.
    Blob(Vec<u8>),
    /// `h`: 64-bit integer.
    Int64(i64),
    /// `d`: 64-bit float.
    Double(f64),
    /// `t`: time tag.
    TimeTag(OscTimeTag),
    /// `c`: a character.
    Char(char),
    /// `r`: RGBA colour.
    Color(OscColor),
    /// `m`: MIDI message.
    Midi(OscMidi),
    /// `T`: true.
    True,
    /// `F`: false.
    False,
    /// `N`: nil.
    Nil,
    /// `I`: impulse.
    Impulse,
}

impl OscArg {
    /// A borrowed view, for encoding or for the `as_*` accessors.
    pub fn as_arg_ref(&self) -> OscArgRef<'_> {
        match self {
            Self::Int(v) => OscArgRef::Int(*v),
            Self::Float(v) => OscArgRef::Float(*v),
            Self::Str(s) => OscArgRef::Str(s),
            Self::Blob(b) => OscArgRef::Blob(b),
            Self::Int64(v) => OscArgRef::Int64(*v),
            Self::Double(v) => OscArgRef::Double(*v),
            Self::TimeTag(v) => OscArgRef::TimeTag(*v),
            Self::Char(v) => OscArgRef::Char(*v),
            Self::Color(v) => OscArgRef::Color(*v),
            Self::Midi(v) => OscArgRef::Midi(*v),
            Self::True => OscArgRef::True,
            Self::False => OscArgRef::False,
            Self::Nil => OscArgRef::Nil,
            Self::Impulse => OscArgRef::Impulse,
        }
    }
}

impl From<i32> for OscArg {
    fn from(v: i32) -> Self {
        Self::Int(v)
    }
}
impl From<f32> for OscArg {
    fn from(v: f32) -> Self {
        Self::Float(v)
    }
}
impl From<i64> for OscArg {
    fn from(v: i64) -> Self {
        Self::Int64(v)
    }
}
impl From<f64> for OscArg {
    fn from(v: f64) -> Self {
        Self::Double(v)
    }
}
impl From<bool> for OscArg {
    fn from(v: bool) -> Self {
        if v { Self::True } else { Self::False }
    }
}
impl From<&str> for OscArg {
    fn from(v: &str) -> Self {
        Self::Str(v.to_string())
    }
}
impl From<String> for OscArg {
    fn from(v: String) -> Self {
        Self::Str(v)
    }
}
impl From<Vec<u8>> for OscArg {
    fn from(v: Vec<u8>) -> Self {
        Self::Blob(v)
    }
}
impl From<OscTimeTag> for OscArg {
    fn from(v: OscTimeTag) -> Self {
        Self::TimeTag(v)
    }
}
impl From<OscColor> for OscArg {
    fn from(v: OscColor) -> Self {
        Self::Color(v)
    }
}
impl From<OscMidi> for OscArg {
    fn from(v: OscMidi) -> Self {
        Self::Midi(v)
    }
}
impl From<char> for OscArg {
    fn from(v: char) -> Self {
        Self::Char(v)
    }
}
