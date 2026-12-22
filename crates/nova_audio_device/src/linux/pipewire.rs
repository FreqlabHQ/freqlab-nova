//! PipeWire, through `libpipewire-0.3.so.0`, as a native filter node.
//!
//! Why native and not PipeWire's JACK library: a `pw_filter` with DSP ports needs no SPA POD
//! (the ports are "32 bit float mono audio", which PipeWire converts and negotiates
//! itself), so the hand-written ABI stays small. In return the stream gets PipeWire's own
//! device IDs (node names, stable across launches and replugs), its default sink and
//! source, its clock settings for rates and periods, and a node rate and latency it asks
//! the graph for, none of which the JACK emulation exposes; and it works where
//! `pipewire-jack` isn't installed.
//!
//! A device is an `Audio/Sink`, `Audio/Source` or `Audio/Duplex` node: its ID is the node's
//! name, its name the node's description, its channels its ports (a sink's monitor ports
//! left out). A stream is one filter with an input port per input channel and an output
//! port per output channel, linked to the device nodes' ports from the first channel on, so
//! that input and output run in one graph cycle and one process call. A graph cycle longer
//! than the period is split into blocks of the period.
//!
//! One thread loop, context and core per backend, which keep the registry's nodes, ports
//! and the `default` and `settings` metadata. Registry events update that state on the
//! loop thread and set flags; [`Monitor`] threads turn the flags into events. The node
//! rates a device runs at aren't read (that needs the node's `Format` param, a SPA POD):
//! a device lists the graph clock's rate as its current one.

mod ffi;
mod registry;
mod stream;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::Monitor;
use crate::{
    AudioApi, AudioBackend, AudioError, AudioResult, DeviceEvent, DeviceInfo, DuplexCallback,
    EventSink, OpenError, Stream, StreamConfig, Watch,
};

use ffi::PipeWire;
use registry::{Connection, Locked, WatchFlags};
use stream::PipeWireStream;

/// The most channels a stream has each way.
const MAX_CHANNELS: usize = 64;
/// How long setting up a stream may wait for the server.
const SERVER_TIMEOUT: Duration = Duration::from_secs(2);

/// The library, initialised once.
fn library() -> Result<&'static PipeWire, &'static str> {
    static INIT: std::sync::Once = std::sync::Once::new();
    let pw = PipeWire::get()?;
    // SAFETY: no arguments; pw_init may be called more than once, and is here once.
    INIT.call_once(|| unsafe { (pw.pw_init)(std::ptr::null_mut(), std::ptr::null_mut()) });
    Ok(pw)
}

fn unavailable(reason: impl Into<String>) -> AudioError {
    AudioError::Unavailable {
        api: AudioApi::PipeWire,
        reason: reason.into(),
    }
}

/// True when `libpipewire` loads and a server answers.
pub(super) fn is_running() -> bool {
    library().is_ok_and(|pw| Connection::connect(pw).is_ok())
}

pub(super) struct PipeWireBackend {
    pw: &'static PipeWire,
    connection: Arc<Mutex<Option<Arc<Connection>>>>,
}

impl PipeWireBackend {
    pub(super) fn new() -> AudioResult<Self> {
        Ok(Self {
            pw: library()
                .map_err(|reason| unavailable(format!("libpipewire-0.3.so.0: {reason}")))?,
            connection: Arc::new(Mutex::new(None)),
        })
    }
}

/// The backend's connection, made again when there is none or the server went away.
fn connection(
    pw: &'static PipeWire,
    slot: &Mutex<Option<Arc<Connection>>>,
) -> AudioResult<Arc<Connection>> {
    let mut slot = slot.lock();
    if let Some(connection) = slot.as_ref().filter(|c| !c.is_lost()) {
        return Ok(connection.clone());
    }
    let connection = Connection::connect(pw)?;
    *slot = Some(connection.clone());
    Ok(connection)
}

impl AudioBackend for PipeWireBackend {
    fn api(&self) -> AudioApi {
        AudioApi::PipeWire
    }

    fn devices(&self) -> AudioResult<Vec<DeviceInfo>> {
        let connection = connection(self.pw, &self.connection)?;
        let locked = Locked::new(&connection);
        Ok(locked.state().devices())
    }

    fn open(
        &self,
        config: &StreamConfig,
        callback: Box<dyn DuplexCallback>,
        events: EventSink,
    ) -> Result<Box<dyn Stream>, OpenError> {
        match connection(self.pw, &self.connection) {
            Ok(connection) => PipeWireStream::open(connection, config, callback, events),
            Err(error) => Err((error, callback)),
        }
    }

    fn watch(&self, events: EventSink) -> AudioResult<Option<Box<dyn Watch>>> {
        let flags = Arc::new(WatchFlags::default());
        fn register(connection: &Connection, flags: &Arc<WatchFlags>) {
            let locked = Locked::new(connection);
            locked.state().watchers.push(Arc::downgrade(flags));
        }
        let mut current = connection(self.pw, &self.connection).ok();
        if let Some(connection) = &current {
            register(connection, &flags);
        }
        let (pw, slot) = (self.pw, self.connection.clone());
        let mut next_probe = Instant::now();
        let monitor = Monitor::spawn(
            "nova pipewire watch",
            Duration::from_millis(100),
            move || {
                if current.as_ref().is_none_or(|c| c.is_lost()) {
                    // While there is no server, one is looked for every two seconds.
                    if Instant::now() >= next_probe {
                        next_probe = Instant::now() + Duration::from_secs(2);
                        current = connection(pw, &slot).ok();
                        if let Some(connection) = &current {
                            register(connection, &flags);
                            flags.devices_changed.store(true, Ordering::Release);
                        }
                    }
                }
                if flags.devices_changed.swap(false, Ordering::AcqRel) {
                    events(DeviceEvent::DevicesChanged);
                }
                if flags.default_changed.swap(false, Ordering::AcqRel) {
                    events(DeviceEvent::DefaultDeviceChanged);
                }
                true
            },
        )
        .map_err(|error| AudioError::thread("the PipeWire watch thread", &error))?;
        Ok(Some(Box::new(monitor)))
    }
}
