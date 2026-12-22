//! Encoding: into a caller's buffer without allocating ([`encode_message`],
//! [`BundleWriter`]), or into a `Vec` through the owned types.

use crate::decode::{BUNDLE_TAG, pad4};
use crate::error::OscError;
use crate::types::{OscArgRef, OscTimeTag};

/// Where encoded bytes go: a growable `Vec` or a fixed slice.
pub(crate) trait Sink {
    fn put(&mut self, bytes: &[u8]) -> Result<(), OscError>;
    fn position(&self) -> usize;
    fn patch_u32(&mut self, at: usize, value: u32);
}

impl Sink for Vec<u8> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), OscError> {
        self.extend_from_slice(bytes);
        Ok(())
    }
    fn position(&self) -> usize {
        self.len()
    }
    fn patch_u32(&mut self, at: usize, value: u32) {
        self[at..at + 4].copy_from_slice(&value.to_be_bytes());
    }
}

pub(crate) struct SliceSink<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> SliceSink<'a> {
    pub(crate) fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }
}

impl Sink for SliceSink<'_> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), OscError> {
        let end = self.pos + bytes.len();
        let dest = self
            .buf
            .get_mut(self.pos..end)
            .ok_or(OscError::BufferTooSmall)?;
        dest.copy_from_slice(bytes);
        self.pos = end;
        Ok(())
    }
    fn position(&self) -> usize {
        self.pos
    }
    fn patch_u32(&mut self, at: usize, value: u32) {
        self.buf[at..at + 4].copy_from_slice(&value.to_be_bytes());
    }
}

const ZEROS: [u8; 4] = [0; 4];

fn put_padded(sink: &mut impl Sink, bytes: &[u8], terminated: bool) -> Result<(), OscError> {
    sink.put(bytes)?;
    let len = bytes.len() + usize::from(terminated);
    let padding = pad4(len) - bytes.len();
    sink.put(&ZEROS[..padding])
}

fn put_string(sink: &mut impl Sink, s: &str) -> Result<(), OscError> {
    if s.as_bytes().contains(&0) {
        return Err(OscError::InvalidString);
    }
    put_padded(sink, s.as_bytes(), true)
}

