//! An ASIO stream: the driver's buffers, its callbacks, and the stream object.
//!
//! ASIO's callbacks carry no context pointer, so the running stream is found through
//! globals, and only one driver can be loaded at a time (ASIO's own rule): opening a second
//! stream while one runs fails with [`AudioError::Busy`]. Driver calls other than the buffer
//! switch's `outputReady` happen on the host thread ([`super::host`]).
//!
//! The buffer switch converts the driver's half-buffers to and from the callback's `f32`
//! and calls `outputReady` when the driver takes it, so it can send the output as soon as
//! it is written. Reset requests, buffer-size changes and rate changes are noted in an
//! atomic and reported as [`DeviceEvent::RestartNeeded`] by a notifier thread.

use std::cell::{RefCell, UnsafeCell};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use nova_format_runtime::guard;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::{INFINITE, WaitForMultipleObjects};

use super::driver::{self, Driver};
use super::host;
use super::registry::Registered;
use super::sys::{self, BufferInfo, Callbacks, message};
use crate::convert::{self, SampleFormat};
use crate::guarded::Lost;
use crate::win::Event;
use crate::{
    AudioApi, AudioError, AudioResult, BlockTime, DeviceEvent, DuplexBlock, DuplexCallback,
    EventSink, OpenError, Stream, StreamConfig, StreamInfo, host_time_ns,
};

/// The running stream's state, while the driver may call back.
static RUNNING: AtomicPtr<Running> = AtomicPtr::new(std::ptr::null_mut());
/// Set by a buffer switch while it uses [`RUNNING`]; closing waits for it to clear.
static IN_SWITCH: AtomicBool = AtomicBool::new(false);
/// Notices for the notifier thread ([`RESTART`], [`LATENCIES`]).
static NOTICES: AtomicU32 = AtomicU32::new(0);
/// Overloads and resyncs the driver reported, and buffer switches that ran over their
/// period, since the process started; a stream counts from its start.
static XRUNS: AtomicU64 = AtomicU64::new(0);

const RESTART: u32 = 1;
const LATENCIES: u32 = 1 << 1;

/// Wakes the notifier thread. Created by the first stream, never closed.
fn notice_event() -> Option<&'static Event> {
    static EVENT: OnceLock<Option<Event>> = OnceLock::new();
    EVENT
        .get_or_init(|| {
            Event::new()
                .map_err(|error| log::error!("no ASIO notice event: {error}"))
                .ok()
        })
        .as_ref()
}

/// Notes `notice` for the notifier. Callable from the driver's threads: an atomic and an
/// event, nothing that blocks.
fn notify(notice: u32) {
    NOTICES.fetch_or(notice, Ordering::AcqRel);
    if let Some(event) = notice_event() {
        event.set();
    }
}

static CALLBACKS: Callbacks = Callbacks {
    buffer_switch,
    sample_rate_changed,
    message: asio_message,
    buffer_switch_time_info,
};

unsafe extern "C" fn buffer_switch(index: i32, _direct: sys::Bool) {
    switch(index);
}

unsafe extern "C" fn buffer_switch_time_info(
    time: *mut sys::Time,
    index: i32,
    _direct: sys::Bool,
) -> *mut sys::Time {
    // SAFETY: the driver's time structure for this switch, or null.
    if let Some(time) = unsafe { time.as_ref() }
        && time.info.flags & sys::SAMPLE_RATE_CHANGED != 0
    {
        notify(RESTART);
    }
    switch(index);
    time
}

unsafe extern "C" fn sample_rate_changed(_rate: f64) {
    notify(RESTART);
}

