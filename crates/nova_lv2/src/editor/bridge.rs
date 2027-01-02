//! The messages between a UI the host gave no `instance-access` and the plugin instance,
//! as atom objects on the plugin's event ports: the UI writes them to `control`
//! (`atom:eventTransfer`), the plugin answers on `notify`, which the host passes to the UI.
//!
//! The editor itself always runs in the plugin's process, where the core is. The UI only
//! makes the window it goes in and passes on what the host does to it; a window of the
//! host's display (X11, Windows) can be another process's parent. So the messages are few
//! and small: open in this window, a size, a scale, close; and back, the editor's size and
//! the edits the host's ports are to follow.
//!
//! Each message is an object with fixed-size properties, encoded into and read from stack
//! memory: `run` handles them on the audio thread.

use nova_lv2_sys::atom::{NumberTypes, object_class, properties, put_u32};
use nova_lv2_sys::uris;
use nova_plugin_api::GuiSize;

/// The vocabulary's namespace.
const NS: &str = "https://freqlab.com/ns/nova/lv2-editor#";

/// The longest window title a message carries, in bytes.
pub(crate) const TITLE_BYTES: usize = 63;

/// Room for the largest message's object body.
pub(crate) const BODY_BYTES: usize = 256;

/// The URIDs of the messages, mapped by whichever side uses them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Urids {
    pub(crate) object: u32,
    pub(crate) event_transfer: u32,
    pub(crate) numbers: NumberTypes,
    string: u32,
    open: u32,
    close: u32,
    resize: u32,
    scale: u32,
    size: u32,
    value: u32,
    touch: u32,
    window: u32,
    process: u32,
    width: u32,
    height: u32,
    factor: u32,
    transient: u32,
    title: u32,
    port: u32,
    grabbed: u32,
}

impl Urids {
    pub(crate) fn new(mut map: impl FnMut(&str) -> u32) -> Self {
        let mut term = |name: &str| map(&format!("{NS}{name}"));
        let (open, close, resize, scale) =
            (term("Open"), term("Close"), term("Resize"), term("Scale"));
        let (size, value, touch) = (term("Size"), term("Value"), term("Touch"));
        let (window, process, width, height) = (
            term("window"),
            term("process"),
            term("width"),
            term("height"),
        );
        let (factor, transient, title) = (term("factor"), term("transient"), term("title"));
        let (port, grabbed) = (term("port"), term("grabbed"));
        Self {
            object: map(uris::atom::OBJECT),
            event_transfer: map(uris::atom::EVENT_TRANSFER),
            numbers: NumberTypes {
                int: map(uris::atom::INT),
                long: map(uris::atom::LONG),
                float: map(uris::atom::FLOAT),
                double: map(uris::atom::DOUBLE),
                boolean: map(uris::atom::BOOL),
            },
            string: map(uris::atom::STRING),
            open,
            close,
            resize,
            scale,
            size,
            value,
            touch,
            window,
            process,
            width,
            height,
            factor,
            transient,
            title,
            port,
            grabbed,
        }
    }
}

/// A window title, truncated to [`TITLE_BYTES`] on a character boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Title {
    bytes: [u8; TITLE_BYTES],
    len: u8,
}

