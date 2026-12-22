//! The offline runner's messages and SysEx: what the editor's `client.sendMessage`,
//! `client.sendBytes` and `client.request` do in a plugin, SysEx in and out, and what the
//! DSP sends back.

use super::OfflineRunner;
use crate::plugin_dsp::Dsp;

impl<D: Dsp> OfflineRunner<D> {
    /// Delivers a message to the DSP now, as the editor's `client.sendMessage` would.
    pub fn send_message(&mut self, message: crate::plugin_dsp::Message) {
        self.engine.dsp.message(message);
    }

    /// Messages the DSP sent to the editor since the last call.
    pub fn take_editor_messages(&mut self) -> Vec<crate::plugin_dsp::Message> {
        std::iter::from_fn(|| self.to_editor.pop()).collect()
    }

    /// SysEx messages the DSP sent in the last `process` call, `(time, bytes)`.
    pub fn sent_sysex(&self) -> impl Iterator<Item = (u32, &[u8])> {
        let output = &self.engine.output;
        output
            .sysex
            .iter()
            .map(|span| (span.time, span.bytes(&output.sysex_pool)))
    }

    /// Queues a SysEx message for the next block. Returns false (dropping it) past the
    /// plugin's limits: 256 messages and `SYSEX_POOL_BYTES` of data per block.
    pub fn queue_sysex(&mut self, time: u32, data: &[u8]) -> bool {
        self.sysex_next.queue(time as usize, data)
    }

    /// Delivers a binary message to [`Dsp::message_bytes`] now, as the editor's
    /// `client.sendBytes` would. False (not delivered) past
    /// [`MAX_PAYLOAD_BYTES`](crate::MAX_PAYLOAD_BYTES).
    pub fn send_bytes(&mut self, tag: u32, data: &[u8]) -> bool {
        self.deliver_bytes(tag, 0, data)
    }

    /// Sends a request to [`Dsp::message_bytes`] now, as the editor's `client.request`
    /// would, and returns the DSP's answer (`None` past
    /// [`MAX_PAYLOAD_BYTES`](crate::MAX_PAYLOAD_BYTES)).
    pub fn request(&mut self, tag: u32, data: &[u8]) -> Option<Vec<u8>> {
        if data.len() > crate::MAX_PAYLOAD_BYTES {
            return None;
        }
        let mut answer = Vec::with_capacity(crate::MAX_PAYLOAD_BYTES);
        let mut reply = crate::Reply {
            buffer: &mut answer,
            request: true,
        };
        self.engine.dsp.message_bytes(tag, data, &mut reply);
        Some(answer)
    }

    /// `id` 0: a plain binary message; otherwise a request whose answer goes to the
    /// editor queue under `id` (the web build's path).
    pub(crate) fn deliver_bytes(&mut self, tag: u32, id: u32, data: &[u8]) -> bool {
        if data.len() > crate::MAX_PAYLOAD_BYTES {
            return false;
        }
        if self.bytes_answer.capacity() < crate::MAX_PAYLOAD_BYTES {
            self.bytes_answer = Vec::with_capacity(crate::MAX_PAYLOAD_BYTES);
        }
        let dsp = &mut self.engine.dsp;
        crate::payload::deliver(
            |tag, data, reply| dsp.message_bytes(tag, data, reply),
            crate::payload::Header {
                tag,
                id,
                len: data.len() as u32,
            },
            data,
            &mut self.bytes_answer,
            &self.to_editor_bytes,
        )
    }

    /// Binary messages the DSP sent to the editor since the last call
    /// ([`Block::send_bytes_to_editor`](crate::Block::send_bytes_to_editor)): `(tag,
    /// bytes)`.
    pub fn take_editor_bytes(&mut self) -> Vec<(u32, Vec<u8>)> {
        self.take_editor_payloads()
            .into_iter()
            .map(|(tag, _, bytes)| (tag, bytes))
            .collect()
    }

    /// As [`take_editor_bytes`](Self::take_editor_bytes) with each request ID (0 for
    /// messages the DSP sent on its own).
    pub(crate) fn take_editor_payloads(&mut self) -> Vec<(u32, u32, Vec<u8>)> {
        if self.bytes_in.capacity() < crate::MAX_PAYLOAD_BYTES {
            self.bytes_in = Vec::with_capacity(crate::MAX_PAYLOAD_BYTES);
        }
        let mut out = Vec::new();
        while let Some(header) = self.to_editor_bytes.pop_into(&mut self.bytes_in) {
            out.push((header.tag, header.id, self.bytes_in.clone()));
        }
        out
    }

    /// Messages the DSP sent to the main-thread side
    /// ([`Block::send_to_main`](crate::Block::send_to_main)) since the last call.
    pub fn take_main_messages(&mut self) -> Vec<crate::plugin_dsp::Message> {
        std::iter::from_fn(|| self.to_main.pop()).collect()
    }
}
