//! A stream: a filter with a DSP port per channel, linked to the devices' ports, and its
//! process callback.

use std::cell::UnsafeCell;
use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nova_format_runtime::guard;
use parking_lot::Mutex;

use super::ffi::*;
use super::registry::{Connection, Locked, StreamUse, Target, resolve};
use super::{SERVER_TIMEOUT, unavailable};
use crate::linux::{Monitor, StreamEnd, app_name};
use crate::{
    AudioApi, AudioError, AudioResult, BlockTime, DeviceEvent, DuplexBlock, DuplexCallback,
    EventSink, OpenError, Stream, StreamConfig, StreamInfo, pieces,
};

/// What the filter's loop-thread events and process callback share with the stream.
#[derive(Default)]
pub(super) struct FilterStatus {
    /// Cleared before the filter is destroyed; the process callback does nothing after.
    active: AtomicBool,
    in_process: AtomicU32,
    /// The callback, handed to the process thread once prepared.
    incoming: AtomicPtr<Box<dyn DuplexCallback>>,
    /// The graph's rate in the latest cycle, and the stream's once settled (0 until then).
    seen_rate: AtomicU32,
    rate: AtomicU32,
    /// A rate the graph switched to under the stream.
    rate_changed: AtomicU32,
    xruns: AtomicU64,
    /// The filter's error state, set on the loop thread.
    error: Mutex<Option<String>>,
    pub(super) end: StreamEnd,
}

/// What only the process callback touches, while the filter is active.
struct Process {
    pw: &'static PipeWire,
    inputs: Vec<*mut c_void>,
    outputs: Vec<*mut c_void>,
    input_buffers: Vec<*const f32>,
    output_buffers: Vec<*mut f32>,
    input: Vec<Vec<f32>>,
    output: Vec<Vec<f32>>,
    period: usize,
    position: u64,
    last_clock: Option<(u64, u64)>,
    /// Still in the box it was handed over in: unboxing would free on the process thread.
    callback: Option<Box<Box<dyn DuplexCallback>>>,
}

/// The filter listener's data.
struct FilterData {
    status: Arc<FilterStatus>,
    process: UnsafeCell<Process>,
}

static FILTER_EVENTS: FilterEvents = FilterEvents {
    version: 1,
    destroy: None,
    state_changed: Some(filter_state_changed),
    io_changed: None,
    param_changed: None,
    add_buffer: None,
    remove_buffer: None,
    process: Some(filter_process),
    drained: None,
    command: None,
};

unsafe extern "C" fn filter_state_changed(
    data: *mut c_void,
    _old: c_int,
    state: c_int,
    error: *const c_char,
) {
    // SAFETY: `data` is the stream's `FilterData`, alive until the filter is destroyed;
    // the error is NUL-terminated or null. Only `status` is touched off the process thread.
    let status = unsafe { &(*(data as *const FilterData)).status };
    guard("the PipeWire filter's state callback", (), || {
        if state == FILTER_STATE_ERROR {
            // SAFETY: as above.
            let error = unsafe { text(error) };
            log::warn!("the PipeWire stream failed: {error}");
            *status.error.lock() = Some(error);
        }
    });
}

unsafe extern "C" fn filter_process(data: *mut c_void, position: *const IoClock) {
    // SAFETY: as `filter_state_changed`.
    let data = unsafe { &*(data as *const FilterData) };
    let status = &data.status;
    status.in_process.fetch_add(1, Ordering::SeqCst);
    if status.active.load(Ordering::SeqCst) {
        // SAFETY: the position (an `spa_io_position`, which starts with its clock) is
        // valid for the cycle; `process` is only touched here while the filter is active.
        let (clock, process) = unsafe { (position.as_ref(), &mut *data.process.get()) };
        if let Some(clock) = clock {
            // The callback has its own guard (`crate::guarded`); this one keeps a panic in
            // the framing around it out of PipeWire's thread, and the count below in step.
            guard("the PipeWire process callback", (), || {
                process.run(clock, status);
            });
        }
    }
    status.in_process.fetch_sub(1, Ordering::SeqCst);
}

