//! A stream: a client with a port per channel, its process callback, and the monitor that
//! reports the server going away, switching rate, or the device's ports disappearing.

use std::ffi::{CString, c_int, c_void};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use nova_format_runtime::guard;

use super::MAX_PERIOD;
use super::client::{Client, Notifications, client_of};
use super::devices::{list_devices, resolve};
use super::ffi::*;
use crate::linux::{Monitor, StreamEnd, c_string};
use crate::{
    AudioApi, AudioError, AudioResult, BlockTime, DeviceEvent, DuplexBlock, DuplexCallback,
    EventSink, OpenError, Stream, StreamConfig, StreamInfo, host_time_ns, pieces,
};

/// What the process callback owns.
pub(super) struct Process {
    jack: &'static Jack,
    inputs: Vec<NonNull<RawPort>>,
    outputs: Vec<NonNull<RawPort>>,
    input: Vec<Vec<f32>>,
    output: Vec<Vec<f32>>,
    period: usize,
    nanos_per_frame: f64,
    position: u64,
    callback: Option<Box<dyn DuplexCallback>>,
    notifications: Arc<Notifications>,
}

// SAFETY: the port handles are JACK's, usable from any thread; the process callback and
// the stream never use the `Process` at the same time (activation separates them).
unsafe impl Send for Process {}

impl Process {
    fn new(jack: &'static Jack, callback: Box<dyn DuplexCallback>) -> Self {
        Self {
            jack,
            inputs: Vec::new(),
            outputs: Vec::new(),
            input: Vec::new(),
            output: Vec::new(),
            period: 0,
            nanos_per_frame: 0.0,
            position: 0,
            callback: Some(callback),
            notifications: Arc::new(Notifications::default()),
        }
    }

