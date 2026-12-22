//! Binary messages between the editor and the DSP: a tag, a request ID and any bytes up to
//! [`MAX_PAYLOAD_BYTES`], a whole message at a time, through a [`FrameRing`]. Fixed
//! capacity: pushes that don't fit are refused, never allocated, so both ends are
//! real-time safe. The ring is allocated when the editor first needs it
//! ([`ByteQueue::ensure`], on the main thread), so a plugin whose editor never opens
//! doesn't carry it; until then pushes are refused.

use nova_sync::FrameRing;

/// Most bytes one binary message may carry (each way).
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
/// Messages that can wait in one queue at once.
const QUEUED_MESSAGES: usize = 256;

/// A message's header: its tag, its request ID (0: not a request or reply) and length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Header {
    pub(crate) tag: u32,
    pub(crate) id: u32,
    pub(crate) len: u32,
}

/// One producer, one consumer.
pub(crate) struct ByteQueue {
    capacity: usize,
    ring: std::sync::OnceLock<FrameRing<(u32, u32)>>,
}

impl ByteQueue {
    /// A queue that will hold up to `bytes` bytes of messages once
    /// [`ensure`](Self::ensure)d.
    pub(crate) fn new(bytes: usize) -> Self {
        Self {
            capacity: bytes.max(MAX_PAYLOAD_BYTES),
            ring: std::sync::OnceLock::new(),
        }
    }

    /// A queue allocated now.
    pub(crate) fn allocated(bytes: usize) -> Self {
        let queue = Self::new(bytes);
        queue.ensure();
        queue
    }

    /// `[main-thread]` Allocates the ring if it isn't yet. Allocates, so never on the
    /// audio thread.
    pub(crate) fn ensure(&self) {
        self.ring
            .get_or_init(|| FrameRing::new(QUEUED_MESSAGES, self.capacity));
    }

    /// Queues one message whole, or not at all (false: no room, or longer than
    /// [`MAX_PAYLOAD_BYTES`]). Empty messages are fine. Producer side; real-time safe.
    pub(crate) fn push(&self, tag: u32, id: u32, data: &[u8]) -> bool {
        data.len() <= MAX_PAYLOAD_BYTES
            && self
                .ring
                .get()
                .is_some_and(|ring| ring.push((tag, id), data))
    }

    /// Replaces `out`'s contents with the next message and returns its header, or `None`
    /// when nothing is queued. A message longer than `out`'s capacity is skipped (its
    /// header comes back with `out` empty and `len` set): the consumer never grows `out`,
    /// so give it [`MAX_PAYLOAD_BYTES`] of capacity. Consumer side; real-time safe.
    pub(crate) fn pop_into(&self, out: &mut Vec<u8>) -> Option<Header> {
        out.clear();
        let frame = self.ring.get()?.pop_into(out)?;
        let (tag, id) = frame.header;
        Some(Header {
            tag,
            id,
            len: frame.len as u32,
        })
    }

    /// Drops everything queued. Consumer side.
    #[cfg(test)]
    pub(crate) fn clear(&self) {
        if let Some(ring) = self.ring.get() {
            ring.clear();
        }
    }
}

/// Where the DSP answers a request from the editor (`client.request(name, bytes)`), in
/// [`Dsp::message_bytes`](crate::Dsp::message_bytes). The editor's promise resolves with
/// what was written (empty if nothing was). Writes past [`MAX_PAYLOAD_BYTES`] are refused;
/// the buffer is preallocated, so writing never allocates.
pub struct Reply<'a> {
    pub(crate) buffer: &'a mut Vec<u8>,
    pub(crate) request: bool,
}

impl std::fmt::Debug for Reply<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reply")
            .field("len", &self.buffer.len())
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

impl Reply<'_> {
    /// True when the editor is waiting for an answer: the message came from
    /// `client.request`, not `client.sendBytes`. Writes are dropped otherwise.
    pub fn is_request(&self) -> bool {
        self.request
    }

    /// Appends `data` to the answer. Returns false (writing nothing) when this isn't a
    /// request or the answer would exceed [`MAX_PAYLOAD_BYTES`].
    pub fn write(&mut self, data: &[u8]) -> bool {
        if !self.request || self.buffer.len() + data.len() > MAX_PAYLOAD_BYTES {
            return false;
        }
        self.buffer.extend_from_slice(data);
        true
    }

    /// Appends `values` as little-endian `f32`s (read them with a `Float32Array` or
    /// `DataView.getFloat32(.., true)` in the editor).
    pub fn write_f32s(&mut self, values: &[f32]) -> bool {
        if !self.request || self.buffer.len() + values.len() * 4 > MAX_PAYLOAD_BYTES {
            return false;
        }
        for value in values {
            self.buffer.extend_from_slice(&value.to_le_bytes());
        }
        true
    }

    /// Bytes written so far.
    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    /// Nothing written yet.
    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    /// Discards what was written.
    pub fn clear(&mut self) {
        self.buffer.clear();
    }
}