impl Process {
    fn run(&mut self, clock: &IoClock, status: &FilterStatus) {
        let frames = clock.duration as usize;
        let rate = clock.rate_denom;
        status.seen_rate.store(rate, Ordering::Release);
        // The position moves on by the duration each cycle; a jump is a cycle the graph
        // skipped.
        if let Some((position, duration)) = self.last_clock
            && clock.position != position + duration
        {
            status.xruns.fetch_add(1, Ordering::Relaxed);
        }
        self.last_clock = Some((clock.position, clock.duration));
        let stream_rate = status.rate.load(Ordering::Acquire);
        if stream_rate != 0 && rate != stream_rate {
            status.rate_changed.store(rate, Ordering::Release);
        }
        if self.callback.is_none() {
            let incoming = status.incoming.swap(std::ptr::null_mut(), Ordering::AcqRel);
            if !incoming.is_null() {
                // SAFETY: `incoming` came from `Box::into_raw` in `PipeWireStream::open`,
                // and the swap to null above makes this the only place that takes it.
                self.callback = Some(unsafe { Box::from_raw(incoming) });
            }
        }

        // Every port's buffer every cycle, used or not: an input port whose buffers aren't
        // taken runs out of them.
        for (port, buffer) in self.inputs.iter().zip(&mut self.input_buffers) {
            // SAFETY: our port, in the process callback.
            *buffer =
                unsafe { (self.pw.pw_filter_get_dsp_buffer)(*port, frames as u32) } as *const f32;
        }
        for (port, buffer) in self.outputs.iter().zip(&mut self.output_buffers) {
            // SAFETY: as above.
            *buffer =
                unsafe { (self.pw.pw_filter_get_dsp_buffer)(*port, frames as u32) } as *mut f32;
        }
        let Some(callback) = self.callback.as_mut() else {
            for &buffer in &self.output_buffers {
                if !buffer.is_null() {
                    // SAFETY: a DSP buffer of `frames` samples.
                    unsafe { std::slice::from_raw_parts_mut(buffer, frames) }.fill(0.0);
                }
            }
            return;
        };
        let nanos_per_frame = 1e9 / f64::from(rate.max(1));
        for (done, n) in pieces(frames, self.period) {
            for (&buffer, channel) in self.input_buffers.iter().zip(&mut self.input) {
                if buffer.is_null() {
                    channel[..n].fill(0.0);
                } else {
                    // SAFETY: a DSP buffer of `frames` samples; `done + n <= frames`.
                    channel[..n].copy_from_slice(unsafe {
                        std::slice::from_raw_parts(buffer.add(done), n)
                    });
                }
            }
            for channel in &mut self.output {
                channel[..n].fill(0.0);
            }
            callback.process(DuplexBlock {
                frames: n,
                input: &self.input,
                output: &mut self.output,
                time: BlockTime {
                    host_time_ns: clock.nsec + (done as f64 * nanos_per_frame) as u64,
                    sample_position: self.position,
                },
            });
            for (&buffer, channel) in self.output_buffers.iter().zip(&self.output) {
                if !buffer.is_null() {
                    // SAFETY: as for the inputs.
                    unsafe { std::slice::from_raw_parts_mut(buffer.add(done), n) }
                        .copy_from_slice(&channel[..n]);
                }
            }
            self.position += n as u64;
        }
    }
}

pub(super) struct PipeWireStream {
    info: StreamInfo,
    connection: Arc<Connection>,
    filter: NonNull<Filter>,
    links: Vec<NonNull<Proxy>>,
    /// Kept until the filter is destroyed: the filter's listener points at both.
    _hook: OwnedHook,
    data: Box<FilterData>,
    monitor: Option<Monitor>,
    closed: bool,
}

// SAFETY: the filter and proxies are used only under the thread loop's lock.
unsafe impl Send for PipeWireStream {}