unsafe extern "C" fn asio_message(
    selector: i32,
    value: i32,
    _message: *mut c_void,
    _opt: *mut f64,
) -> i32 {
    match selector {
        message::SELECTOR_SUPPORTED => i32::from(matches!(
            value,
            message::ENGINE_VERSION
                | message::RESET_REQUEST
                | message::BUFFER_SIZE_CHANGE
                | message::RESYNC_REQUEST
                | message::LATENCIES_CHANGED
                | message::SUPPORTS_TIME_INFO
                | message::OVERLOAD
        )),
        message::ENGINE_VERSION => sys::HOST_VERSION,
        // Both need new buffers: the stream is closed and opened again, which takes the
        // driver's new size.
        message::RESET_REQUEST | message::BUFFER_SIZE_CHANGE => {
            notify(RESTART);
            1
        }
        message::RESYNC_REQUEST | message::OVERLOAD => {
            XRUNS.fetch_add(1, Ordering::Relaxed);
            1
        }
        message::LATENCIES_CHANGED => {
            notify(LATENCIES);
            1
        }
        message::SUPPORTS_TIME_INFO => 1,
        _ => 0,
    }
}

/// One buffer switch: half `index` of each buffer is the driver's to read and write now.
fn switch(index: i32) {
    // Dekker with `close`: either close sees IN_SWITCH set and waits, or this sees RUNNING
    // cleared and leaves without touching the state.
    IN_SWITCH.store(true, Ordering::SeqCst);
    let running = RUNNING.load(Ordering::SeqCst);
    // SAFETY: a published `Running` stays alive until `close` has cleared RUNNING and seen
    // IN_SWITCH clear; ASIO never runs two buffer switches at once.
    if let Some(running) = unsafe { running.as_ref() } {
        // The callback has its own guard (`crate::guarded`); this one keeps a panic in the
        // framing around it out of the driver's thread, and IN_SWITCH cleared below.
        guard("the ASIO buffer switch", (), || {
            running.process((index & 1) as usize);
        });
    }
    IN_SWITCH.store(false, Ordering::SeqCst);
}

/// What the buffer switch needs.
struct Running {
    driver: *mut sys::Driver,
    /// The inputs' buffer pairs, then the outputs'.
    buffers: Vec<BufferInfo>,
    formats: Vec<SampleFormat>,
    inputs: usize,
    frames: usize,
    period_ns: u64,
    output_ready: bool,
    audio: UnsafeCell<Audio>,
}

/// The buffer switch's own data.
struct Audio {
    callback: Option<Box<dyn DuplexCallback>>,
    input: Vec<Vec<f32>>,
    output: Vec<Vec<f32>>,
    position: u64,
}

// SAFETY: `audio` is touched by the buffer switch alone while the stream is published,
// and by the host thread only before publishing and after `close`'s handshake; the driver
// pointer is used for `outputReady`, which ASIO calls from the buffer switch.
unsafe impl Sync for Running {}
// SAFETY: as above; the state moves to the host thread and stays there.
unsafe impl Send for Running {}

