//! Decoding without allocating: [`OscPacketRef`], [`OscMessageRef`] and [`OscBundleRef`]
//! borrow from the packet bytes. Parsing validates the whole packet up front, so the
//! iterators afterwards can't fail.

use crate::error::OscError;
use crate::types::{OscArgRef, OscColor, OscMidi, OscTimeTag};

/// How deeply bundles may nest inside one packet. Deeper packets are refused
/// ([`OscError::TooDeep`]), which bounds the recursion a hostile packet can cause.
pub const MAX_BUNDLE_DEPTH: usize = 16;

pub(crate) const BUNDLE_TAG: &[u8; 8] = b"#bundle\0";

pub(crate) const fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

#[derive(Debug)]
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn at_end(&self) -> bool {
        self.pos >= self.data.len()
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], OscError> {
        let end = self.pos.checked_add(n).ok_or(OscError::Truncated)?;
        let bytes = self.data.get(self.pos..end).ok_or(OscError::Truncated)?;
        self.pos = end;
        Ok(bytes)
    }

    fn u32(&mut self) -> Result<u32, OscError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, OscError> {
        let b = self.take(8)?;
        let mut a = [0; 8];
        a.copy_from_slice(b);
        Ok(u64::from_be_bytes(a))
    }

    /// A NUL-terminated, 4-byte padded string, as raw bytes without the NUL.
    fn string_bytes(&mut self) -> Result<&'a [u8], OscError> {
        let rest = self.data.get(self.pos..).ok_or(OscError::Truncated)?;
        let nul = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or(OscError::UnterminatedString)?;
        let bytes = &rest[..nul];
        let padded = pad4(nul + 1);
        if padded > rest.len() {
            return Err(OscError::Truncated);
        }
        self.pos += padded;
        Ok(bytes)
    }

    fn string(&mut self) -> Result<&'a str, OscError> {
        std::str::from_utf8(self.string_bytes()?).map_err(|_| OscError::InvalidUtf8)
    }

    fn arg(&mut self, tag: u8) -> Result<OscArgRef<'a>, OscError> {
        Ok(match tag {
            b'i' => OscArgRef::Int(self.u32()? as i32),
            b'f' => OscArgRef::Float(f32::from_bits(self.u32()?)),
            b's' => OscArgRef::Str(self.string()?),
            b'b' => {
                let size = self.u32()? as i32;
                let size = usize::try_from(size).map_err(|_| OscError::BadBlobSize)?;
                let bytes = self.take(size)?;
                self.take(pad4(size) - size)?;
                OscArgRef::Blob(bytes)
            }
            b'h' => OscArgRef::Int64(self.u64()? as i64),
            b'd' => OscArgRef::Double(f64::from_bits(self.u64()?)),
            b't' => OscArgRef::TimeTag(OscTimeTag(self.u64()?)),
            b'c' => OscArgRef::Char(char::from_u32(self.u32()?).ok_or(OscError::BadChar)?),
            b'r' => {
                let b = self.take(4)?;
                OscArgRef::Color(OscColor {
                    r: b[0],
                    g: b[1],
                    b: b[2],
                    a: b[3],
                })
            }
            b'm' => {
                let b = self.take(4)?;
                OscArgRef::Midi(OscMidi {
                    port: b[0],
                    status: b[1],
                    data1: b[2],
                    data2: b[3],
                })
            }
            b'T' => OscArgRef::True,
            b'F' => OscArgRef::False,
            b'N' => OscArgRef::Nil,
            b'I' => OscArgRef::Impulse,
            other => return Err(OscError::UnknownTypeTag(other)),
        })
    }
}

fn check_packet(raw: &[u8]) -> Result<(), OscError> {
    if raw.is_empty() {
        return Err(OscError::Empty);
    }
    if !raw.len().is_multiple_of(4) {
        return Err(OscError::NotAligned);
    }
    Ok(())
}

