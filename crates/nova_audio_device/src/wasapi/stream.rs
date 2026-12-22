//! A WASAPI stream: one audio thread that owns every COM object of the stream, waits for
//! the endpoints' events and calls the callback.
//!
//! The output drives: at each of its events the input's packets are read first, into an
//! [`InputJoin`], then as many blocks are rendered as the output has room for. An input
//! on the output's device (the same device instance, so the same clock) passes through
//! the join untouched; one on another device is drift-corrected and the stream reports
//! `joined_devices`. An exclusive input has a buffer of one period, so its own event is
//! waited on too and drained as soon as it fires. With no output, the input's events drive
//! and each packet goes to the callback as it is.
//!
//! The thread opens the endpoints and hands the stream's [`StreamInfo`] back to `open`,
//! which calls `prepare` on its own thread before sending the callback over; only then
//! does the thread start the endpoints and take MMCSS. A failed WASAPI call ends the
//! loop; the thread leaves MMCSS, stops the endpoints and reports [`DeviceEvent`]s from a
//! thread of its own (so the sink may close the stream).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{GetLastError, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};

// The values `quirks::wasapi_wait` reads a wait's result by.
const _: () = assert!(WAIT_OBJECT_0.0 == 0 && WAIT_TIMEOUT.0 == 258);
use windows::Win32::System::Threading::WaitForMultipleObjects;
use windows_core::HRESULT;

use super::endpoint::{self, Direction};
use super::side::{Request, Side};
use crate::guarded::Lost;
use crate::input_join::InputJoin;
use crate::quirks::WasapiWait;
use crate::win::{ComThread, Event};
use crate::{
    AudioApi, AudioError, AudioResult, BlockTime, DeviceEvent, DuplexBlock, DuplexCallback,
    EventSink, OpenError, ShareMode, Stream, StreamConfig, StreamInfo, host_time_ns, pieces,
    quirks, realtime,
};

pub(super) fn open(
    config: &StreamConfig,
    mut callback: Box<dyn DuplexCallback>,
    events: EventSink,
) -> Result<Box<dyn Stream>, OpenError> {
    let stop = match Event::new() {
        Ok(stop) => Arc::new(stop),
        Err(error) => return Err((error, callback)),
    };
    let xruns = Arc::new(AtomicU64::new(0));
    let (opened_tx, opened_rx) = sync_channel(1);
    let (callback_tx, callback_rx) = sync_channel(1);
    let (started_tx, started_rx) = sync_channel(1);
    let thread = {
        let config = config.clone();
        let stop = stop.clone();
        let xruns = xruns.clone();
        std::thread::Builder::new()
            .name("nova wasapi audio".into())
            .spawn(move || {
                audio_thread(Thread {
                    config,
                    stop,
                    xruns,
                    events,
                    opened: opened_tx,
                    callback: callback_rx,
                    started: started_tx,
                })
            })
    };
    let thread = match thread {
        Ok(thread) => thread,
        Err(error) => {
            let error = AudioError::thread("the WASAPI audio thread", &error);
            return Err((error, callback));
        }
    };
    let thread_stopped = || AudioError::Os {
        context: "opening the WASAPI stream (its thread stopped)".into(),
        code: -1,
    };
    let info = match opened_rx.recv() {
        Ok(Ok(info)) => info,
        Ok(Err(error)) => {
            join(thread);
            return Err((error, callback));
        }
        Err(_) => {
            join(thread);
            return Err((thread_stopped(), callback));
        }
    };
    callback.prepare(&info);
    if let Err(returned) = callback_tx.send(callback) {
        join(thread);
        return Err((thread_stopped(), returned.0));
    }
    match started_rx.recv() {
        Ok(Ok(())) => Ok(Box::new(WasapiStream {
            info,
            stop,
            xruns,
            thread: Some(thread),
        })),
        Ok(Err(error)) => Err((error, join(thread).unwrap_or_else(|| Box::new(Lost)))),
        Err(_) => Err((
            thread_stopped(),
            join(thread).unwrap_or_else(|| Box::new(Lost)),
        )),
    }
}