impl Running {
    fn process(&self, half: usize) {
        // SAFETY: the buffer switch's exclusive access (see `Sync`).
        let audio = unsafe { &mut *self.audio.get() };
        let Some(callback) = audio.callback.as_mut() else {
            return;
        };
        let started = host_time_ns();
        let frames = self.frames;
        for ((info, format), target) in self.buffers.iter().zip(&self.formats).zip(&mut audio.input)
        {
            // SAFETY: the driver's half-buffer of `frames` samples of this channel's format.
            let source = unsafe {
                std::slice::from_raw_parts(info.buffers[half].cast::<u8>(), frames * format.bytes())
            };
            convert::read_channel(*format, source, &mut target[..frames]);
        }
        for channel in &mut audio.output {
            channel[..frames].fill(0.0);
        }
        callback.process(DuplexBlock {
            frames,
            input: &audio.input,
            output: &mut audio.output,
            time: BlockTime {
                // The input was captured over the period before the switch.
                host_time_ns: started.saturating_sub(self.period_ns),
                sample_position: audio.position,
            },
        });
        let outputs = self.buffers[self.inputs..]
            .iter()
            .zip(&self.formats[self.inputs..]);
        for ((info, format), source) in outputs.zip(&audio.output) {
            // SAFETY: the driver's half-buffer of `frames` samples of this channel's format.
            let target = unsafe {
                std::slice::from_raw_parts_mut(
                    info.buffers[half].cast::<u8>(),
                    frames * format.bytes(),
                )
            };
            convert::write_channel(*format, &source[..frames], target);
        }
        if self.output_ready {
            // SAFETY: the running driver, which takes `outputReady` (asked at open).
            unsafe { driver::output_ready(self.driver) };
        }
        audio.position += frames as u64;
        if host_time_ns().saturating_sub(started) > self.period_ns {
            XRUNS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The loaded driver and its stream, on the host thread.
struct Loaded {
    driver: Driver,
    running: Box<Running>,
}

thread_local! {
    /// The one driver loaded, on the host thread.
    static LOADED: RefCell<Option<Loaded>> = const { RefCell::new(None) };
}

/// Whether a driver is loaded (host thread).
pub(super) fn is_loaded() -> bool {
    LOADED.with_borrow(Option::is_some)
}

/// The registered driver `config` names (input and output must be the same driver), or
/// the first.
fn chosen<'a>(config: &StreamConfig, drivers: &'a [Registered]) -> AudioResult<&'a Registered> {
    let wanted = match (&config.input_device, &config.output_device) {
        (Some(input), Some(output))
            if config.input_channels > 0 && config.output_channels > 0 && input != output =>
        {
            return Err(AudioError::Unsupported(
                "ASIO runs input and output on one driver; choose the same device for both".into(),
            ));
        }
        (input, output) => output
            .as_ref()
            .filter(|_| config.output_channels > 0)
            .or(input.as_ref()),
    };
    match wanted {
        Some(id) => drivers
            .iter()
            .find(|driver| driver.id.eq_ignore_ascii_case(id) || driver.name == *id)
            .ok_or_else(|| AudioError::NoSuchDevice(id.clone())),
        None => drivers.first().ok_or_else(|| AudioError::Unavailable {
            api: AudioApi::Asio,
            reason: "no ASIO driver is installed".into(),
        }),
    }
}

/// Loads the driver and creates its buffers (host thread). The stream isn't running yet.
fn open_on_host(config: &StreamConfig, drivers: &[Registered]) -> AudioResult<StreamInfo> {
    if is_loaded() {
        return Err(AudioError::Busy(
            "another ASIO stream is open (ASIO runs one driver at a time)".into(),
        ));
    }
    let registered = chosen(config, drivers)?;
    let driver = Driver::load(registered.clsid, &registered.name)?;
    let (device_inputs, device_outputs) = driver
        .channels()
        .map_err(|status| driver::error("reading the driver's channels", status))?;

    let current = driver.sample_rate().unwrap_or(0);
    let rate = config.sample_rate;
    if rate != current {
        if !driver.can_sample_rate(rate) {
            return Err(AudioError::Unsupported(format!(
                "{} at {rate} Hz",
                registered.name
            )));
        }
        driver
            .set_sample_rate(rate)
            .map_err(|status| driver::error("setting the driver's rate", status))?;
    }
    let sizes = driver
        .buffer_sizes()
        .map_err(|status| driver::error("reading the driver's buffer sizes", status))?;
    let frames = sizes.choose(config.period);

    let inputs = config.input_channels.min(device_inputs);
    let outputs = config.output_channels.min(device_outputs);
    if inputs + outputs == 0 {
        return Err(AudioError::Unsupported(format!(
            "{} has no channels to open",
            registered.name
        )));
    }
    let sides = (0..inputs)
        .map(|channel| (channel, true))
        .chain((0..outputs).map(|channel| (channel, false)));
    let mut buffers = Vec::new();
    let mut formats = Vec::new();
    for (channel, input) in sides {
        let info = driver
            .channel_info(channel, input)
            .map_err(|status| driver::error("reading a channel's format", status))?;
        let format = driver::sample_format(info.sample_type).ok_or_else(|| {
            AudioError::Unsupported(format!(
                "{}'s sample type {}",
                registered.name, info.sample_type
            ))
        })?;
        formats.push(format);
        buffers.push(BufferInfo {
            is_input: i32::from(input),
            channel: channel as i32,
            buffers: [std::ptr::null_mut(); 2],
        });
    }
    driver
        .create_buffers(&mut buffers, frames, &CALLBACKS)
        .map_err(|status| driver::error("creating the driver's buffers", status))?;
    // The buffer switch reads and writes both halves of every buffer without asking again.
    if !sys::every_half_is_set(&buffers) {
        driver.dispose_buffers();
        return Err(AudioError::Os {
            context: format!(
                "creating {}'s buffers (it reported success without a buffer for every channel)",
                registered.name
            ),
            code: i64::from(sys::OK),
        });
    }
    let (input_latency, output_latency) = driver.latencies();
    let frames = frames as usize;
    let running = Box::new(Running {
        driver: driver.as_ptr(),
        buffers,
        formats,
        inputs: inputs as usize,
        frames,
        period_ns: frames as u64 * 1_000_000_000 / u64::from(rate.max(1)),
        output_ready: driver.supports_output_ready(),
        audio: UnsafeCell::new(Audio {
            callback: None,
            input: vec![vec![0.0; frames]; inputs as usize],
            output: vec![vec![0.0; frames]; outputs as usize],
            position: 0,
        }),
    });
    LOADED.set(Some(Loaded { driver, running }));
    Ok(StreamInfo {
        api: AudioApi::Asio,
        input_device: (inputs > 0).then(|| registered.id.clone()),
        output_device: (outputs > 0).then(|| registered.id.clone()),
        sample_rate: rate,
        period: frames as u32,
        input_channels: inputs,
        output_channels: outputs,
        input_latency,
        output_latency,
        share_mode: None,
        joined_devices: false,
        unsynced_devices: false,
    })
}

/// Hands the callback to the loaded stream and starts the driver (host thread). On
/// failure the driver is unloaded and the callback comes back.
fn start_on_host(
    callback: Box<dyn DuplexCallback>,
) -> Result<(), (AudioError, Box<dyn DuplexCallback>)> {
    let started = LOADED.with_borrow_mut(|loaded| {
        let Some(loaded) = loaded.as_mut() else {
            return Err(callback);
        };
        // SAFETY: not published yet: nothing else touches the state.
        unsafe { (*loaded.running.audio.get()).callback = Some(callback) };
        RUNNING.store(
            &*loaded.running as *const Running as *mut Running,
            Ordering::SeqCst,
        );
        Ok(loaded.driver.start())
    });
    let started = match started {
        Ok(started) => started,
        Err(callback) => {
            return Err((
                AudioError::Unsupported("no ASIO driver is loaded".into()),
                callback,
            ));
        }
    };
    started.map_err(|status| {
        // The callback went into the stream; closing hands it back.
        let callback = close_on_host().unwrap_or_else(|| Box::new(Lost));
        (driver::error("starting the driver", status), callback)
    })
}

/// Stops and unloads the driver (host thread), returning the callback it had.
fn close_on_host() -> Option<Box<dyn DuplexCallback>> {
    let loaded = LOADED.take()?;
    // Once `stop` returns the driver makes no more buffer switches; the handshake covers a
    // driver that does.
    loaded.driver.stop();
    RUNNING.store(std::ptr::null_mut(), Ordering::SeqCst);
    while IN_SWITCH.load(Ordering::SeqCst) {
        std::thread::yield_now();
    }
    loaded.driver.dispose_buffers();
    let Loaded { driver, running } = loaded;
    drop(driver);
    running.audio.into_inner().callback
}

/// Opens a stream on the host thread, calling `prepare` here, on the caller's thread.
pub(super) fn open(
    config: &StreamConfig,
    mut callback: Box<dyn DuplexCallback>,
    events: EventSink,
    drivers: Vec<Registered>,
) -> Result<Box<dyn Stream>, OpenError> {
    let opening = config.clone();
    let info = match host::call(move || open_on_host(&opening, &drivers)) {
        Ok(Ok(info)) => info,
        Ok(Err(error)) | Err(error) => return Err((error, callback)),
    };
    let xruns_at_start = XRUNS.load(Ordering::Relaxed);
    NOTICES.store(0, Ordering::Relaxed);
    let Some(notice_event) = notice_event() else {
        host::call(close_on_host).ok();
        return Err((
            AudioError::Os {
                context: "creating the ASIO notice event".into(),
                code: -1,
            },
            callback,
        ));
    };
    let notifier = match Notifier::start(
        notice_event,
        events,
        info.output_device.clone().or(info.input_device.clone()),
    ) {
        Ok(notifier) => notifier,
        Err(error) => {
            host::call(close_on_host).ok();
            return Err((error, callback));
        }
    };
    callback.prepare(&info);
    match host::call(move || start_on_host(callback)) {
        Ok(Ok(())) => Ok(Box::new(AsioStream {
            info,
            xruns_at_start,
            notifier,
            open: true,
        })),
        Ok(Err((error, callback))) => Err((error, callback)),
        // The host thread died with the callback.
        Err(error) => Err((error, Box::new(Lost))),
    }
}

struct AsioStream {
    info: StreamInfo,
    xruns_at_start: u64,
    notifier: Notifier,
    open: bool,
}

impl AsioStream {
    fn close_driver(&mut self) -> Option<Box<dyn DuplexCallback>> {
        if !std::mem::take(&mut self.open) {
            return None;
        }
        self.notifier.stop();
        match host::call(close_on_host) {
            Ok(callback) => callback,
            Err(error) => {
                log::error!("closing the ASIO stream failed: {error}");
                None
            }
        }
    }
}

impl Stream for AsioStream {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn xruns(&self) -> u64 {
        XRUNS.load(Ordering::Relaxed) - self.xruns_at_start
    }