    /// One server cycle, in blocks of at most the period the stream opened with (another
    /// client may have made the server's buffer larger since).
    fn run(&mut self, frames: u32) {
        // Present from `open` until `stop`, which takes it only once no cycle can be here.
        let Some(callback) = self.callback.as_mut() else {
            return;
        };
        let cycle_start = host_time_ns();
        let frames = frames as usize;
        for (done, n) in pieces(frames, self.period) {
            for (port, channel) in self.inputs.iter().zip(&mut self.input) {
                // SAFETY: our registered port, in the process callback, for this cycle's
                // frames: JACK's buffer holds `frames` samples.
                let buffer =
                    unsafe { (self.jack.jack_port_get_buffer)(port.as_ptr(), frames as u32) }
                        as *const f32;
                if buffer.is_null() {
                    channel[..n].fill(0.0);
                } else {
                    // SAFETY: as above; `done + n <= frames`.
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
                    host_time_ns: cycle_start + (done as f64 * self.nanos_per_frame) as u64,
                    sample_position: self.position,
                },
            });
            for (port, channel) in self.outputs.iter().zip(&self.output) {
                // SAFETY: as for the inputs.
                let buffer =
                    unsafe { (self.jack.jack_port_get_buffer)(port.as_ptr(), frames as u32) }
                        as *mut f32;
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

unsafe extern "C" fn process(frames: u32, arg: *mut c_void) -> c_int {
    let process = arg as *mut Process;
    // SAFETY: `arg` is the stream's `Process`, which is freed only after its client is
    // deactivated and leaked otherwise, so the field is readable here. Only that one
    // field is borrowed, and nothing writes it after `Process::new`: a stream stopping
    // without a server may be taking `callback` at this moment.
    let notifications: &Notifications = unsafe { &*std::ptr::addr_of!((*process).notifications) };
    // Counted before `stopped` is read, and `stop` sets `stopped` before it reads the
    // count (both `SeqCst`): either this cycle sees the flag and leaves the rest of the
    // `Process` alone, or `stop` sees the count and waits for the cycle.
    notifications.in_process.fetch_add(1, Ordering::SeqCst);
    if !notifications.stopped.load(Ordering::SeqCst) {
        // SAFETY: JACK runs one process callback at a time, and `stop` does not touch the
        // `Process` while a cycle that saw `stopped` clear is counted.
        let process = unsafe { &mut *process };
        // The callback has its own guard (`crate::guarded`); this one keeps a panic in the
        // framing around it out of JACK's thread, and the count below in step.
        guard("the JACK process callback", (), || process.run(frames));
    }
    notifications.in_process.fetch_sub(1, Ordering::SeqCst);
    0
}

/// The device ports a stream's inputs and outputs connect to, in channel order.
type Targets = (Vec<String>, Vec<String>);

pub(super) struct JackStream {
    info: StreamInfo,
    /// Dropped first: it reads the client.
    monitor: Option<Monitor>,
    client: Option<Client>,
    process: Option<Box<Process>>,
    notifications: Arc<Notifications>,
}

/// A client pointer the monitor reads through, while the stream keeps the client open.
pub(super) struct ClientRef(NonNull<RawClient>, &'static Jack);

// SAFETY: JACK's client calls are thread-safe; the stream drops the monitor before the
// client.
unsafe impl Send for ClientRef {}

impl JackStream {
    pub(super) fn open(
        jack: &'static Jack,
        config: &StreamConfig,
        callback: Box<dyn DuplexCallback>,
        events: EventSink,
    ) -> Result<Box<dyn Stream>, OpenError> {
        let mut process = Box::new(Process::new(jack, callback));
        let (info, client, targets) = match JackStream::prepare(jack, config, &mut process) {
            Ok(prepared) => prepared,
            // `prepare` leaves the callback where `Process::new` put it, and the client it
            // closed was never active.
            Err(error) => {
                let callback = process
                    .callback
                    .take()
                    .unwrap_or_else(|| Box::new(crate::guarded::Lost));
                return Err((error, callback));
            }
        };
        match JackStream::start(&client, &mut process, &info, &targets, events) {
            Ok(monitor) => Ok(Box::new(JackStream {
                info,
                monitor: Some(monitor),
                client: Some(client),
                notifications: process.notifications.clone(),
                process: Some(process),
            })),
            // Once activated, the client may run the `Process` until it is deactivated,
            // so the two end together, as a running stream's do.
            Err(error) => {
                let callback =
                    shut_down(client, process).unwrap_or_else(|| Box::new(crate::guarded::Lost));
                Err((error, callback))
            }
        }
    }

    /// Opens a client for `process` and registers its ports, inactive. Returns the stream's
    /// info, the client, and the device ports to connect to (inputs, then outputs).
    fn prepare(
        jack: &'static Jack,
        config: &StreamConfig,
        process: &mut Process,
    ) -> AudioResult<(StreamInfo, Client, Targets)> {
        let mut client = Client::open(jack)?;
        let rate = client.sample_rate();
        let period = client.buffer_size();
        if period == 0 || period > MAX_PERIOD {
            return Err(AudioError::Unsupported(format!(
                "the JACK server's buffer of {period} frames"
            )));
        }
        let devices = list_devices(&client);
        let (input_device, input_targets) = resolve(
            &client,
            &devices,
            &config.input_device,
            config.input_channels,
            true,
        )?;
        let (output_device, output_targets) = resolve(
            &client,
            &devices,
            &config.output_device,
            config.output_channels,
            false,
        )?;

        for index in 1..=input_targets.len() {
            process
                .inputs
                .push(client.register(&format!("in_{index}"), PORT_IS_INPUT)?);
        }
        for index in 1..=output_targets.len() {
            process
                .outputs
                .push(client.register(&format!("out_{index}"), PORT_IS_OUTPUT)?);
        }
        process.period = period as usize;
        process.nanos_per_frame = 1e9 / f64::from(rate.max(1));
        process.input = vec![vec![0.0; period as usize]; input_targets.len()];
        process.output = vec![vec![0.0; period as usize]; output_targets.len()];

        let info = StreamInfo {
            api: AudioApi::Jack,
            input_device,
            output_device,
            sample_rate: rate,
            period,
            input_channels: input_targets.len() as u32,
            output_channels: output_targets.len() as u32,
            input_latency: client.latency(&input_targets, CAPTURE_LATENCY),
            output_latency: client.latency(&output_targets, PLAYBACK_LATENCY),
            share_mode: None,
            // Whatever clients the ports connect to, the server runs them in one cycle
            // on one clock.
            joined_devices: false,
            unsynced_devices: false,
        };
        if let Some(callback) = process.callback.as_mut() {
            callback.prepare(&info);
        }
        client.notify(process.notifications.clone());
        Ok((info, client, (input_targets, output_targets)))
    }

    /// Activates the prepared client, connects its ports to `targets` and starts the
    /// monitor. On failure the client may be active: [`shut_down`] ends it.
    fn start(
        client: &Client,
        process: &mut Process,
        info: &StreamInfo,
        targets: &Targets,
        events: EventSink,
    ) -> AudioResult<Monitor> {
        let jack = client.jack;
        // SAFETY: the client is open and inactive; the `Process` is boxed by the caller, so
        // it stays put, and it outlives the client's activation (`shut_down` deactivates
        // the client before freeing it, or leaks both).
        let set = unsafe {
            (jack.jack_set_process_callback)(
                client.raw.as_ptr(),
                self::process,
                process as *mut Process as *mut c_void,
            )
        };
        if set != 0 {
            return Err(AudioError::Os {
                context: "setting the JACK process callback".into(),
                code: set.into(),
            });
        }
        client.activate()?;

        let (input_targets, output_targets) = targets;
        for (port, target) in process.inputs.iter().zip(input_targets) {
            let target = c_string(target);
            client.connect(&target, &client.port_name(*port))?;
        }
        for (port, target) in process.outputs.iter().zip(output_targets) {
            let target = c_string(target);
            client.connect(&client.port_name(*port), &target)?;
        }

        let end = StreamEnd::default();
        let watched_ports: Vec<(String, String)> = input_targets
            .iter()
            .chain(output_targets)
            .map(|port| (port.clone(), client_of(port).to_owned()))
            .collect();
        let watched = ClientRef(client.raw, jack);
        let notifications = process.notifications.clone();
        let rate = info.sample_rate;
        Monitor::spawn("nova jack stream", Duration::from_millis(100), move || {
            check_stream(&watched, &notifications, &watched_ports, rate, &end);
            end.report(&events);
            true
        })
        .map_err(|error| AudioError::thread("the JACK monitor thread", &error))
    }

    fn stop(&mut self) -> Option<Box<dyn DuplexCallback>> {
        self.monitor.take();
        let client = self.client.take()?;
        let process = self.process.take()?;
        shut_down(client, process)
    }
}

/// Ends `client`, which runs `process`, and returns the callback. A client whose server
/// has gone can't be deactivated: a cycle that arrives from then on does nothing, one
/// already running is waited out, and the client and `process` are leaked together.
fn shut_down(client: Client, mut process: Box<Process>) -> Option<Box<dyn DuplexCallback>> {
    let notifications = process.notifications.clone();
    if client.server_gone() {
        notifications.stopped.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(1);
        while notifications.in_process.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        // A cycle still running after a second (a callback stuck with its server gone)
        // keeps the callback: it is leaked with the rest, not taken from under it.
        let quiet = notifications.in_process.load(Ordering::SeqCst) == 0;
        let callback = if quiet {
            process.callback.take()
        } else {
            log::error!("a JACK cycle is still running without its server; its callback is lost");
            None
        };
        // The leaked client still names the `Process`.
        std::mem::forget(process);
        drop(client);
        return callback;
    }
    // SAFETY: the client is open and its server answers; no process callback runs once
    // this returns (an inactive client is left as it is).
    unsafe { (client.jack.jack_deactivate)(client.raw.as_ptr()) };
    drop(client);
    process.callback.take()
}

/// What the stream's monitor checks each tick: the server shutting down or changing
/// rate, and the device ports still being there.
fn check_stream(
    client: &ClientRef,
    notifications: &Notifications,
    targets: &[(String, String)],
    rate: u32,
    end: &StreamEnd,
) {
    if notifications.shut_down.load(Ordering::Acquire) {
        let device = targets
            .first()
            .map_or("JACK", |(_, device)| device.as_str());
        end.end(DeviceEvent::DeviceLost(device.to_owned()));
        return;
    }
    let now = notifications.rate.load(Ordering::Acquire);
    if now != rate {
        end.end(DeviceEvent::RestartNeeded(format!(
            "the JACK server now runs at {now} Hz"
        )));
    }
    if notifications.graph_changed.swap(false, Ordering::AcqRel) {
        let ClientRef(raw, jack) = client;
        for (port, device) in targets {
            let Ok(name) = CString::new(port.as_str()) else {
                continue;
            };
            // SAFETY: the stream's client, open while its monitor runs.
            if unsafe { (jack.jack_port_by_name)(raw.as_ptr(), name.as_ptr()) }.is_null() {
                end.end(DeviceEvent::DeviceLost(device.clone()));
                return;
            }
        }
    }
}

impl Stream for JackStream {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn xruns(&self) -> u64 {
        self.notifications.xruns.load(Ordering::Relaxed)
    }

    fn close(mut self: Box<Self>) -> Box<dyn DuplexCallback> {
        self.stop()
            .unwrap_or_else(|| Box::new(crate::guarded::Lost))
    }
}

impl Drop for JackStream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;

    use super::*;
    use crate::AudioBackend;
    use crate::linux::jack::{JackBackend, is_running};

    /// Where libjack is installed (no server needed: a stream with no ports calls nothing
    /// of JACK's in its cycle).
    #[test]
    fn a_cycle_that_arrives_after_a_serverless_stop_does_not_reach_the_callback() {
        let Ok(jack) = Jack::get() else {
            return;
        };
        struct Count(Arc<AtomicU32>);
        impl DuplexCallback for Count {
            fn prepare(&mut self, _info: &StreamInfo) {}
            fn process(&mut self, _block: DuplexBlock<'_>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let blocks = Arc::new(AtomicU32::new(0));
        let mut state = Box::new(Process::new(jack, Box::new(Count(blocks.clone()))));
        state.period = 64;
        let arg = &mut *state as *mut Process as *mut c_void;
        // SAFETY: `arg` is a live `Process`, as JACK would pass it.
        unsafe { process(64, arg) };
        assert_eq!(blocks.load(Ordering::Relaxed), 1);

        state.notifications.stopped.store(true, Ordering::SeqCst);
        // SAFETY: as above.
        unsafe { process(64, arg) };
        assert_eq!(blocks.load(Ordering::Relaxed), 1);
        assert_eq!(state.notifications.in_process.load(Ordering::SeqCst), 0);
    }

    /// Against a running server (`jackd -r -d dummy` will do): lists `system`, runs a
    /// duplex stream for a second, and gets the callback back.
    #[test]
    #[ignore = "needs a running JACK server"]
    fn a_duplex_stream_runs_on_a_jack_server() {
        struct Count {
            blocks: u64,
            frames: u64,
            prepared: Option<StreamInfo>,
        }
        impl DuplexCallback for Count {
            fn prepare(&mut self, info: &StreamInfo) {
                self.prepared = Some(info.clone());
            }
            fn process(&mut self, block: DuplexBlock<'_>) {
                assert!(
                    block
                        .output
                        .iter()
                        .all(|c| c[..block.frames].iter().all(|s| *s == 0.0))
                );
                assert_eq!(block.time.sample_position, self.frames);
                self.blocks += 1;
                self.frames += block.frames as u64;
            }
        }
        let backend = JackBackend::new().expect("libjack");
        assert!(is_running(), "no JACK server");
        let devices = backend.devices().unwrap();
        let system = devices
            .iter()
            .find(|d| d.id == "system")
            .expect("a system device");
        assert!(system.is_default_output, "{devices:?}");
        let config = StreamConfig {
            input_device: None,
            output_device: Some("system".into()),
            sample_rate: 48_000,
            period: 256,
            input_channels: 2,
            output_channels: 2,
            share_mode: Default::default(),
            client_name: None,
        };
        let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink: EventSink = {
            let events = events.clone();
            Arc::new(move |event| events.lock().push(event))
        };
        let watch = backend.watch(sink.clone()).unwrap();
        let stream = backend
            .open(
                &config,
                Box::new(Count {
                    blocks: 0,
                    frames: 0,
                    prepared: None,
                }),
                sink,
            )
            .map_err(|(error, _)| error)
            .unwrap();
        let info = stream.info().clone();
        assert_eq!((info.input_channels, info.output_channels), (2, 2));
        assert_eq!(info.input_device.as_deref(), Some("system"));
        std::thread::sleep(Duration::from_secs(1));
        let count = crate::downcast_callback::<Count>(stream.close()).unwrap();
        drop(watch);
        assert_eq!(count.prepared.as_ref(), Some(&info));
        let expected = u64::from(info.sample_rate);
        assert!(
            count.frames > expected / 2 && count.frames < expected * 2,
            "{} frames in a second at {} Hz",
            count.frames,
            info.sample_rate
        );
        eprintln!(
            "JACK: {info:?}, {} blocks, events {:?}",
            count.blocks,
            events.lock()
        );
    }
}