fn join(thread: JoinHandle<Option<Box<dyn DuplexCallback>>>) -> Option<Box<dyn DuplexCallback>> {
    thread.join().unwrap_or_else(|_| {
        log::error!("the WASAPI audio thread panicked");
        None
    })
}

struct WasapiStream {
    info: StreamInfo,
    stop: Arc<Event>,
    xruns: Arc<AtomicU64>,
    thread: Option<JoinHandle<Option<Box<dyn DuplexCallback>>>>,
}

impl WasapiStream {
    fn stop(&mut self) -> Option<Box<dyn DuplexCallback>> {
        let thread = self.thread.take()?;
        self.stop.set();
        join(thread)
    }
}

impl Stream for WasapiStream {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn xruns(&self) -> u64 {
        self.xruns.load(Ordering::Relaxed)
    }

    fn close(mut self: Box<Self>) -> Box<dyn DuplexCallback> {
        self.stop().unwrap_or_else(|| Box::new(Lost))
    }
}

impl Drop for WasapiStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// What the audio thread is given.
struct Thread {
    config: StreamConfig,
    stop: Arc<Event>,
    xruns: Arc<AtomicU64>,
    events: EventSink,
    opened: SyncSender<AudioResult<StreamInfo>>,
    callback: Receiver<Box<dyn DuplexCallback>>,
    started: SyncSender<AudioResult<()>>,
}

/// The audio thread, from opening the endpoints to stopping them. Returns the callback,
/// once `open` has sent it.
fn audio_thread(thread: Thread) -> Option<Box<dyn DuplexCallback>> {
    let _com = ComThread::multithreaded();
    let mut engine = match Engine::open(&thread.config) {
        Ok(engine) => engine,
        Err(error) => {
            // `open` waits for this; it only fails if `open` is gone, with nothing to tell.
            thread.opened.send(Err(error)).ok();
            return None;
        }
    };
    thread.opened.send(Ok(engine.info.clone())).ok()?;
    let mut callback = thread.callback.recv().ok()?;
    if let Err(error) = engine.start() {
        engine.stop();
        thread.started.send(Err(error)).ok();
        return Some(callback);
    }
    if thread.started.send(Ok(())).is_err() {
        engine.stop();
        return Some(callback);
    }

    let period =
        Duration::from_secs_f64(f64::from(engine.info.period) / f64::from(engine.info.sample_rate));
    let failure = {
        let _realtime = realtime::promote_current_thread(period);
        engine.run(&mut *callback, &thread.stop, &thread.xruns)
    };
    engine.stop();
    if let Some(failure) = failure {
        report(failure, thread.events);
    }
    Some(callback)
}

/// Why the loop ended, other than being stopped.
struct Failure {
    device: String,
    status: Option<HRESULT>,
}

/// Tells the sink, from a thread of its own: the device is lost when the system no longer
/// lists it as active, and the stream needs a restart otherwise (its format changed,
/// another app took it exclusively, the driver was reset).
fn report(failure: Failure, events: EventSink) {
    match failure.status {
        Some(status) => log::warn!("the WASAPI stream on {} stopped ({status})", failure.device),
        None => log::warn!("the WASAPI stream on {} stopped signalling", failure.device),
    }
    let event = if endpoint::is_active(&failure.device) {
        DeviceEvent::RestartNeeded(failure.device)
    } else {
        DeviceEvent::DeviceLost(failure.device)
    };
    let spawned = std::thread::Builder::new()
        .name("nova wasapi events".into())
        .spawn(move || events(event));
    if let Err(error) = spawned {
        log::error!("no thread to report a WASAPI device change on: {error}");
    }
}