/// A decoded packet: a message or a bundle.
#[derive(Debug, Clone, Copy)]
pub enum OscPacketRef<'a> {
    /// A single message.
    Message(OscMessageRef<'a>),
    /// A bundle of messages and bundles.
    Bundle(OscBundleRef<'a>),
}

impl<'a> OscPacketRef<'a> {
    /// Decodes and validates a whole packet (a UDP datagram's payload). Never allocates
    /// and never panics.
    ///
    /// # Errors
    ///
    /// - [`OscError::Empty`] or [`OscError::NotAligned`] for an empty packet or one whose
    ///   size isn't a multiple of four.
    /// - [`OscError::BadAddress`] when it starts with neither `/` nor `#bundle`.
    /// - Any of [`OscMessageRef::parse`]'s or [`OscBundleRef::parse`]'s errors.
    pub fn parse(raw: &'a [u8]) -> Result<Self, OscError> {
        Self::parse_at_depth(raw, 0)
    }

    fn parse_at_depth(raw: &'a [u8], depth: usize) -> Result<Self, OscError> {
        check_packet(raw)?;
        match raw[0] {
            b'/' => OscMessageRef::parse(raw).map(Self::Message),
            b'#' => OscBundleRef::parse_at_depth(raw, depth).map(Self::Bundle),
            _ => Err(OscError::BadAddress),
        }
    }

    /// Calls `f` with every message in the packet, in order, each with the time tag of
    /// the innermost bundle holding it ([`OscTimeTag::IMMEDIATELY`] for a bare message).
    pub fn for_each_message(&self, f: &mut impl FnMut(OscTimeTag, OscMessageRef<'a>)) {
        match self {
            Self::Message(message) => f(OscTimeTag::IMMEDIATELY, *message),
            Self::Bundle(bundle) => bundle.for_each_message(f),
        }
    }

    /// The packet's raw bytes.
    pub fn raw(&self) -> &'a [u8] {
        match self {
            Self::Message(m) => m.raw,
            Self::Bundle(b) => b.raw,
        }
    }
}

/// A decoded message, borrowing from the packet.
#[derive(Debug, Clone, Copy)]
pub struct OscMessageRef<'a> {
    raw: &'a [u8],
    address: &'a str,
    /// The type tags without the leading `,`.
    tags: &'a [u8],
    /// The argument data after the type tag string.
    data: &'a [u8],
}

impl<'a> OscMessageRef<'a> {
    /// Decodes and validates one message (every argument is checked here, so
    /// [`OscMessageRef::args`] can't fail later). A message with no type tag string at
    /// all, as very old senders write, has no arguments.
    ///
    /// # Errors
    ///
    /// - [`OscError::Empty`] or [`OscError::NotAligned`] for an empty packet or one whose
    ///   size isn't a multiple of four.
    /// - [`OscError::BadAddress`] when the address doesn't start with `/`.
    /// - [`OscError::MissingTypeTags`] when the type tag string doesn't start with `,`.
    /// - [`OscError::UnknownTypeTag`] for an argument type this crate doesn't decode.
    /// - [`OscError::Truncated`], [`OscError::UnterminatedString`],
    ///   [`OscError::InvalidUtf8`], [`OscError::BadBlobSize`] or [`OscError::BadChar`]
    ///   for an address or argument that's cut short or malformed.
    pub fn parse(raw: &'a [u8]) -> Result<Self, OscError> {
        check_packet(raw)?;
        let mut reader = Reader::new(raw);
        let address = reader.string()?;
        if !address.starts_with('/') {
            return Err(OscError::BadAddress);
        }
        if reader.at_end() {
            return Ok(Self {
                raw,
                address,
                tags: &[],
                data: &[],
            });
        }
        let tag_string = reader.string_bytes()?;
        let Some((b',', tags)) = tag_string.split_first() else {
            return Err(OscError::MissingTypeTags);
        };
        let data = &raw[reader.pos..];
        let mut args = Reader::new(data);
        for &tag in tags {
            args.arg(tag)?;
        }
        Ok(Self {
            raw,
            address,
            tags,
            data,
        })
    }

    /// The address pattern, e.g. `/synth/filter/cutoff`.
    pub fn address(&self) -> &'a str {
        self.address
    }

    /// The type tags without the leading `,` (e.g. `"ifs"`).
    pub fn type_tags(&self) -> &'a str {
        // `parse` accepted each tag as one of the known type letters, all ASCII, so
        // the fallback is never taken.
        std::str::from_utf8(self.tags).unwrap_or("")
    }

    /// The number of arguments.
    pub fn len(&self) -> usize {
        self.tags.len()
    }

    /// True when the message has no arguments.
    pub fn is_empty(&self) -> bool {
        self.tags.is_empty()
    }

    /// The arguments, in order. Never allocates.
    pub fn args(&self) -> OscArgs<'a> {
        OscArgs {
            tags: self.tags,
            reader: Reader::new(self.data),
        }
    }

    /// The argument at `index`.
    pub fn arg(&self, index: usize) -> Option<OscArgRef<'a>> {
        self.args().nth(index)
    }

    /// The whole encoded message.
    pub fn raw(&self) -> &'a [u8] {
        self.raw
    }

    /// Whether this message's address pattern (with OSC wildcards) matches the concrete
    /// `address` (see [`crate::pattern::matches`]).
    pub fn matches(&self, address: &str) -> bool {
        crate::pattern::matches(self.address, address)
    }

    /// An owned copy.
    pub fn to_owned_message(&self) -> crate::OscMessage {
        crate::OscMessage {
            address: self.address.to_string(),
            args: self.args().map(|arg| arg.to_owned_arg()).collect(),
        }
    }
}

/// The arguments of an [`OscMessageRef`].
#[derive(Debug)]
pub struct OscArgs<'a> {
    tags: &'a [u8],
    reader: Reader<'a>,
}