/// The DSP's side of one binary message: hands it to `message_bytes` (the DSP's) with a reply
/// buffer and, for a request, queues the answer for the editor. `data` and `answer`
/// hold up to [`MAX_PAYLOAD_BYTES`] each. Returns false when a request's answer didn't fit in
/// `to_editor` (the editor's request then times out). Real-time safe.
pub(crate) fn deliver(
    message_bytes: impl FnOnce(u32, &[u8], &mut Reply<'_>),
    header: Header,
    data: &[u8],
    answer: &mut Vec<u8>,
    to_editor: &ByteQueue,
) -> bool {
    answer.clear();
    let request = header.id != 0;
    let mut reply = Reply {
        buffer: answer,
        request,
    };
    message_bytes(header.tag, data, &mut reply);
    !request || to_editor.push(header.tag, header.id, answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_go_through_whole_with_their_tags_and_ids() {
        let queue = ByteQueue::new(MAX_PAYLOAD_BYTES);
        // Not allocated until the editor needs it: refused, nothing to read.
        assert!(!queue.push(7, 0, &[1, 2, 3]));
        assert!(queue.pop_into(&mut Vec::new()).is_none());
        queue.ensure();
        assert!(queue.push(7, 0, &[1, 2, 3]));
        assert!(queue.push(8, 42, &[]));
        // Too big for what's left: refused, nothing half-queued.
        assert!(!queue.push(9, 0, &vec![0; MAX_PAYLOAD_BYTES]));
        assert!(!queue.push(9, 0, &vec![0; MAX_PAYLOAD_BYTES + 1]));
        let mut out = Vec::with_capacity(MAX_PAYLOAD_BYTES);
        let header = nova_alloc_check::assert_no_alloc(|| queue.pop_into(&mut out)).unwrap();
        assert_eq!(
            (header.tag, header.id, header.len, out.as_slice()),
            (7, 0, 3, &[1, 2, 3][..])
        );
        let header = queue.pop_into(&mut out).unwrap();
        assert_eq!((header.tag, header.id, out.len()), (8, 42, 0));
        assert!(queue.pop_into(&mut out).is_none());
        // Longer than the reader's buffer: skipped whole, the next one is intact.
        queue.push(1, 0, &[5; 16]);
        queue.push(2, 0, &[6]);
        let mut small = Vec::with_capacity(4);
        let header = queue.pop_into(&mut small).unwrap();
        assert_eq!((header.tag, header.len, small.len()), (1, 16, 0));
        let header = queue.pop_into(&mut small).unwrap();
        assert_eq!((header.tag, small.as_slice()), (2, &[6][..]));
        queue.push(3, 0, &[1]);
        queue.clear();
        assert!(queue.pop_into(&mut out).is_none());
    }

    #[test]
    fn a_second_producer_cannot_split_or_mislabel_a_message() {
        let queue = std::sync::Arc::new(ByteQueue::allocated(MAX_PAYLOAD_BYTES));
        let producers: Vec<_> = (1..=2u8)
            .map(|id| {
                let queue = queue.clone();
                std::thread::spawn(move || {
                    let data = [id; 4096];
                    for _ in 0..2_000 {
                        queue.push(u32::from(id), 0, &data);
                    }
                })
            })
            .collect();
        let mut out = Vec::with_capacity(MAX_PAYLOAD_BYTES);
        let mut check = || {
            while let Some(header) = queue.pop_into(&mut out) {
                assert_eq!(out.len(), 4096);
                assert!(
                    out.iter().all(|&byte| u32::from(byte) == header.tag),
                    "a message's bytes are its own"
                );
            }
        };
        while producers.iter().any(|producer| !producer.is_finished()) {
            check();
        }
        check();
    }

    #[test]
    fn replies_are_bounded_and_only_for_requests() {
        let mut buffer = Vec::with_capacity(MAX_PAYLOAD_BYTES);
        let mut reply = Reply {
            buffer: &mut buffer,
            request: false,
        };
        assert!(!reply.write(&[1]));
        assert!(reply.is_empty());
        reply.request = true;
        assert!(reply.write(&[1, 2]));
        assert!(reply.write_f32s(&[1.0]));
        assert_eq!(reply.len(), 6);
        assert!(!reply.write(&vec![0; MAX_PAYLOAD_BYTES]));
        reply.clear();
        assert!(reply.is_empty());
    }
}