/// Everything the audio thread runs. Built and dropped on that thread, which owns its COM
/// objects.
struct Engine {
    info: StreamInfo,
    output: Option<Side>,
    input: Option<Side>,
    /// The input beside an output.
    join: Option<InputJoin>,
    input_buffers: Vec<Vec<f32>>,
    output_buffers: Vec<Vec<f32>>,
    /// The longest block the callback gets.
    block: u32,
    position: u64,
    /// When the input's last packet ended, on the host clock.
    input_end_ns: u64,
    last_event_ns: u64,
    join_glitches: u64,
}

impl Engine {
    fn open(config: &StreamConfig) -> AudioResult<Engine> {
        if config.input_channels == 0 && config.output_channels == 0 {
            return Err(AudioError::Unsupported("a stream with no channels".into()));
        }
        let enumerator = endpoint::enumerator()?;
        let output = (config.output_channels > 0)
            .then(|| {
                Side::open(
                    &enumerator,
                    &Request {
                        id: config.output_device.as_deref(),
                        direction: Direction::Output,
                        channels: config.output_channels,
                        rate: config.sample_rate,
                        period: config.period,
                        mode: config.share_mode,
                        event: true,
                    },
                )
            })
            .transpose()?;
        let rate = output
            .as_ref()
            .map_or(config.sample_rate, |output| output.rate);
        let input = (config.input_channels > 0)
            .then(|| {
                Side::open(
                    &enumerator,
                    &Request {
                        id: config.input_device.as_deref(),
                        direction: Direction::Input,
                        channels: config.input_channels,
                        rate,
                        period: config.period,
                        mode: config.share_mode,
                        event: output.is_none(),
                    },
                )
            })
            .transpose()?;
        let rate = output
            .as_ref()
            .or(input.as_ref())
            .map_or(rate, |side| side.rate);
        let block = output
            .as_ref()
            .or(input.as_ref())
            .map_or(config.period, |side| side.period);

        let join = match (&output, &input) {
            (Some(output), Some(input)) => {
                let one_clock = endpoint::clock_domain(&output.device)
                    .is_some_and(|domain| endpoint::clock_domain(&input.device) == Some(domain));
                Some(InputJoin::new(
                    input.channels,
                    rate,
                    input.period as usize,
                    block as usize,
                    !one_clock,
                ))
            }
            _ => None,
        };
        let input_channels = input.as_ref().map_or(0, |side| side.channels);
        let output_channels = output.as_ref().map_or(0, |side| side.channels);
        let exclusive = [&output, &input]
            .into_iter()
            .flatten()
            .all(|side| side.mode == ShareMode::Exclusive);
        let info = StreamInfo {
            api: AudioApi::Wasapi,
            input_device: input.as_ref().map(|side| side.id.clone()),
            output_device: output.as_ref().map(|side| side.id.clone()),
            sample_rate: rate,
            period: block,
            input_channels: input_channels as u32,
            output_channels: output_channels as u32,
            input_latency: input.as_ref().map_or(0, |side| {
                side.latency + join.as_ref().map_or(side.period, InputJoin::latency)
            }),
            // What is queued ahead of a block, plus the engine's own latency.
            output_latency: output
                .as_ref()
                .map_or(0, |side| side.latency + side.buffer_frames),
            share_mode: Some(if exclusive {
                ShareMode::Exclusive
            } else {
                ShareMode::Shared
            }),
            joined_devices: join.as_ref().is_some_and(InputJoin::corrects),
            unsynced_devices: false,
        };
        Ok(Engine {
            info,
            output,
            input,
            join,
            input_buffers: vec![vec![0.0; block as usize]; input_channels],
            output_buffers: vec![vec![0.0; block as usize]; output_channels],
            block,
            position: 0,
            input_end_ns: 0,
            last_event_ns: 0,
            join_glitches: 0,
        })
    }

    fn start(&self) -> AudioResult<()> {
        if let Some(input) = &self.input {
            input.start()?;
        }
        if let Some(output) = &self.output {
            output.start()?;
        }
        Ok(())
    }