    fn close(mut self: Box<Self>) -> Box<dyn DuplexCallback> {
        self.close_driver().unwrap_or_else(|| Box::new(Lost))
    }
}

impl Drop for AsioStream {
    fn drop(&mut self) {
        self.close_driver();
    }
}

/// Turns notices into events, on a thread of its own. Not joined when the stream closes:
/// the sink may close the stream from that thread, and the thread ends on its own once
/// told to stop.
struct Notifier {
    stop: Arc<Event>,
}

impl Notifier {
    fn start(
        notice: &'static Event,
        events: EventSink,
        device: Option<String>,
    ) -> AudioResult<Notifier> {
        let stop = Arc::new(Event::new()?);
        let thread_stop = stop.clone();
        let device = device.unwrap_or_default();
        std::thread::Builder::new()
            .name("nova asio events".into())
            .spawn(move || {
                let handles = [thread_stop.handle(), notice.handle()];
                loop {
                    // SAFETY: two live events (the notice event is never closed).
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if wait.0 != WAIT_OBJECT_0.0 + 1 {
                        return;
                    }
                    let notices = NOTICES.swap(0, Ordering::AcqRel);
                    if notices & LATENCIES != 0 {
                        log::info!(
                            "the ASIO driver's latencies changed; reopen the stream to report them"
                        );
                    }
                    if notices & RESTART != 0 {
                        events(DeviceEvent::RestartNeeded(device.clone()));
                    }
                }
            })
            .map_err(|error| AudioError::thread("the ASIO notifier thread", &error))?;
        Ok(Notifier { stop })
    }

    fn stop(&self) {
        self.stop.set();
    }
}
