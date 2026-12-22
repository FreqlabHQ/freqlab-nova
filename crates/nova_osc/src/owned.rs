//! Owned messages, bundles and packets, for code that isn't on the audio thread.

use crate::decode::{BUNDLE_TAG, OscPacketRef};
use crate::encode::{Sink, SliceSink, write_message};
use crate::error::OscError;
use crate::types::{OscArg, OscArgRef, OscTimeTag};

/// An owned OSC message.
#[derive(Debug, Clone, PartialEq)]
pub struct OscMessage {
    /// The address pattern, starting with `/`.
    pub address: String,
    /// The arguments, in order.
    pub args: Vec<OscArg>,
}

impl OscMessage {
    /// A message with no arguments yet.
    pub fn new(address: impl Into<String>) -> Self {
        Self {
            address: address.into(),
            args: Vec::new(),
        }
    }

    /// Adds an argument (builder style).
    pub fn with(mut self, arg: impl Into<OscArg>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Encodes the message.
    ///
    /// # Errors
    ///
    /// [`OscError::InvalidString`] when the address doesn't start with `/` or a string
    /// holds a NUL, [`OscError::TooLarge`] when a blob is longer than an OSC size field
    /// can hold.
    pub fn encode(&self) -> Result<Vec<u8>, OscError> {
        let mut out = Vec::new();
        self.write(&mut out)?;
        Ok(out)
    }

    /// Encodes into `out`, returning the length.
    ///
    /// # Errors
    ///
    /// [`OscError::InvalidString`] when the address doesn't start with `/` or a string
    /// holds a NUL, [`OscError::TooLarge`] when a blob is longer than an OSC size field
    /// can hold, and [`OscError::BufferTooSmall`] when `out` is too short.
    pub fn encode_into(&self, out: &mut [u8]) -> Result<usize, OscError> {
        let mut sink = SliceSink::new(out);
        self.write(&mut sink)?;
        Ok(sink.position())
    }

    fn write(&self, sink: &mut impl Sink) -> Result<(), OscError> {
        // `write_message` takes one slice of borrowed views (this path allocates anyway).
        let args: Vec<OscArgRef<'_>> = self.args.iter().map(OscArg::as_arg_ref).collect();
        write_message(sink, &self.address, &args)
    }

    /// Decodes a packet that must be a single message.
    ///
    /// # Errors
    ///
    /// As for [`OscMessageRef::parse`](crate::OscMessageRef::parse); a bundle is refused
    /// with [`OscError::BadAddress`].
    pub fn decode(raw: &[u8]) -> Result<Self, OscError> {
        crate::OscMessageRef::parse(raw).map(|m| m.to_owned_message())
    }
}

/// An owned OSC bundle.
#[derive(Debug, Clone, PartialEq)]
pub struct OscBundle {
    /// When the contents should take effect.
    pub time: OscTimeTag,
    /// Messages and nested bundles, in order.
    pub elements: Vec<OscPacket>,
}

impl OscBundle {
    /// An empty bundle.
    pub fn new(time: OscTimeTag) -> Self {
        Self {
            time,
            elements: Vec::new(),
        }
    }

    /// Adds an element (builder style).
    pub fn with(mut self, element: impl Into<OscPacket>) -> Self {
        self.elements.push(element.into());
        self
    }

    fn write(&self, sink: &mut impl Sink, depth: usize) -> Result<(), OscError> {
        if depth >= crate::MAX_BUNDLE_DEPTH {
            return Err(OscError::TooDeep);
        }
        sink.put(BUNDLE_TAG)?;
        sink.put(&self.time.0.to_be_bytes())?;
        for element in &self.elements {
            let size_at = sink.position();
            sink.put(&[0; 4])?;
            element.write(sink, depth + 1)?;
            let size = sink.position() - size_at - 4;
            let size = i32::try_from(size).map_err(|_| OscError::TooLarge)?;
            sink.patch_u32(size_at, size as u32);
        }
        Ok(())
    }
}

/// An owned packet: a message or a bundle.
#[derive(Debug, Clone, PartialEq)]
pub enum OscPacket {
    /// A single message.
    Message(OscMessage),
    /// A bundle.
    Bundle(OscBundle),
}

impl OscPacket {
    /// Decodes and validates a packet.
    ///
    /// # Errors
    ///
    /// As for [`OscPacketRef::parse`].
    pub fn decode(raw: &[u8]) -> Result<Self, OscError> {
        OscPacketRef::parse(raw).map(|p| Self::from_ref(&p))
    }

    fn from_ref(packet: &OscPacketRef<'_>) -> Self {
        match packet {
            OscPacketRef::Message(m) => Self::Message(m.to_owned_message()),
            OscPacketRef::Bundle(b) => Self::Bundle(OscBundle {
                time: b.time(),
                elements: b.elements().map(|e| Self::from_ref(&e)).collect(),
            }),
        }
    }

    /// Encodes the packet.
    ///
    /// # Errors
    ///
    /// - [`OscError::InvalidString`] when an address doesn't start with `/` or a string
    ///   holds a NUL.
    /// - [`OscError::TooLarge`] when a blob or a bundle element is longer than an OSC size
    ///   field can hold.
    /// - [`OscError::TooDeep`] for bundles nested [`MAX_BUNDLE_DEPTH`](crate::MAX_BUNDLE_DEPTH)
    ///   deep or more.
    pub fn encode(&self) -> Result<Vec<u8>, OscError> {
        let mut out = Vec::new();
        self.write(&mut out, 0)?;
        Ok(out)
    }

    /// Encodes into `out`, returning the length.
    ///
    /// # Errors
    ///
    /// - [`OscError::InvalidString`] when an address doesn't start with `/` or a string
    ///   holds a NUL.
    /// - [`OscError::TooLarge`] when a blob or a bundle element is longer than an OSC size
    ///   field can hold.
    /// - [`OscError::TooDeep`] for bundles nested [`MAX_BUNDLE_DEPTH`](crate::MAX_BUNDLE_DEPTH)
    ///   deep or more.
    /// - [`OscError::BufferTooSmall`] when `out` is too short.
    pub fn encode_into(&self, out: &mut [u8]) -> Result<usize, OscError> {
        let mut sink = SliceSink::new(out);
        self.write(&mut sink, 0)?;
        Ok(sink.position())
    }

    fn write(&self, sink: &mut impl Sink, depth: usize) -> Result<(), OscError> {
        match self {
            Self::Message(m) => m.write(sink),
            Self::Bundle(b) => b.write(sink, depth),
        }
    }
}

impl From<OscMessage> for OscPacket {
    fn from(m: OscMessage) -> Self {
        Self::Message(m)
    }
}

impl From<OscBundle> for OscPacket {
    fn from(b: OscBundle) -> Self {
        Self::Bundle(b)
    }
}