impl Title {
    pub(crate) fn new(text: &str) -> Self {
        let text = nova_format_runtime::utf8_prefix(text, TITLE_BYTES);
        let mut bytes = [0; TITLE_BYTES];
        bytes[..text.len()].copy_from_slice(text.as_bytes());
        Self {
            bytes,
            len: text.len() as u8,
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

/// What the UI asks the plugin to open the editor in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Open {
    /// The window the editor goes in: an X11 window ID, an `HWND` or an `NSView *`.
    pub(crate) window: u64,
    /// The UI's process: an `NSView *` is only a window in its own.
    pub(crate) process: u32,
    /// The host's scale, 0 when it gave none.
    pub(crate) scale: f32,
    /// The window a floating editor stays above (`ui:transientWindowId`), 0 for none.
    pub(crate) transient: i64,
    /// The host's title for it, for a floating editor.
    pub(crate) title: Title,
}

/// One message, either way.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Message {
    /// UI → plugin: open the editor.
    Open(Open),
    /// UI → plugin: the UI is gone; close the editor.
    Close,
    /// UI → plugin: the host gave the window this size.
    Resize(GuiSize),
    /// UI → plugin: the host's scale changed.
    Scale(f32),
    /// Plugin → UI: the editor is this size; the host's window is to follow.
    Size(GuiSize),
    /// Plugin → UI: the plugin set a control port's value; the host's port is to follow.
    Value { port: u32, value: f32 },
    /// Plugin → UI: the user took hold of (`grabbed`) or let go of a control.
    Touch { port: u32, grabbed: bool },
}

/// An object body being written, in fixed memory.
pub(crate) struct Body {
    bytes: [u8; BODY_BYTES],
    len: usize,
}

impl Body {
    fn object(class: u32) -> Self {
        let mut body = Self {
            bytes: [0; BODY_BYTES],
            len: 8,
        };
        put_u32(&mut body.bytes, 4, class);
        body
    }