    fn stop(&self) {
        for side in [&self.output, &self.input].into_iter().flatten() {
            side.stop();
        }
    }

    /// Waits for events until `stop` is set (`None`) or WASAPI fails.
    fn run(
        &mut self,
        callback: &mut dyn DuplexCallback,
        stop: &Event,
        xruns: &AtomicU64,
    ) -> Option<Failure> {
        let driver = self.output.as_ref().or(self.input.as_ref())?;
        let driver_id = driver.id.clone();
        // `Engine::open` asks the driving side for an event.
        let Some(driver_event) = driver.event.as_ref() else {
            log::error!("the WASAPI stream on {driver_id} has no event to wait on");
            return Some(Failure {
                device: driver_id,
                status: None,
            });
        };
        let mut handles: Vec<HANDLE> = vec![stop.handle(), driver_event.handle()];
        // An input beside an output has an event only in exclusive mode, where its buffer
        // is one period: drained at its own events too.
        if self.output.is_some()
            && let Some(event) = self.input.as_ref().and_then(|input| input.event.as_ref())
        {
            handles.push(event.handle());
        }
        loop {
            // SAFETY: handles the engine and the stream own, alive until the loop ends.
            let wait =
                unsafe { WaitForMultipleObjects(&handles, false, quirks::WASAPI_EVENT_TIMEOUT_MS) };
            let result = match quirks::wasapi_wait(wait.0, handles.len()) {
                WasapiWait::Signalled(0) => return None,
                WasapiWait::Signalled(1) if self.output.is_some() => self.render(callback, xruns),
                WasapiWait::Signalled(1) => self.capture(callback, xruns),
                WasapiWait::Signalled(_) => self.drain_input(xruns),
                WasapiWait::Silent => Err((driver_id.clone(), None)),
                // SAFETY: reads this thread's last error, right after the failed wait.
                WasapiWait::Failed => Err((
                    driver_id.clone(),
                    Some(unsafe { GetLastError() }.to_hresult()),
                )),
            };
            if let Err((device, status)) = result {
                return Some(Failure { device, status });
            }
        }
    }

    /// One output event: the input's packets into the join, then blocks until the output's
    /// buffer is full.
    fn render(
        &mut self,
        callback: &mut dyn DuplexCallback,
        xruns: &AtomicU64,
    ) -> Result<(), (String, Option<HRESULT>)> {
        self.drain_input(xruns)?;
        // `run` renders only with an output.
        let Some(output) = self.output.as_ref() else {
            return Ok(());
        };
        let fail = |status| (output.id.clone(), Some(status));
        let now = host_time_ns();
        let (frames, queued) = match output.mode {
            ShareMode::Exclusive => {
                // A whole buffer per event; an event later than two periods missed one.
                let period_ns =
                    u64::from(output.buffer_frames) * 1_000_000_000 / u64::from(output.rate);
                if self.last_event_ns != 0 && now.saturating_sub(self.last_event_ns) > 2 * period_ns
                {
                    xruns.fetch_add(1, Ordering::Relaxed);
                }
                self.last_event_ns = now;
                (output.buffer_frames, output.buffer_frames)
            }
            ShareMode::Shared => {
                let padding = output.padding().map_err(fail)?;
                // The engine played everything queued: it ran dry before this event.
                if padding == 0 && self.position > 0 {
                    xruns.fetch_add(1, Ordering::Relaxed);
                }
                // A driver that reports more queued than the buffer holds gets no frames,
                // not a count that wrapped.
                (output.buffer_frames.saturating_sub(padding), padding)
            }
        };
        let pending = self.input.as_ref().map_or(0.0, |input| {
            pending_frames(now, self.input_end_ns, input.rate).min(f64::from(input.buffer_frames))
        });
        for (done, block) in pieces(frames as usize, self.block as usize) {
            let time_ns = match &mut self.join {
                Some(join) => {
                    // The block's first input frame was captured before everything still
                    // buffered and pending.
                    let time_ns =
                        now.saturating_sub(frames_to_ns(join.fill() + pending, output.rate));
                    join.pull(&mut self.input_buffers, block, pending);
                    time_ns
                }
                None => now + frames_to_ns(f64::from(queued) + done as f64, output.rate),
            };
            for channel in &mut self.output_buffers {
                channel[..block].fill(0.0);
            }
            callback.process(DuplexBlock {
                frames: block,
                input: &self.input_buffers,
                output: &mut self.output_buffers,
                time: BlockTime {
                    host_time_ns: time_ns,
                    sample_position: self.position,
                },
            });
            self.position += block as u64;
            output
                .render(&self.output_buffers, block as u32)
                .map_err(fail)?;
        }
        if let Some(join) = &self.join {
            let glitches = join.glitches();
            xruns.fetch_add(glitches - self.join_glitches, Ordering::Relaxed);
            self.join_glitches = glitches;
        }
        Ok(())
    }