impl<'a> Iterator for OscArgs<'a> {
    type Item = OscArgRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let (&tag, rest) = self.tags.split_first()?;
        self.tags = rest;
        // Validated by `OscMessageRef::parse`, so this can't fail; stop if it does.
        match self.reader.arg(tag) {
            Ok(arg) => Some(arg),
            Err(_) => {
                self.tags = &[];
                None
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.tags.len()))
    }
}

/// A decoded bundle, borrowing from the packet.
#[derive(Debug, Clone, Copy)]
pub struct OscBundleRef<'a> {
    raw: &'a [u8],
    time: OscTimeTag,
    elements: &'a [u8],
    depth: usize,
}

impl<'a> OscBundleRef<'a> {
    /// Decodes and validates a bundle and everything nested in it.
    ///
    /// # Errors
    ///
    /// - [`OscError::Empty`] or [`OscError::NotAligned`] for an empty packet or one whose
    ///   size isn't a multiple of four.
    /// - [`OscError::BadAddress`] when it doesn't start with `#bundle`.
    /// - [`OscError::TooDeep`] for bundles nested [`MAX_BUNDLE_DEPTH`] deep or more.
    /// - [`OscError::BadElementSize`] or [`OscError::NotAligned`] for a bundle element whose
    ///   size is zero, negative, past the end or not a multiple of four.
    /// - [`OscError::Truncated`] when the time tag is cut short.
    /// - Any of [`OscMessageRef::parse`]'s errors for a message inside.
    pub fn parse(raw: &'a [u8]) -> Result<Self, OscError> {
        Self::parse_at_depth(raw, 0)
    }

    fn parse_at_depth(raw: &'a [u8], depth: usize) -> Result<Self, OscError> {
        let bundle = Self::header(raw, depth)?;
        let mut walker = ElementWalker::new(bundle.elements);
        while let Some(element) = walker.next_raw()? {
            OscPacketRef::parse_at_depth(element, depth + 1)?;
        }
        Ok(bundle)
    }

    /// The bundle's tag and time tag, without its elements: for a bundle inside one that
    /// was parsed, whose elements were validated with it.
    fn header(raw: &'a [u8], depth: usize) -> Result<Self, OscError> {
        check_packet(raw)?;
        if depth >= MAX_BUNDLE_DEPTH {
            return Err(OscError::TooDeep);
        }
        let mut reader = Reader::new(raw);
        if reader.take(8).map_err(|_| OscError::BadAddress)? != BUNDLE_TAG {
            return Err(OscError::BadAddress);
        }
        let time = OscTimeTag(reader.u64()?);
        Ok(Self {
            raw,
            time,
            elements: &raw[reader.pos..],
            depth,
        })
    }

    /// When the bundle's messages should take effect.
    pub fn time(&self) -> OscTimeTag {
        self.time
    }

    /// The bundle's elements (messages and bundles), in order.
    pub fn elements(&self) -> OscElements<'a> {
        OscElements {
            walker: ElementWalker::new(self.elements),
            depth: self.depth + 1,
        }
    }

    /// The whole encoded bundle.
    pub fn raw(&self) -> &'a [u8] {
        self.raw
    }

    fn for_each_message(&self, f: &mut impl FnMut(OscTimeTag, OscMessageRef<'a>)) {
        for element in self.elements() {
            match element {
                OscPacketRef::Message(message) => f(self.time, message),
                OscPacketRef::Bundle(bundle) => bundle.for_each_message(f),
            }
        }
    }
}

#[derive(Debug)]
struct ElementWalker<'a> {
    reader: Reader<'a>,
}

impl<'a> ElementWalker<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            reader: Reader::new(data),
        }
    }

    fn next_raw(&mut self) -> Result<Option<&'a [u8]>, OscError> {
        if self.reader.at_end() {
            return Ok(None);
        }
        let size = self.reader.u32()? as i32;
        let size = usize::try_from(size).map_err(|_| OscError::BadElementSize)?;
        if size == 0 {
            return Err(OscError::BadElementSize);
        }
        if size % 4 != 0 {
            return Err(OscError::NotAligned);
        }
        self.reader
            .take(size)
            .map(Some)
            .map_err(|_| OscError::BadElementSize)
    }
}

/// The elements of an [`OscBundleRef`].
#[derive(Debug)]
pub struct OscElements<'a> {
    walker: ElementWalker<'a>,
    depth: usize,
}

impl<'a> Iterator for OscElements<'a> {
    type Item = OscPacketRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        // Validated by `OscBundleRef::parse`, nested bundles included, so a bundle's
        // elements aren't walked again; errors can't happen and end the iteration.
        let raw = self.walker.next_raw().ok()??;
        if raw[0] == b'#' {
            OscBundleRef::header(raw, self.depth)
                .map(OscPacketRef::Bundle)
                .ok()
        } else {
            OscMessageRef::parse(raw).map(OscPacketRef::Message).ok()
        }
    }
}
