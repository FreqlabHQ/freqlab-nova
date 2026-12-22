//! JACK, through `libjack.so.0` (JACK 1, JACK 2, or PipeWire's JACK library).
//!
//! A device is a client with physical or terminal audio ports: its ID and name are the
//! client's name (`system`), its channels the client's ports. The rate and period are the
//! server's; a stream reports them and never sets them. `--connect-jack-inputs [client]`
//! and `--connect-jack-outputs [client]` pick this API with that client (`system` when
//! none is named) as the input or output device.
//!
//! Each stream is its own client, named after the app, with a port per channel (`in_1`,
//! `out_1`, ...) connected to the device's ports from the first on, and one process
//! callback for input and output. JACK's notifications only set flags: some JACK versions
//! call them on the process thread, and none may call back into JACK. A [`Monitor`] reads
//! them: the server shutting down or a device port disappearing loses the stream, the
//! server switching rate asks for a restart.

mod client;
mod devices;
mod ffi;
mod stream;

use std::ffi::c_char;
use std::time::Duration;

use crate::linux::Monitor;
use crate::{
    AudioApi, AudioBackend, AudioError, AudioResult, DeviceEvent, DeviceInfo, DuplexCallback,
    EventSink, OpenError, Stream, StreamConfig, Watch,
};
use client::Client;
use devices::{GraphWatch, list_devices};
use ffi::*;
use stream::JackStream;

/// The largest server buffer a stream runs with.
const MAX_PERIOD: u32 = 8192;

/// The library with its stderr chatter (every failed connection to a server that isn't
/// running) turned off: a missing server is reported through [`AudioError`].
fn library() -> Result<&'static Jack, &'static str> {
    static QUIET: std::sync::Once = std::sync::Once::new();
    let jack = Jack::get()?;
    unsafe extern "C" fn ignore(_message: *const c_char) {}
    QUIET.call_once(|| {
        // SAFETY: a function that reads nothing, valid for the process's lifetime.
        unsafe {
            (jack.jack_set_error_function)(ignore);
            (jack.jack_set_info_function)(ignore);
        }
    });
    Ok(jack)
}

fn unavailable(reason: impl Into<String>) -> AudioError {
    AudioError::Unavailable {
        api: AudioApi::Jack,
        reason: reason.into(),
    }
}

/// True when `libjack` loads and a server answers.
pub(super) fn is_running() -> bool {
    library().is_ok_and(|jack| Client::open(jack).is_ok())
}

pub(super) struct JackBackend {
    jack: &'static Jack,
}

impl JackBackend {
    pub(super) fn new() -> AudioResult<Self> {
        Ok(Self {
            jack: library().map_err(|reason| unavailable(format!("libjack.so.0: {reason}")))?,
        })
    }
}

impl AudioBackend for JackBackend {
    fn api(&self) -> AudioApi {
        AudioApi::Jack
    }

    fn devices(&self) -> AudioResult<Vec<DeviceInfo>> {
        Ok(list_devices(&Client::open(self.jack)?))
    }

    fn open(
        &self,
        config: &StreamConfig,
        callback: Box<dyn DuplexCallback>,
        events: EventSink,
    ) -> Result<Box<dyn Stream>, OpenError> {
        JackStream::open(self.jack, config, callback, events)
    }

    fn watch(&self, events: EventSink) -> AudioResult<Option<Box<dyn Watch>>> {
        let mut watch = GraphWatch::new(self.jack);
        let monitor = Monitor::spawn("nova jack watch", Duration::from_millis(250), move || {
            if watch.check() {
                events(DeviceEvent::DevicesChanged);
            }
            true
        })
        .map_err(|error| AudioError::thread("the JACK watch thread", &error))?;
        Ok(Some(Box::new(monitor)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_libjack_the_api_is_unavailable() {
        if Jack::get().is_ok() {
            return;
        }
        assert!(!is_running());
        assert!(matches!(
            JackBackend::new().err(),
            Some(AudioError::Unavailable {
                api: AudioApi::Jack,
                ..
            })
        ));
    }
}