    /// Appends a property, padded to 8 bytes. Messages are built to fit; one that doesn't
    /// keeps what it had.
    fn property(&mut self, key: u32, kind: u32, value: &[u8]) {
        let end = self.len + 16 + value.len().next_multiple_of(8);
        if end > BODY_BYTES {
            return;
        }
        let at = self.len;
        put_u32(&mut self.bytes, at, key);
        put_u32(&mut self.bytes, at + 8, value.len() as u32);
        put_u32(&mut self.bytes, at + 12, kind);
        self.bytes[at + 16..at + 16 + value.len()].copy_from_slice(value);
        self.len = end;
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl Message {
    /// The message as an object body (its atom's type is `urids.object`). `[realtime-safe]`
    pub(crate) fn encode(&self, urids: &Urids) -> Body {
        let int = |value: u32| (value as i32).to_ne_bytes();
        let numbers = &urids.numbers;
        let sized = |class: u32, size: GuiSize| {
            let mut body = Body::object(class);
            body.property(urids.width, numbers.int, &int(size.width));
            body.property(urids.height, numbers.int, &int(size.height));
            body
        };
        match *self {
            Self::Open(open) => {
                let mut body = Body::object(urids.open);
                body.property(urids.window, numbers.long, &open.window.to_ne_bytes());
                body.property(urids.process, numbers.int, &int(open.process));
                body.property(urids.factor, numbers.float, &open.scale.to_ne_bytes());
                body.property(urids.transient, numbers.long, &open.transient.to_ne_bytes());
                // An atom string ends with its NUL.
                let mut title = [0u8; TITLE_BYTES + 1];
                let text = open.title.as_str().as_bytes();
                title[..text.len()].copy_from_slice(text);
                body.property(urids.title, urids.string, &title[..=text.len()]);
                body
            }
            Self::Close => Body::object(urids.close),
            Self::Resize(size) => sized(urids.resize, size),
            Self::Size(size) => sized(urids.size, size),
            Self::Scale(scale) => {
                let mut body = Body::object(urids.scale);
                body.property(urids.factor, numbers.float, &scale.to_ne_bytes());
                body
            }
            Self::Value { port, value } => {
                let mut body = Body::object(urids.value);
                body.property(urids.port, numbers.int, &int(port));
                body.property(urids.factor, numbers.float, &value.to_ne_bytes());
                body
            }
            Self::Touch { port, grabbed } => {
                let mut body = Body::object(urids.touch);
                body.property(urids.port, numbers.int, &int(port));
                body.property(
                    urids.grabbed,
                    numbers.boolean,
                    &i32::from(grabbed).to_ne_bytes(),
                );
                body
            }
        }
    }

    /// The message an atom of type `kind` holds, if it is one. `[realtime-safe]`
    pub(crate) fn decode(urids: &Urids, kind: u32, body: &[u8]) -> Option<Self> {
        if kind != urids.object {
            return None;
        }
        let class = object_class(body)?;
        let known = [
            urids.open,
            urids.close,
            urids.resize,
            urids.scale,
            urids.size,
            urids.value,
            urids.touch,
        ];
        if !known.contains(&class) {
            return None;
        }
        let number = |key: u32| -> Option<f64> {
            properties(body)
                .find(|(found, _, _)| *found == key)
                .and_then(|(_, kind, value)| urids.numbers.read(kind, value))
        };
        let whole = |key: u32| number(key).filter(|value| *value >= 0.0).map(|v| v as u32);
        let size = || {
            Some(GuiSize {
                width: whole(urids.width)?,
                height: whole(urids.height)?,
            })
        };
        let message = if class == urids.open {
            let title = properties(body)
                .find(|(key, kind, _)| *key == urids.title && *kind == urids.string)
                .map(|(_, _, text)| text.split(|byte| *byte == 0).next().unwrap_or_default())
                .and_then(|text| std::str::from_utf8(text).ok())
                .unwrap_or_default();
            let window = properties(body)
                .find(|(key, kind, _)| *key == urids.window && *kind == urids.numbers.long)
                .and_then(|(_, _, value)| {
                    Some(u64::from_ne_bytes(value.get(..8)?.try_into().ok()?))
                })?;
            Self::Open(Open {
                window,
                process: whole(urids.process)?,
                scale: number(urids.factor).unwrap_or(0.0) as f32,
                transient: number(urids.transient).unwrap_or(0.0) as i64,
                title: Title::new(title),
            })
        } else if class == urids.close {
            Self::Close
        } else if class == urids.resize {
            Self::Resize(size()?)
        } else if class == urids.size {
            Self::Size(size()?)
        } else if class == urids.scale {
            Self::Scale(number(urids.factor)? as f32)
        } else if class == urids.value {
            Self::Value {
                port: whole(urids.port)?,
                value: number(urids.factor)? as f32,
            }
        } else {
            Self::Touch {
                port: whole(urids.port)?,
                grabbed: number(urids.grabbed)? != 0.0,
            }
        };
        Some(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urids() -> Urids {
        let mut known: Vec<String> = Vec::new();
        Urids::new(|uri| {
            let index = known
                .iter()
                .position(|found| found == uri)
                .unwrap_or_else(|| {
                    known.push(uri.to_owned());
                    known.len() - 1
                });
            index as u32 + 1
        })
    }

    #[test]
    fn every_message_reads_back_as_it_was_written() {
        let urids = urids();
        let size = GuiSize {
            width: 640,
            height: 420,
        };
        for message in [
            Message::Open(Open {
                window: 0x0420_0001,
                process: 4242,
                scale: 1.5,
                transient: 77,
                title: Title::new("Nova Gain (Track 1)"),
            }),
            Message::Close,
            Message::Resize(size),
            Message::Scale(2.0),
            Message::Size(size),
            Message::Value {
                port: 5,
                value: -6.5,
            },
            Message::Touch {
                port: 7,
                grabbed: true,
            },
        ] {
            let body = message.encode(&urids);
            assert_eq!(
                Message::decode(&urids, urids.object, body.as_bytes()),
                Some(message)
            );
        }
    }

    #[test]
    fn other_atoms_and_short_messages_are_not_messages() {
        let urids = urids();
        let body = Message::Close.encode(&urids);
        assert_eq!(Message::decode(&urids, urids.string, body.as_bytes()), None);
        let mut other = Body::object(urids.port);
        other.property(urids.width, urids.numbers.int, &1i32.to_ne_bytes());
        assert_eq!(
            Message::decode(&urids, urids.object, other.as_bytes()),
            None
        );
        // A size without its height.
        let mut short = Body::object(urids.size);
        short.property(urids.width, urids.numbers.int, &1i32.to_ne_bytes());
        assert_eq!(
            Message::decode(&urids, urids.object, short.as_bytes()),
            None
        );
        assert_eq!(Message::decode(&urids, urids.object, &[]), None);
    }

    #[test]
    fn a_long_title_is_cut_on_a_character_boundary() {
        let title = Title::new(&"é".repeat(40));
        assert_eq!(title.as_str().len(), 62);
        assert!(title.as_str().chars().all(|c| c == 'é'));
    }
}