    /// The input's packets into the join (beside an output).
    fn drain_input(&mut self, xruns: &AtomicU64) -> Result<(), (String, Option<HRESULT>)> {
        let (Some(input), Some(join)) = (&self.input, &mut self.join) else {
            return Ok(());
        };
        let fail = |status| (input.id.clone(), Some(status));
        while let Some(packet) = input.next_packet().map_err(fail)? {
            if packet.discontinuity {
                xruns.fetch_add(1, Ordering::Relaxed);
            }
            join.push(packet.frames as usize, |channel, target| {
                match packet.data {
                    Some(data) => input.read(data, channel, 0, target),
                    None => target.fill(0.0),
                }
            });
            if packet.time_ns != 0 {
                self.input_end_ns =
                    packet.time_ns + frames_to_ns(f64::from(packet.frames), input.rate);
            }
            input.release_packet(packet.frames).map_err(fail)?;
        }
        Ok(())
    }

    /// One input event with no output: each packet to the callback, a block at a time.
    fn capture(
        &mut self,
        callback: &mut dyn DuplexCallback,
        xruns: &AtomicU64,
    ) -> Result<(), (String, Option<HRESULT>)> {
        // `run` captures only with an input and no output.
        let Some(input) = self.input.as_ref() else {
            return Ok(());
        };
        let fail = |status| (input.id.clone(), Some(status));
        while let Some(packet) = input.next_packet().map_err(fail)? {
            if packet.discontinuity {
                xruns.fetch_add(1, Ordering::Relaxed);
            }
            let time_ns = if packet.time_ns != 0 {
                packet.time_ns
            } else {
                host_time_ns()
            };
            for (done, block) in pieces(packet.frames as usize, self.block as usize) {
                for (channel, buffer) in self.input_buffers.iter_mut().enumerate() {
                    let target = &mut buffer[..block];
                    match packet.data {
                        Some(data) => input.read(data, channel, done, target),
                        None => target.fill(0.0),
                    }
                }
                callback.process(DuplexBlock {
                    frames: block,
                    input: &self.input_buffers,
                    output: &mut self.output_buffers,
                    time: BlockTime {
                        host_time_ns: time_ns + frames_to_ns(done as f64, input.rate),
                        sample_position: self.position,
                    },
                });
                self.position += block as u64;
            }
            input.release_packet(packet.frames).map_err(fail)?;
        }
        Ok(())
    }
}

fn frames_to_ns(frames: f64, rate: u32) -> u64 {
    (frames * 1e9 / f64::from(rate.max(1))) as u64
}

/// Frames the input device has captured since its last packet ended, for the join's
/// measurement; 0 before the first packet.
fn pending_frames(now_ns: u64, input_end_ns: u64, rate: u32) -> f64 {
    if input_end_ns == 0 {
        return 0.0;
    }
    now_ns.saturating_sub(input_end_ns) as f64 * f64::from(rate) / 1e9
}
