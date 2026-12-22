//! [`AudioApi::Wasapi`]: Windows' audio API, event-driven, exclusive mode by default.
//!
//! Exclusive mode runs the device at the stream's rate and period with no system mixer in
//! between; a device another app holds, or one that refuses the format, falls back to
//! shared mode, and [`StreamInfo::share_mode`] says which ran.
//! Shared mode uses IAudioClient3's small periods where the driver has them. Input and
//! output on one device run on one thread from the output's events; on two devices the
//! input is joined through Nova's drift-correcting resampler ([`StreamInfo::joined_devices`]).
//! Hot-plug and default-device changes come from `IMMNotificationClient`.
//!
//! COM: the backend never initialises a caller's thread. It keeps the process's
//! multithreaded apartment alive (`CoIncrementMTAUsage`), so a thread without COM works in
//! it and the UI thread keeps its single-threaded apartment; Nova's own threads (audio,
//! watch) join the MTA, and each stream's COM objects live and die on its audio thread.
//!
//! [`StreamInfo::share_mode`]: crate::StreamInfo::share_mode
//! [`StreamInfo::joined_devices`]: crate::StreamInfo::joined_devices

mod endpoint;
mod side;
mod stream;
mod watch;

use crate::{
    AudioApi, AudioBackend, AudioResult, DeviceInfo, DuplexCallback, EventSink, OpenError, Stream,
    StreamConfig, Watch,
};

pub(crate) fn backend() -> AudioResult<Box<dyn AudioBackend>> {
    crate::win::ensure_mta()?;
    Ok(Box::new(WasapiBackend))
}

struct WasapiBackend;

impl AudioBackend for WasapiBackend {
    fn api(&self) -> AudioApi {
        AudioApi::Wasapi
    }

    fn devices(&self) -> AudioResult<Vec<DeviceInfo>> {
        endpoint::list()
    }

    fn open(
        &self,
        config: &StreamConfig,
        callback: Box<dyn DuplexCallback>,
        events: EventSink,
    ) -> Result<Box<dyn Stream>, OpenError> {
        stream::open(config, callback, events)
    }

    fn watch(&self, events: EventSink) -> AudioResult<Option<Box<dyn Watch>>> {
        watch::start(events).map(Some)
    }
}