pub(crate) fn write_message(
    sink: &mut impl Sink,
    address: &str,
    args: &[OscArgRef<'_>],
) -> Result<(), OscError> {
    if !address.starts_with('/') {
        return Err(OscError::InvalidString);
    }
    put_string(sink, address)?;
    // The type tag string: ',' then one tag per argument, NUL-terminated and padded.
    sink.put(b",")?;
    for arg in args {
        sink.put(&[arg.tag()])?;
    }
    let tag_len = 1 + args.len();
    sink.put(&ZEROS[..pad4(tag_len + 1) - tag_len])?;
    for arg in args {
        match *arg {
            OscArgRef::Int(v) => sink.put(&v.to_be_bytes())?,
            OscArgRef::Float(v) => sink.put(&v.to_bits().to_be_bytes())?,
            OscArgRef::Str(s) => put_string(sink, s)?,
            OscArgRef::Blob(b) => {
                let size = i32::try_from(b.len()).map_err(|_| OscError::TooLarge)?;
                sink.put(&size.to_be_bytes())?;
                put_padded(sink, b, false)?;
            }
            OscArgRef::Int64(v) => sink.put(&v.to_be_bytes())?,
            OscArgRef::Double(v) => sink.put(&v.to_bits().to_be_bytes())?,
            OscArgRef::TimeTag(t) => sink.put(&t.0.to_be_bytes())?,
            OscArgRef::Char(c) => sink.put(&u32::from(c).to_be_bytes())?,
            OscArgRef::Color(c) => sink.put(&[c.r, c.g, c.b, c.a])?,
            OscArgRef::Midi(m) => sink.put(&[m.port, m.status, m.data1, m.data2])?,
            OscArgRef::True | OscArgRef::False | OscArgRef::Nil | OscArgRef::Impulse => {}
        }
    }
    Ok(())
}

/// Encodes one message into `out` and returns its length. Never allocates, so the audio
/// thread can build messages (for an [`crate::OscOutbox`], or its own transport).
///
/// # Errors
///
/// - [`OscError::InvalidString`] when the address doesn't start with `/` or a string holds
///   a NUL.
/// - [`OscError::TooLarge`] when a blob is longer than an OSC size field can hold.
/// - [`OscError::BufferTooSmall`] when `out` is too short.
pub fn encode_message(
    address: &str,
    args: &[OscArgRef<'_>],
    out: &mut [u8],
) -> Result<usize, OscError> {
    let mut sink = SliceSink::new(out);
    write_message(&mut sink, address, args)?;
    Ok(sink.pos)
}

/// The encoded size of a message, without encoding it.
pub fn encoded_message_len(address: &str, args: &[OscArgRef<'_>]) -> usize {
    let mut len = pad4(address.len() + 1) + pad4(args.len() + 2);
    for arg in args {
        len += match arg {
            OscArgRef::Int(_)
            | OscArgRef::Float(_)
            | OscArgRef::Char(_)
            | OscArgRef::Color(_)
            | OscArgRef::Midi(_) => 4,
            OscArgRef::Int64(_) | OscArgRef::Double(_) | OscArgRef::TimeTag(_) => 8,
            OscArgRef::Str(s) => pad4(s.len() + 1),
            OscArgRef::Blob(b) => 4 + pad4(b.len()),
            OscArgRef::True | OscArgRef::False | OscArgRef::Nil | OscArgRef::Impulse => 0,
        };
    }
    len
}

/// Builds a bundle in a caller's buffer without allocating: add messages (and nested
/// bundles) one at a time, then [`BundleWriter::finish`].
pub struct BundleWriter<'a> {
    sink: SliceSink<'a>,
    /// Offsets of the size fields of the nested bundles still open (the outermost bundle
    /// has no size field).
    open: [usize; crate::decode::MAX_BUNDLE_DEPTH],
    depth: usize,
    error: Option<OscError>,
}

impl std::fmt::Debug for BundleWriter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BundleWriter")
            .field("written", &self.sink.position())
            .field("capacity", &self.sink.buf.len())
            .field("depth", &self.depth)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<'a> BundleWriter<'a> {
    /// Starts a bundle with time tag `time` in `out`.
    pub fn new(out: &'a mut [u8], time: OscTimeTag) -> Self {
        let mut writer = Self {
            sink: SliceSink::new(out),
            open: [0; crate::decode::MAX_BUNDLE_DEPTH],
            depth: 0,
            error: None,
        };
        let header = writer
            .sink
            .put(BUNDLE_TAG)
            .and_then(|()| writer.sink.put(&time.0.to_be_bytes()));
        if let Err(e) = header {
            writer.error = Some(e);
        }
        writer
    }

    /// Adds a message to the innermost open bundle.
    pub fn message(&mut self, address: &str, args: &[OscArgRef<'_>]) -> &mut Self {
        if self.error.is_none() {
            let size_at = self.sink.position();
            let result = self.sink.put(&ZEROS).and_then(|()| {
                write_message(&mut self.sink, address, args)?;
                let size = self.sink.position() - size_at - 4;
                self.sink.patch_u32(size_at, size as u32);
                Ok(())
            });
            if let Err(e) = result {
                self.error = Some(e);
            }
        }
        self
    }

    /// Opens a nested bundle; messages go into it until [`BundleWriter::end_bundle`].
    pub fn begin_bundle(&mut self, time: OscTimeTag) -> &mut Self {
        if self.error.is_none() {
            if self.depth + 1 >= crate::decode::MAX_BUNDLE_DEPTH {
                self.error = Some(OscError::TooDeep);
                return self;
            }
            let size_at = self.sink.position();
            let result = self
                .sink
                .put(&ZEROS)
                .and_then(|()| self.sink.put(BUNDLE_TAG))
                .and_then(|()| self.sink.put(&time.0.to_be_bytes()));
            match result {
                Ok(()) => {
                    self.open[self.depth] = size_at;
                    self.depth += 1;
                }
                Err(e) => self.error = Some(e),
            }
        }
        self
    }

    /// Closes the innermost nested bundle.
    pub fn end_bundle(&mut self) -> &mut Self {
        if self.error.is_none() && self.depth > 0 {
            self.depth -= 1;
            let size_at = self.open[self.depth];
            let size = self.sink.position() - size_at - 4;
            self.sink.patch_u32(size_at, size as u32);
        }
        self
    }

    /// Closes any open nested bundles and returns the packet's length, or the first error.
    ///
    /// # Errors
    ///
    /// The first error any call on the writer met:
    ///
    /// - [`OscError::BufferTooSmall`] when the buffer ran out.
    /// - [`OscError::TooDeep`] when bundles were nested [`MAX_BUNDLE_DEPTH`] deep.
    /// - [`OscError::InvalidString`] or [`OscError::TooLarge`] for a message that
    ///   [`encode_message`] would refuse.
    ///
    /// [`MAX_BUNDLE_DEPTH`]: crate::MAX_BUNDLE_DEPTH
    pub fn finish(mut self) -> Result<usize, OscError> {
        while self.depth > 0 && self.error.is_none() {
            self.end_bundle();
        }
        match self.error {
            Some(e) => Err(e),
            None => Ok(self.sink.position()),
        }
    }
}
