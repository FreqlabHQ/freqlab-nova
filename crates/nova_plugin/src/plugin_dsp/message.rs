//! [`Message`]: the fixed-size message the editor, the DSP and the main thread exchange.

/// A small message between the editor, the DSP and the main thread: a tag (see
/// [`message_tag`]) and up to eight numbers. `Copy` and fixed-size, so it moves between
/// threads without allocating. Larger payloads go as bytes ([`Dsp::message_bytes`],
/// [`Block::send_bytes_to_editor`]).
///
/// The editor's `client.sendMessage("note", [60, 0.8])` arrives in [`Dsp::message`] as:
///
/// ```
/// use nova_plugin::{Message, message_tag};
///
/// const NOTE: u32 = message_tag("note");
///
/// fn message(message: Message) {
///     if message.tag == NOTE {
///         let [key, velocity, ..] = message.values;
///         assert_eq!((key, velocity), (60.0, 0.8));
///     }
/// }
/// message(Message::new(NOTE, &[60.0, 0.8]));
/// ```
///
/// [`Dsp::message`]: crate::Dsp::message
/// [`Dsp::message_bytes`]: crate::Dsp::message_bytes
/// [`Block::send_bytes_to_editor`]: crate::Block::send_bytes_to_editor
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Message {
    /// Which message this is: [`message_tag`] of its name.
    pub tag: u32,
    /// The numbers, zero past the ones sent.
    pub values: [f32; 8],
}

impl Message {
    /// A message with `values` in order; values past the eighth are dropped and missing
    /// ones are zero.
    pub fn new(tag: u32, values: &[f32]) -> Self {
        let mut message = Self {
            tag,
            values: [0.0; 8],
        };
        for (slot, value) in message.values.iter_mut().zip(values) {
            *slot = *value;
        }
        message
    }
}

/// The tag for a message name: the same hash the editor's `client.sendMessage(name, ...)`
/// uses (32-bit FNV-1a). A `const fn`, so tags can be constants and `match` arms.
pub const fn message_tag(name: &str) -> u32 {
    nova_params::fnv1a_32(name)
}
