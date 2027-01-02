//! Note names and controller pages a plugin works out from its state
//! ([`Dsp::note_names`](crate::Dsp::note_names), [`Dsp::remote_pages`](crate::Dsp::remote_pages)).

/// A name for one key, as hosts show it in a piano roll or drum map: a sampler's pad
/// named after its sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyName {
    /// 0 to 127.
    pub key: u8,
    /// The MIDI channel, 0 to 15, or `None` for every channel.
    pub channel: Option<u8>,
    /// The text shown for the key ("Kick").
    pub name: String,
}

impl KeyName {
    /// `name` for `key`, on every channel.
    pub fn new(key: u8, name: impl Into<String>) -> Self {
        Self {
            key,
            channel: None,
            name: name.into(),
        }
    }
}

/// A page of up to eight controls for hardware controllers and DAW macros (CLAP remote
/// controls), as plugin.toml's `[[remote_page]]` declares one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePage {
    /// The page's stable ID, unique within the plugin: hosts remember pages by it.
    pub id: u32,
    /// The section hosts group pages under ("Slot 3"); may be empty.
    pub section: String,
    /// The page's name ("Delay").
    pub name: String,
    /// The controls, as parameter indices (`param_index::*`); `None` leaves a slot empty.
    /// Past eight are ignored.
    pub params: Vec<Option<usize>>,
}