impl PipeWireStream {
    pub(super) fn open(
        connection: Arc<Connection>,
        config: &StreamConfig,
        callback: Box<dyn DuplexCallback>,
        events: EventSink,
    ) -> Result<Box<dyn Stream>, OpenError> {
        let pw = connection.pw;
        let locked = Locked::new(&connection);
        let (input, output, clock) = {
            let state = locked.state();
            let input = resolve(&state, &config.input_device, config.input_channels, true);
            let output = resolve(&state, &config.output_device, config.output_channels, false);
            match (input, output) {
                (Ok(input), Ok(output)) => (input, output, state.clock()),
                (Err(error), _) | (_, Err(error)) => return Err((error, callback)),
            }
        };
        if input.ports.is_empty() && output.ports.is_empty() {
            return Err((
                AudioError::Unsupported("a stream with no channels".into()),
                callback,
            ));
        }
        let rate = config.sample_rate;
        let period = config
            .period
            .clamp(clock.min_quantum, clock.max_quantum.max(clock.min_quantum));

        let name = app_name();
        let category = match (input.ports.is_empty(), output.ports.is_empty()) {
            (false, false) => "Duplex",
            (true, _) => "Playback",
            (_, true) => "Capture",
        };
        let latency = format!("{period}/{rate}");
        let node_rate = format!("1/{rate}");
        let filter = with_dict(
            &[
                ("media.type", "Audio"),
                ("media.category", category),
                ("media.role", "Production"),
                ("node.name", &name),
                ("node.latency", &latency),
                ("node.rate", &node_rate),
                ("node.autoconnect", "false"),
            ],
            // SAFETY: the core is live and the thread loop's lock is held (`locked`);
            // `dict` and `c_name` are alive for the calls, and the filter takes over the
            // properties made from `dict`.
            |dict| unsafe {
                let c_name = CString::new(name.as_str()).unwrap_or_default();
                (pw.pw_filter_new)(
                    connection.core.as_ptr(),
                    c_name.as_ptr(),
                    (pw.pw_properties_new_dict)(dict),
                )
            },
        );
        let Some(filter) = NonNull::new(filter) else {
            return Err((
                AudioError::Os {
                    context: "making the PipeWire filter".into(),
                    code: -1,
                },
                callback,
            ));
        };

        let status = Arc::new(FilterStatus::default());
        let mut data = Box::new(FilterData {
            status: status.clone(),
            process: UnsafeCell::new(Process {
                pw,
                inputs: Vec::new(),
                outputs: Vec::new(),
                input_buffers: vec![std::ptr::null(); input.ports.len()],
                output_buffers: vec![std::ptr::null_mut(); output.ports.len()],
                input: vec![vec![0.0; period as usize]; input.ports.len()],
                output: vec![vec![0.0; period as usize]; output.ports.len()],
                period: period as usize,
                position: 0,
                last_clock: None,
                callback: None,
            }),
        });
        let hook = OwnedHook::new();
        // SAFETY: the new filter, and a hook and data on the heap that live until it is
        // destroyed.
        unsafe {
            (pw.pw_filter_add_listener)(
                filter.as_ptr(),
                hook.as_ptr(),
                &FILTER_EVENTS,
                data.as_mut() as *mut FilterData as *mut c_void,
            )
        };
        let mut stream = PipeWireStream {
            info: StreamInfo {
                api: AudioApi::PipeWire,
                input_device: input.device.clone(),
                output_device: output.device.clone(),
                sample_rate: rate,
                period,
                input_channels: input.ports.len() as u32,
                output_channels: output.ports.len() as u32,
                input_latency: 0,
                output_latency: 0,
                share_mode: None,
                // Whatever nodes the ports link to, the graph runs them in one cycle on
                // one clock.
                joined_devices: false,
                unsynced_devices: false,
            },
            connection: connection.clone(),
            filter,
            links: Vec::new(),
            _hook: hook,
            data,
            monitor: None,
            closed: false,
        };
        let started = stream.start(&locked, &input, &output);
        drop(locked);
        if let Err(error) = started {
            stream.stop();
            return Err((error, callback));
        }

        // The rate the graph runs the stream at: the one asked for where the graph could
        // switch to it, else the graph's. The first cycles tell.
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut first_seen = None;
        while Instant::now() < deadline {
            let seen = status.seen_rate.load(Ordering::Acquire);
            if seen == rate {
                break;
            }
            if seen != 0
                && *first_seen.get_or_insert_with(Instant::now) + Duration::from_millis(300)
                    < Instant::now()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if let Some(error) = status.error.lock().clone() {
            stream.stop();
            return Err((
                AudioError::Unsupported(format!("PipeWire refused the stream: {error}")),
                callback,
            ));
        }
        let seen = status.seen_rate.load(Ordering::Acquire);
        if seen != 0 {
            stream.info.sample_rate = seen;
        }
        status
            .rate
            .store(stream.info.sample_rate, Ordering::Release);

        let mut callback = callback;
        callback.prepare(&stream.info);
        status
            .incoming
            .store(Box::into_raw(Box::new(callback)), Ordering::Release);

        let device = stream
            .info
            .output_device
            .clone()
            .or_else(|| stream.info.input_device.clone())
            .unwrap_or_default();
        let monitor = {
            Monitor::spawn(
                "nova pipewire stream",
                Duration::from_millis(100),
                move || {
                    if status.error.lock().is_some() {
                        status.end.end(DeviceEvent::DeviceLost(device.clone()));
                    }
                    let rate = status.rate_changed.load(Ordering::Acquire);
                    if rate != 0 {
                        status.end.end(DeviceEvent::RestartNeeded(format!(
                            "PipeWire now runs at {rate} Hz"
                        )));
                    }
                    status.end.report(&events);
                    true
                },
            )
        };
        match monitor {
            Ok(monitor) => {
                stream.monitor = Some(monitor);
                Ok(Box::new(stream))
            }
            Err(error) => {
                let callback = stream
                    .stop()
                    .unwrap_or_else(|| Box::new(crate::guarded::Lost));
                Err((
                    AudioError::thread("the PipeWire monitor thread", &error),
                    callback,
                ))
            }
        }
    }

    /// Adds the ports, connects the filter and links it to the devices.
    fn start(&mut self, locked: &Locked<'_>, input: &Target, output: &Target) -> AudioResult<()> {
        let pw = self.connection.pw;
        let process = self.data.process.get_mut();
        for (direction, count, prefix) in [
            (DIRECTION_INPUT, input.ports.len(), "in"),
            (DIRECTION_OUTPUT, output.ports.len(), "out"),
        ] {
            for index in 1..=count {
                let port_name = format!("{prefix}_{index}");
                let props = [
                    ("format.dsp", "32 bit float mono audio"),
                    ("port.name", port_name.as_str()),
                ];
                // SAFETY: our filter under the lock; the properties are taken over by it.
                let port = with_dict(&props, |dict| unsafe {
                    (pw.pw_filter_add_port)(
                        self.filter.as_ptr(),
                        direction,
                        FILTER_PORT_FLAG_MAP_BUFFERS,
                        size_of::<u32>(),
                        (pw.pw_properties_new_dict)(dict),
                        std::ptr::null_mut(),
                        0,
                    )
                });
                if port.is_null() {
                    return Err(AudioError::Os {
                        context: format!("adding the PipeWire port {port_name}"),
                        code: -1,
                    });
                }
                if direction == DIRECTION_INPUT {
                    process.inputs.push(port);
                } else {
                    process.outputs.push(port);
                }
            }
        }
        self.data.status.active.store(true, Ordering::SeqCst);
        // SAFETY: our filter under the lock; no format params (DSP ports).
        let result = unsafe {
            (pw.pw_filter_connect)(
                self.filter.as_ptr(),
                FILTER_FLAG_RT_PROCESS,
                std::ptr::null_mut(),
                0,
            )
        };
        if result < 0 {
            return Err(AudioError::Os {
                context: "connecting the PipeWire filter".into(),
                code: result.into(),
            });
        }

        // The filter's node and its ports in the registry, which links need.
        let node_id = || {
            // SAFETY: our filter under the lock.
            unsafe { (pw.pw_filter_get_node_id)(self.filter.as_ptr()) }
        };
        let status = &self.data.status;
        let ports = input.ports.len() + output.ports.len();
        let ready = locked.wait_for(SERVER_TIMEOUT, |locked| {
            status.error.lock().is_some() || {
                let node = node_id();
                node != ID_INVALID
                    && locked
                        .state()
                        .ports
                        .values()
                        .filter(|p| p.node == node)
                        .count()
                        == ports
            }
        });
        if let Some(error) = status.error.lock().clone() {
            return Err(AudioError::Unsupported(format!(
                "PipeWire refused the stream: {error}"
            )));
        }
        if !ready {
            return Err(unavailable("the stream did not appear in PipeWire"));
        }
        let node = node_id();
        let (own_inputs, own_outputs): (Vec<u32>, Vec<u32>) = {
            let state = locked.state();
            (
                state
                    .ports_of(node, false)
                    .iter()
                    .map(|(id, _)| *id)
                    .collect(),
                state
                    .ports_of(node, true)
                    .iter()
                    .map(|(id, _)| *id)
                    .collect(),
            )
        };

        let link =
            |out_node: u32, out_port: u32, in_node: u32, in_port: u32| -> Option<NonNull<Proxy>> {
                let ids = [out_node, out_port, in_node, in_port].map(|id| id.to_string());
                with_dict(
                    &[
                        ("link.output.node", &ids[0]),
                        ("link.output.port", &ids[1]),
                        ("link.input.node", &ids[2]),
                        ("link.input.port", &ids[3]),
                        ("object.linger", "false"),
                    ],
                    // SAFETY: the core is live and the thread loop's lock is held
                    // (`locked`); `create_object` copies the properties in `dict`, which
                    // is alive for the call.
                    |dict| unsafe {
                        let (core, object) =
                            methods::<CoreMethods>(self.connection.core.as_ptr() as *mut c_void);
                        NonNull::new((core.create_object)(
                            object,
                            c"link-factory".as_ptr(),
                            TYPE_LINK.as_ptr(),
                            VERSION_LINK,
                            dict,
                            0,
                        ))
                    },
                )
            };
        let pairs = input
            .ports
            .iter()
            .zip(&own_inputs)
            .map(|(&device_port, &own)| (input.node, device_port, node, own))
            .chain(
                output
                    .ports
                    .iter()
                    .zip(&own_outputs)
                    .map(|(&device_port, &own)| (node, own, output.node, device_port)),
            );
        for (out_node, out_port, in_node, in_port) in pairs {
            let proxy = link(out_node, out_port, in_node, in_port)
                .ok_or_else(|| unavailable("PipeWire could not make a link"))?;
            self.links.push(proxy);
        }
        locked.sync();
        // SAFETY: our link proxies, under the lock.
        let link_ids: Vec<u32> = self
            .links
            .iter()
            .map(|p| unsafe { (pw.pw_proxy_get_id)(p.as_ptr()) })
            .collect();
        let mut state = locked.state();
        if let Some((_, message)) = state.errors.iter().find(|(id, _)| link_ids.contains(id)) {
            return Err(AudioError::Unsupported(format!(
                "PipeWire could not link the stream: {message}"
            )));
        }
        state.errors.clear();
        let mut globals: Vec<u32> = vec![node];
        globals.extend(own_inputs.iter().chain(&own_outputs));
        globals.extend(input.ports.iter().chain(&output.ports));
        globals.extend([input.node, output.node].into_iter().filter(|&n| n != 0));
        state.streams.push(StreamUse {
            globals,
            device: output
                .device
                .clone()
                .or_else(|| input.device.clone())
                .unwrap_or_default(),
            status: Arc::downgrade(status),
        });
        Ok(())
    }

    /// Takes the stream down and returns the callback.
    fn stop(&mut self) -> Option<Box<dyn DuplexCallback>> {
        if std::mem::replace(&mut self.closed, true) {
            return None;
        }
        self.monitor.take();
        let pw = self.connection.pw;
        let status = &self.data.status;
        // No process call does anything once this is seen, and none is running after.
        status.active.store(false, Ordering::SeqCst);
        while status.in_process.load(Ordering::SeqCst) > 0 {
            std::thread::yield_now();
        }
        {
            let _locked = Locked::new(&self.connection);
            // SAFETY: our proxies and filter, destroyed once under the lock.
            unsafe {
                for link in self.links.drain(..) {
                    (pw.pw_proxy_destroy)(link.as_ptr());
                }
                (pw.pw_filter_destroy)(self.filter.as_ptr());
            }
        }
        let incoming = status.incoming.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !incoming.is_null() {
            // SAFETY: `incoming` came from `Box::into_raw` in `open`, and the swap to null
            // above took it before the process thread did.
            return Some(*unsafe { Box::from_raw(incoming) });
        }
        self.data
            .process
            .get_mut()
            .callback
            .take()
            .map(|boxed| *boxed)
    }
}

impl Stream for PipeWireStream {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn xruns(&self) -> u64 {
        self.data.status.xruns.load(Ordering::Relaxed)
    }

