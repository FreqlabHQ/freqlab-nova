//! Property data in chunks: splitting what is sent to fit the receiver's largest SysEx
//! message, and checking that what arrives comes in order.

use super::{Header, MAX_U14, Message, Property, encode};

/// The least property data put in each chunk, however small the receiver says it is.
const MIN_CHUNK_DATA: usize = 64;

/// Sends `data` as property messages of one kind (`message` wraps each chunk:
/// `Message::PropertySet`, say), split so each fits `max_sysex`; `json_header` rides on
/// the first chunk. False, with nothing written, when the data would need more than 16383
/// chunks or the header is too long to leave room for data beside it.
pub(super) fn send_chunked<'a>(
    header: Header,
    request_id: u8,
    message: impl Fn(Property<'a>) -> Message<'a>,
    json_header: &'a [u8],
    data: &'a [u8],
    max_sysex: u32,
    out: &mut Vec<u8>,
) -> bool {
    // Per message: 15 bytes from F0 through the two MUIDs, the request ID (1), header
    // length (2), the header, chunk count, chunk number and data length (6), and F7 (1).
    let overhead = 15 + 1 + 2 + json_header.len() + 6 + 1;
    let smallest = overhead + MIN_CHUNK_DATA;
    if smallest > MAX_U14 {
        return false;
    }
    let per_chunk = (max_sysex as usize).clamp(smallest, MAX_U14) - overhead;
    let chunks = data.len().div_ceil(per_chunk).max(1);
    // The chunk count and the chunk number are 14-bit fields too.
    if chunks > MAX_U14 {
        return false;
    }
    let start_len = out.len();
    for (index, chunk) in data
        .chunks(per_chunk)
        .chain(data.is_empty().then_some(&[][..]))
        .enumerate()
    {
        let sent = encode(
            header,
            &message(Property {
                request_id,
                header: if index == 0 { json_header } else { &[] },
                chunks: chunks as u16,
                chunk: index as u16 + 1,
                data: chunk,
            }),
            out,
        );
        if sent.is_err() {
            out.truncate(start_len);
            return false;
        }
    }
    true
}

/// Where an arriving chunk falls in the transfer it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Arrival {
    /// The first chunk: a transfer begins (anything unfinished before it is replaced).
    First,
    /// The chunk after the last one seen.
    Next,
    /// Not the chunk that was due: one was lost, repeated or reordered, so the data can't
    /// be put together and the transfer is over.
    OutOfSequence,
}

/// The order of the chunks of one property transfer being received.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ChunkSequence {
    /// The chunk number due next; 0 while no transfer is open.
    due: u16,
}

impl ChunkSequence {
    /// Places `property` in the transfer. Chunk numbers start at 1; a 0 (from a sender
    /// that doesn't number a message it sends whole) opens a transfer too.
    pub(super) fn accept(&mut self, property: &Property<'_>) -> Arrival {
        let arrival = if property.chunk <= 1 {
            Arrival::First
        } else if property.chunk == self.due {
            Arrival::Next
        } else {
            self.due = 0;
            return Arrival::OutOfSequence;
        };
        self.due = property.chunk.max(1) + 1;
        arrival
    }
}

/// Whether `property` is the last chunk of its transfer. A chunk count of 0 means the
/// sender doesn't know the count yet; its last chunk then carries the real one.
pub(super) fn is_last(property: &Property<'_>) -> bool {
    let unnumbered = property.chunks == 0 && property.chunk == 0;
    unnumbered || (property.chunks != 0 && property.chunk >= property.chunks)
}
