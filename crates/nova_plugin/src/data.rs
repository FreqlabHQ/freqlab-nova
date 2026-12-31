//! Plugin data: state that isn't a parameter (a loaded sample's path, a drawn curve, a
//! scale, A/B slots), and what is prepared from it for the audio thread.
//!
//! The data is a JSON object, saved in the state chunk's `extra` field and migrated with
//! the rest of the state. The editor reads and edits it (`nova.data.*`, `useData`). When
//! it changes (a state load, an editor edit, an activation), Nova calls
//! [`Dsp::prepare_data`](crate::Dsp::prepare_data) (on the main thread at activation, on
//! the background worker otherwise) and passes the result to
//! [`Dsp::receive_data`](crate::Dsp::receive_data) at the start of the next block.

use std::any::Any;

type Prepared = Box<dyn Any + Send>;

/// What [`Dsp::prepare_data`](crate::Dsp::prepare_data) builds for the audio thread: any
/// `Send` value. Keep it in the DSP and read it with [`Data::get`]; hand the old one back
/// from `receive_data` so it is freed on the main thread. Moving a `Data` never allocates.
pub struct Data(Box<Prepared>);

impl Data {
    /// `[main-thread or background-thread]` Wraps a prepared value. Allocates, so never on
    /// the audio thread.
    pub fn new<T: Send + 'static>(value: T) -> Self {
        Self(Box::new(Box::new(value)))
    }

    /// The value, if it is a `T`.
    pub fn get<T: 'static>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }

    /// The value, mutably, if it is a `T`.
    pub fn get_mut<T: 'static>(&mut self) -> Option<&mut T> {
        self.0.downcast_mut()
    }
}

impl std::fmt::Debug for Data {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Data(..)")
    }
}

/// The plugin data object.
pub type DataMap = serde_json::Map<String, serde_json::Value>;

/// Binary data as a plugin data value (base64 text), for audio or a model the plugin keeps
/// in its state: `data.insert("take".into(), bytes_value(&wav))`. A state with much of it
/// wants `Dsp::COMPRESS_STATE`.
pub fn bytes_value(bytes: &[u8]) -> serde_json::Value {
    use base64::Engine as _;
    serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// The bytes [`bytes_value`] stored, or `None` for a value that isn't such text.
pub fn bytes_from(value: &serde_json::Value) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(value.as_str()?)
        .ok()
}

// The hand-off to a host's audio thread and the background worker. The web build has
// neither: its runner prepares and delivers data on the one thread it has.
#[cfg(not(target_family = "wasm"))]
mod worker;
#[cfg(not(target_family = "wasm"))]
pub(crate) use worker::{DataQueue, Handoff, LIVE_THREADS, LiveThreads, Worker, WorkerNext};