    fn close(mut self: Box<Self>) -> Box<dyn DuplexCallback> {
        self.stop()
            .unwrap_or_else(|| Box::new(crate::guarded::Lost))
    }
}

impl Drop for PipeWireStream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::pipewire::{PipeWireBackend, is_running};
    use crate::{AudioBackend, EventSink};

    /// Against a running server with a session manager and the null devices
    /// `nova-test-sink` (`Audio/Sink`) and `nova-test-source` (`Audio/Source/Virtual`):
    /// runs a duplex stream for a second and gets the callback back.
    #[test]
    #[ignore = "needs a running PipeWire server with test devices"]
    fn a_duplex_stream_runs_on_a_pipewire_server() {
        struct Count {
            frames: u64,
            prepared: Option<StreamInfo>,
        }
        impl DuplexCallback for Count {
            fn prepare(&mut self, info: &StreamInfo) {
                self.prepared = Some(info.clone());
            }
            fn process(&mut self, block: DuplexBlock<'_>) {
                assert!(block.frames <= self.prepared.as_ref().unwrap().period as usize);
                assert_eq!(block.time.sample_position, self.frames);
                self.frames += block.frames as u64;
            }
        }
        let backend = PipeWireBackend::new().expect("libpipewire");
        assert!(is_running(), "no PipeWire server");
        let devices = backend.devices().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink: EventSink = {
            let events = events.clone();
            Arc::new(move |event| events.lock().push(event))
        };
        let watch = backend.watch(sink.clone()).unwrap();
        let config = StreamConfig {
            input_device: Some("nova-test-source".into()),
            output_device: Some("nova-test-sink".into()),
            sample_rate: 48_000,
            period: 256,
            input_channels: 2,
            output_channels: 2,
            share_mode: Default::default(),
            client_name: None,
        };
        let stream = backend
            .open(
                &config,
                Box::new(Count {
                    frames: 0,
                    prepared: None,
                }),
                sink,
            )
            .map_err(|(error, _)| error)
            .unwrap();
        let info = stream.info().clone();
        std::thread::sleep(Duration::from_secs(1));
        let xruns = stream.xruns();
        let count = crate::downcast_callback::<Count>(stream.close()).unwrap();
        drop(watch);
        eprintln!(
            "PipeWire: {info:?}, {} frames, {xruns} xruns, events {:?}",
            count.frames,
            events.lock()
        );
        let channels = |id: &str, input: bool| {
            let device = devices.iter().find(|d| d.id == id).expect("listed");
            if input {
                device.input_channels
            } else {
                device.output_channels
            }
            .min(2)
        };
        assert_eq!(
            (info.input_channels, info.output_channels),
            (
                channels("nova-test-source", true),
                channels("nova-test-sink", false)
            )
        );
        assert_eq!(count.prepared.as_ref(), Some(&info));
        let expected = u64::from(info.sample_rate);
        assert!(count.frames > expected / 2 && count.frames < expected * 2);
    }
}
