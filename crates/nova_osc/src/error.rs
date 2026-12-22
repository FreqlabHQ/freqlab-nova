use std::fmt;
use std::net::SocketAddr;

/// Why a packet couldn't be decoded or a message couldn't be encoded. Decoding never
/// panics: every malformed input comes back as one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OscError {
    /// The packet ends before the data it announces.
    Truncated,
    /// The packet's (or a bundle element's) size isn't a multiple of four bytes.
    NotAligned,
    /// The packet is empty.
    Empty,
    /// A message's address doesn't start with `/`, or a packet starts with neither `/`
    /// nor `#bundle`.
    BadAddress,
    /// A string runs to the end of the packet without its terminating NUL.
    UnterminatedString,
    /// A string isn't valid UTF-8.
    InvalidUtf8,
    /// The bytes after the address don't start with the `,` of a type tag string.
    MissingTypeTags,
    /// An argument type this crate doesn't decode (arrays `[`/`]` among them).
    UnknownTypeTag(u8),
    /// A blob's size is negative.
    BadBlobSize,
    /// A `c` argument isn't a Unicode scalar value.
    BadChar,
    /// A bundle element's size is zero, negative or larger than what's left.
    BadElementSize,
    /// Bundles nested deeper than [`crate::MAX_BUNDLE_DEPTH`].
    TooDeep,
    /// An address or string to encode contains a NUL byte, or an address doesn't start
    /// with `/`.
    InvalidString,
    /// The output buffer is too small for the encoded packet.
    BufferTooSmall,
    /// A packet would be larger than an OSC size field (or a UDP datagram) can hold.
    TooLarge,
    /// An [`crate::OscOutbox`] is full: its sender thread hasn't caught up.
    QueueFull,
}

impl fmt::Display for OscError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "OSC packet is truncated"),
            Self::NotAligned => write!(f, "OSC packet size is not a multiple of 4"),
            Self::Empty => write!(f, "OSC packet is empty"),
            Self::BadAddress => write!(f, "OSC address does not start with '/'"),
            Self::UnterminatedString => write!(f, "OSC string has no terminating NUL"),
            Self::InvalidUtf8 => write!(f, "OSC string is not valid UTF-8"),
            Self::MissingTypeTags => write!(f, "OSC type tag string does not start with ','"),
            Self::UnknownTypeTag(tag) => write!(f, "unsupported OSC type tag {:?}", *tag as char),
            Self::BadBlobSize => write!(f, "OSC blob size is negative"),
            Self::BadChar => write!(f, "OSC char argument is not a valid character"),
            Self::BadElementSize => write!(f, "OSC bundle element size is invalid"),
            Self::TooDeep => write!(f, "OSC bundles are nested too deeply"),
            Self::InvalidString => write!(f, "string contains NUL or address lacks '/'"),
            Self::BufferTooSmall => write!(f, "output buffer too small for the OSC packet"),
            Self::TooLarge => write!(f, "OSC packet too large"),
            Self::QueueFull => write!(f, "OSC outbox is full"),
        }
    }
}

impl std::error::Error for OscError {}

/// Why a socket operation failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum NetError {
    /// The socket call failed.
    Io(std::io::Error),
    /// The packet couldn't be encoded.
    Osc(OscError),
    /// [`crate::OscSender::connect`] was given a target that isn't a loopback address.
    /// Sending off this machine needs the local address chosen explicitly
    /// ([`crate::OscSender::connect_from`]).
    NotLoopback(SocketAddr),
    /// The receiver or sender thread couldn't be started.
    Thread(std::io::Error),
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "OSC socket error: {e}"),
            Self::Osc(e) => write!(f, "{e}"),
            Self::NotLoopback(addr) => write!(
                f,
                "{addr} is not a loopback address; choose the local address explicitly to send off this machine"
            ),
            Self::Thread(e) => write!(f, "could not start the OSC thread: {e}"),
        }
    }
}

impl std::error::Error for NetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) | Self::Thread(e) => Some(e),
            Self::Osc(e) => Some(e),
            Self::NotLoopback(_) => None,
        }
    }
}

impl From<std::io::Error> for NetError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<OscError> for NetError {
    fn from(e: OscError) -> Self {
        Self::Osc(e)
    }
}
