//! A stream: both sides configured at one rate and period, run on one real-time thread
//! that reads a period, calls back and writes it, recovering from xruns.

use std::ffi::{c_int, c_long, c_ulong, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use super::ffi::*;
use super::{MAX_PERIOD, MIN_PERIOD};
use crate::convert::{SampleFormat, read_interleaved, write_interleaved};
use crate::linux::{Monitor, StreamEnd};
use crate::{
    AudioApi, AudioError, AudioResult, BlockTime, DeviceEvent, DuplexBlock, DuplexCallback,
    EventSink, OpenError, Stream, StreamConfig, StreamInfo, host_time_ns, realtime,
};

/// The formats a stream asks for, in order, with ALSA's `snd_pcm_format_t` for their
/// little-endian forms: float first (no conversion), then the widest integer.
const FORMATS: [(SampleFormat, c_int); 5] = [
    (SampleFormat::F32, FORMAT_FLOAT_LE),
    (SampleFormat::I32, FORMAT_S32_LE),
    (SampleFormat::I24, FORMAT_S24_3LE),
    (SampleFormat::I32Low(24), FORMAT_S24_LE),
    (SampleFormat::I16, FORMAT_S16_LE),
];

/// Periods in a stream's buffers: two keeps output latency at two periods.
const PERIODS: u32 = 2;

/// One direction of a stream, configured.
struct Side {
    pcm: Pcm,
    name: String,
    format: SampleFormat,
    /// The device's channels, which may be more than the stream uses.
    device_channels: usize,
    /// The device's own period, which the other side's may differ from.
    period: usize,
    buffer: usize,
    /// Frames moved per cycle: the stream's period, whichever side set it.
    block: usize,
    /// `block` frames, interleaved in the device's format.
    bytes: Vec<u8>,
}

/// Which way a side of the stream goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Capture,
    Playback,
}

/// How a side takes the rate it is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rate {
    /// The nearest the device has.
    Near(u32),
    /// This rate or none: the other side already runs at it.
    Exactly(u32),
}

impl Side {
    /// Opens `name` at `rate` and about `period` frames, with `channels` held to the
    /// device's range. Returns the rate it runs at.
    fn open(
        alsa: &'static Asound,
        name: &str,
        direction: Direction,
        rate: Rate,
        period: u32,
        channels: u32,
    ) -> AudioResult<(Side, u32)> {
        let pcm = Pcm::open_for_io(alsa, name, direction)?;
        let params = Params::hardware(&pcm)?;
        let p = pcm.ptr();
        let hw = params.ptr();
        // SAFETY: `p` is the PCM just opened and `hw` and `sw` parameter sets allocated for
        // it, all three alive for the block; every out argument is a live local of the type
        // the function's declaration gives.
        unsafe {
            check(
                alsa,
                "setting interleaved access",
                (alsa.snd_pcm_hw_params_set_access)(p, hw, ACCESS_RW_INTERLEAVED),
            )?;
            let (format, alsa_format) = FORMATS
                .into_iter()
                .find(|&(_, f)| (alsa.snd_pcm_hw_params_test_format)(p, hw, f) == 0)
                .ok_or_else(|| {
                    AudioError::Unsupported(format!("{name} has no sample format Nova converts"))
                })?;
            check(
                alsa,
                "setting the sample format",
                (alsa.snd_pcm_hw_params_set_format)(p, hw, alsa_format),
            )?;

            let (mut min, mut max) = (0, 0);
            check(
                alsa,
                "reading the channel range",
                (alsa.snd_pcm_hw_params_get_channels_min)(hw, &mut min),
            )?;
            check(
                alsa,
                "reading the channel range",
                (alsa.snd_pcm_hw_params_get_channels_max)(hw, &mut max),
            )?;
            let device_channels = channels.clamp(min.max(1), max.max(1));
            check(
                alsa,
                "setting the channel count",
                (alsa.snd_pcm_hw_params_set_channels)(p, hw, device_channels),
            )?;

            let (Rate::Near(wanted) | Rate::Exactly(wanted)) = rate;
            let mut actual_rate = wanted;
            let mut dir = 0;
            check(
                alsa,
                "setting the sample rate",
                (alsa.snd_pcm_hw_params_set_rate_near)(p, hw, &mut actual_rate, &mut dir),
            )?;
            if rate == Rate::Exactly(wanted) && actual_rate != wanted {
                return Err(AudioError::Unsupported(format!("{name} at {wanted} Hz")));
            }

            let mut frames = c_ulong::from(period.clamp(MIN_PERIOD, MAX_PERIOD));
            check(
                alsa,
                "setting the period",
                (alsa.snd_pcm_hw_params_set_period_size_near)(p, hw, &mut frames, &mut dir),
            )?;
            let mut periods = PERIODS;
            check(
                alsa,
                "setting the buffer",
                (alsa.snd_pcm_hw_params_set_periods_near)(p, hw, &mut periods, &mut dir),
            )?;
            check(
                alsa,
                "configuring the device",
                (alsa.snd_pcm_hw_params)(p, hw),
            )?;
            let mut buffer: c_ulong = 0;
            check(
                alsa,
                "reading the period",
                (alsa.snd_pcm_hw_params_get_period_size)(hw, &mut frames, &mut dir),
            )?;
            check(
                alsa,
                "reading the buffer size",
                (alsa.snd_pcm_hw_params_get_buffer_size)(hw, &mut buffer),
            )?;

            // Started by hand, never by a write or read reaching a threshold; woken a
            // period at a time.
            let sw = Params::software(&pcm)?;
            check(
                alsa,
                "setting the start threshold",
                (alsa.snd_pcm_sw_params_set_start_threshold)(p, sw.ptr(), buffer.saturating_mul(2)),
            )?;
            check(
                alsa,
                "setting the wake-up threshold",
                (alsa.snd_pcm_sw_params_set_avail_min)(p, sw.ptr(), frames),
            )?;
            check(
                alsa,
                "setting the software parameters",
                (alsa.snd_pcm_sw_params)(p, sw.ptr()),
            )?;

            let mut side = Side {
                pcm,
                name: name.to_owned(),
                format,
                device_channels: device_channels as usize,
                period: frames as usize,
                buffer: buffer as usize,
                block: 0,
                bytes: Vec::new(),
            };
            side.set_block(side.period);
            Ok((side, actual_rate))
        }
    }

    fn frame_bytes(&self) -> usize {
        self.device_channels * self.format.bytes()
    }

    /// Sizes the transfer buffer for `frames` per cycle. Everything that moves frames
    /// through this side moves at most `block` of them from `bytes`.
    fn set_block(&mut self, frames: usize) {
        self.block = frames;
        self.bytes = vec![0; frames * self.frame_bytes()];
    }
}

/// Both sides of a stream, owned by its thread once it runs.
pub(super) struct Io {
    alsa: &'static Asound,
    capture: Option<Side>,
    playback: Option<Side>,
    linked: bool,
    pub(super) info: StreamInfo,
}

impl Io {
    pub(super) fn open(alsa: &'static Asound, config: &StreamConfig) -> AudioResult<Io> {
        let device = |id: &Option<String>| id.clone().unwrap_or_else(|| "default".to_owned());
        let mut rate = config.sample_rate;
        let mut period = config.period;
        let capture = if config.input_channels > 0 {
            let (side, actual) = Side::open(
                alsa,
                &device(&config.input_device),
                Direction::Capture,
                Rate::Near(rate),
                period,
                config.input_channels,
            )?;
            rate = actual;
            period = side.period as u32;
            Some(side)
        } else {
            None
        };
        let playback = if config.output_channels > 0 {
            let (mut side, actual) = Side::open(
                alsa,
                &device(&config.output_device),
                Direction::Playback,
                if capture.is_some() {
                    Rate::Exactly(rate)
                } else {
                    Rate::Near(rate)
                },
                period,
                config.output_channels,
            )?;
            rate = actual;
            if capture.is_some() {
                // The capture side's period is the stream's. A playback device that
                // settled on another period still moves the stream's frames each cycle,
                // in as many writes as its buffer takes them.
                side.set_block(period as usize);
            } else {
                period = side.period as u32;
            }
            Some(side)
        } else {
            None
        };
        if capture.is_none() && playback.is_none() {
            return Err(AudioError::Unsupported("a stream with no channels".into()));
        }
        let linked = match (&capture, &playback) {
            // SAFETY: both PCMs are open and owned by this function. Linking PCMs on
            // different cards fails with an error and changes neither.
            (Some(c), Some(p)) => (unsafe { (alsa.snd_pcm_link)(c.pcm.ptr(), p.pcm.ptr()) }) == 0,
            _ => false,
        };
        let unsynced = capture.is_some() && playback.is_some() && !linked;
        if unsynced {
            log::warn!(
                "ALSA can't link {} and {}: they run on their own clocks, with xruns as they drift",
                device(&config.input_device),
                device(&config.output_device)
            );
        }
        let info = StreamInfo {
            api: AudioApi::Alsa,
            input_device: capture.as_ref().map(|s| s.name.clone()),
            output_device: playback.as_ref().map(|s| s.name.clone()),
            sample_rate: rate,
            period,
            input_channels: capture
                .as_ref()
                .map_or(0, |s| config.input_channels.min(s.device_channels as u32)),
            output_channels: playback
                .as_ref()
                .map_or(0, |s| config.output_channels.min(s.device_channels as u32)),
            input_latency: capture.as_ref().map_or(0, |s| s.period as u32),
            output_latency: playback.as_ref().map_or(0, |s| s.buffer as u32),
            share_mode: None,
            joined_devices: false,
            unsynced_devices: unsynced,
        };
        Ok(Io {
            alsa,
            capture,
            playback,
            linked,
            info,
        })
    }

    /// Stops both sides, prepares them, fills the playback buffer with silence and starts
    /// them (together, when linked).
    fn restart(&mut self) -> Result<(), c_int> {
        let alsa = self.alsa;
        let sides = || self.capture.iter().chain(&self.playback);
        for side in sides() {
            // SAFETY: the PCM is open and only this thread, which owns the `Io`, uses it.
            unsafe { (alsa.snd_pcm_drop)(side.pcm.ptr()) };
        }
        for side in sides() {
            // SAFETY: the PCM is open and only this thread, which owns the `Io`, uses it.
            let result = unsafe { (alsa.snd_pcm_prepare)(side.pcm.ptr()) };
            if result < 0 {
                return Err(result);
            }
        }
        if let Some(playback) = &mut self.playback {
            playback.bytes.fill(0);
            let mut left = playback.buffer;
            while left > 0 {
                let frames = left.min(playback.block);
                // SAFETY: `bytes` holds `block` frames (`set_block`), all zero, and
                // `frames` is at most that. The PCM is prepared and not started, and its
                // start threshold is beyond its buffer, so the write doesn't block.
                let written = unsafe {
                    (alsa.snd_pcm_writei)(
                        playback.pcm.ptr(),
                        playback.bytes.as_ptr() as *const c_void,
                        frames as c_ulong,
                    )
                };
                if written <= 0 {
                    break;
                }
                left -= written as usize;
            }
        }
        // Starting a linked capture side starts its playback side with it. This runs on
        // the real-time thread at every xrun, so it borrows the sides and collects nothing.
        let playback = self.playback.iter().filter(|_| !self.linked);
        for side in self.capture.iter().chain(playback) {
            // SAFETY: the PCM was prepared above and only this thread uses it.
            let result = unsafe { (alsa.snd_pcm_start)(side.pcm.ptr()) };
            if result < 0 {
                return Err(result);
            }
        }
        Ok(())
    }

    fn side(&self, direction: Direction) -> Option<&Side> {
        match direction {
            Direction::Capture => self.capture.as_ref(),
            Direction::Playback => self.playback.as_ref(),
        }
    }

    fn side_mut(&mut self, direction: Direction) -> Option<&mut Side> {
        match direction {
            Direction::Capture => self.capture.as_mut(),
            Direction::Playback => self.playback.as_mut(),
        }
    }
}

impl Drop for Io {
    fn drop(&mut self) {
        if self.linked
            && let Some(capture) = &self.capture
        {
            // SAFETY: the PCM is open until `capture` drops, after this, and was linked in
            // `open`.
            unsafe { (self.alsa.snd_pcm_unlink)(capture.pcm.ptr()) };
        }
    }
}

/// What the device thread shares with the stream.
#[derive(Default)]
pub(super) struct Shared {
    stop: AtomicBool,
    xruns: AtomicU64,
    /// The error that ended the thread, 0 while it runs.
    failed: AtomicI32,
}

/// How a read or write failed.
pub(super) enum Failure {
    /// Recovered: the pair was restarted.
    Xrun,
    /// The device is gone or won't recover: the stream ends.
    Fatal(c_int),
}

/// Recovers the side from `error` and restarts the pair, or says why it can't.
fn recover(io: &mut Io, direction: Direction, error: c_int, shared: &Shared) -> Failure {
    if matches!(
        -error,
        libc::ENODEV | libc::EBADFD | libc::ENOTTY | libc::EIO
    ) {
        return Failure::Fatal(error);
    }
    let Some(side) = io.side(direction) else {
        return Failure::Fatal(error);
    };
    // SAFETY: the PCM is open and only this thread, which owns the `Io`, uses it. The
    // last argument asks for no message on stderr.
    let recovered = unsafe { (io.alsa.snd_pcm_recover)(side.pcm.ptr(), error, 1) };
    if recovered < 0 {
        return Failure::Fatal(recovered);
    }
    shared.xruns.fetch_add(1, Ordering::Relaxed);
    match io.restart() {
        Ok(()) => Failure::Xrun,
        Err(error) => Failure::Fatal(error),
    }
}

/// How long one wait for the device may take before the thread looks at its stop flag.
fn wait_timeout(info: &StreamInfo) -> c_int {
    let period_ms = (u64::from(info.period) * 1000 / u64::from(info.sample_rate.max(1))) as c_int;
    (period_ms * 4).max(100)
}

/// Moves the side's block (its whole `bytes`) through its PCM a part at a time, waiting
/// for the device in between, until done (`true`), stopped (`false`), or failed.
fn transfer(
    io: &mut Io,
    direction: Direction,
    timeout: c_int,
    shared: &Shared,
) -> Result<bool, Failure> {
    let alsa = io.alsa;
    let mut done = 0;
    loop {
        // `run` transfers only on sides the stream has; a side it lacks has nothing to move.
        let Some(side) = io.side_mut(direction) else {
            return Ok(true);
        };
        let frames = side.block;
        if done >= frames {
            return Ok(true);
        }
        if shared.stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        let frame_bytes = side.frame_bytes();
        // SAFETY: the PCM is open and only this thread, which owns the `Io`, uses it.
        let ready = unsafe { (alsa.snd_pcm_wait)(side.pcm.ptr(), timeout) };
        if ready == 0 {
            continue;
        }
        let moved = if ready < 0 {
            ready as c_long
        } else {
            let at = done * frame_bytes;
            // SAFETY: `bytes` holds exactly `block` (`frames`) frames of `frame_bytes`
            // each (`set_block`), and `done < frames`, so the `frames - done` frames from
            // `at` are inside it.
            unsafe {
                if direction == Direction::Capture {
                    (alsa.snd_pcm_readi)(
                        side.pcm.ptr(),
                        side.bytes.as_mut_ptr().add(at) as *mut c_void,
                        (frames - done) as c_ulong,
                    )
                } else {
                    (alsa.snd_pcm_writei)(
                        side.pcm.ptr(),
                        side.bytes.as_ptr().add(at) as *const c_void,
                        (frames - done) as c_ulong,
                    )
                }
            }
        };
        if moved == -(libc::EAGAIN as c_long) {
            continue;
        }
        if moved < 0 {
            return Err(recover(io, direction, moved as c_int, shared));
        }
        done += moved as usize;
    }
}

/// The device thread: read a period, call back, write it, until stopped or the device
/// fails.
fn run(
    mut io: Io,
    mut callback: Box<dyn DuplexCallback>,
    shared: &Shared,
) -> Box<dyn DuplexCallback> {
    let info = io.info.clone();
    let frames = info.period as usize;
    let period =
        Duration::from_secs_f64(f64::from(info.period) / f64::from(info.sample_rate.max(1)));
    let _realtime = realtime::promote_current_thread(period);
    let timeout = wait_timeout(&info);
    let mut input = vec![vec![0.0f32; frames]; info.input_channels as usize];
    let mut output = vec![vec![0.0f32; frames]; info.output_channels as usize];
    let mut position = 0u64;
    if let Err(error) = io.restart() {
        shared.failed.store(error.min(-1), Ordering::Release);
        return callback;
    }
    while !shared.stop.load(Ordering::Acquire) {
        let time = host_time_ns();
        if io.capture.is_some() {
            match transfer(&mut io, Direction::Capture, timeout, shared) {
                Ok(true) => {}
                Ok(false) => break,
                Err(Failure::Xrun) => continue,
                Err(Failure::Fatal(error)) => {
                    shared.failed.store(error.min(-1), Ordering::Release);
                    break;
                }
            }
        }
        if let Some(capture) = io.capture.as_ref() {
            for (index, channel) in input.iter_mut().enumerate() {
                read_interleaved(
                    capture.format,
                    &capture.bytes,
                    capture.device_channels,
                    index,
                    &mut channel[..frames],
                );
            }
        }
        for channel in &mut output {
            channel.fill(0.0);
        }
        callback.process(DuplexBlock {
            frames,
            input: &input,
            output: &mut output,
            time: BlockTime {
                host_time_ns: time,
                sample_position: position,
            },
        });
        position += frames as u64;
        if let Some(playback) = io.playback.as_mut() {
            write_interleaved(
                playback.format,
                &output,
                frames,
                &mut playback.bytes,
                playback.device_channels,
            );
            match transfer(&mut io, Direction::Playback, timeout, shared) {
                Ok(true) | Err(Failure::Xrun) => {}
                Ok(false) => break,
                Err(Failure::Fatal(error)) => {
                    shared.failed.store(error.min(-1), Ordering::Release);
                    break;
                }
            }
        }
    }
    callback
}

pub(super) struct AlsaStream {
    info: StreamInfo,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<Option<Box<dyn DuplexCallback>>>>,
    /// Reports the thread failing; dropped before the thread is joined.
    monitor: Option<Monitor>,
}

impl AlsaStream {
    pub(super) fn start(
        io: Io,
        callback: Box<dyn DuplexCallback>,
        events: EventSink,
    ) -> Result<Box<dyn Stream>, OpenError> {
        let info = io.info.clone();
        let shared = Arc::new(Shared::default());
        // Handed over through a slot, so a thread that fails to start leaves the callback
        // here to give back.
        let slot = Arc::new(parking_lot::Mutex::new(Some((io, callback))));
        let thread = {
            let shared = shared.clone();
            let slot = slot.clone();
            std::thread::Builder::new()
                .name("nova alsa audio".into())
                .spawn(move || {
                    let handed_over = slot.lock().take();
                    handed_over.map(|(io, callback)| run(io, callback, &shared))
                })
        };
        let thread = match thread {
            Ok(thread) => thread,
            Err(error) => {
                let callback = slot.lock().take().map_or_else(
                    || Box::new(crate::guarded::Lost) as Box<dyn DuplexCallback>,
                    |(_, callback)| callback,
                );
                return Err((
                    AudioError::thread("the ALSA audio thread", &error),
                    callback,
                ));
            }
        };
        let device = info
            .output_device
            .clone()
            .or_else(|| info.input_device.clone())
            .unwrap_or_default();
        let end = StreamEnd::default();
        let monitor = {
            let shared = shared.clone();
            Monitor::spawn("nova alsa monitor", Duration::from_millis(100), move || {
                let failed = shared.failed.load(Ordering::Acquire);
                if failed == 0 {
                    return true;
                }
                log::warn!("the ALSA stream on {device} stopped (error {failed})");
                end.end(DeviceEvent::DeviceLost(device.clone()));
                end.report(&events);
                false
            })
        };
        let mut stream = AlsaStream {
            info,
            shared,
            thread: Some(thread),
            monitor: None,
        };
        match monitor {
            Ok(monitor) => stream.monitor = Some(monitor),
            Err(error) => {
                let callback = stream
                    .stop()
                    .unwrap_or_else(|| Box::new(crate::guarded::Lost));
                return Err((
                    AudioError::thread("the ALSA monitor thread", &error),
                    callback,
                ));
            }
        }
        Ok(Box::new(stream))
    }

    fn stop(&mut self) -> Option<Box<dyn DuplexCallback>> {
        self.monitor.take();
        self.shared.stop.store(true, Ordering::Release);
        match self.thread.take()?.join() {
            Ok(callback) => callback,
            Err(_) => {
                log::error!("the ALSA audio thread panicked");
                None
            }
        }
    }
}

impl Stream for AlsaStream {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn xruns(&self) -> u64 {
        self.shared.xruns.load(Ordering::Relaxed)
    }

    fn close(mut self: Box<Self>) -> Box<dyn DuplexCallback> {
        self.stop()
            .unwrap_or_else(|| Box::new(crate::guarded::Lost))
    }
}

impl Drop for AlsaStream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioBackend;
    use crate::linux::alsa::AlsaBackend;

    #[test]
    fn the_thread_wakes_at_least_every_100_ms() {
        let mut info = StreamInfo {
            api: AudioApi::Alsa,
            input_device: None,
            output_device: None,
            sample_rate: 48_000,
            period: 64,
            input_channels: 0,
            output_channels: 2,
            input_latency: 0,
            output_latency: 0,
            share_mode: None,
            joined_devices: false,
            unsynced_devices: false,
        };
        assert_eq!(wait_timeout(&info), 100);
        info.period = 8192;
        assert_eq!(wait_timeout(&info), 680);
    }

    fn null_config(period: u32) -> StreamConfig {
        StreamConfig {
            input_device: Some("null".into()),
            output_device: Some("null".into()),
            sample_rate: 48_000,
            period,
            input_channels: 2,
            output_channels: 2,
            share_mode: Default::default(),
            client_name: None,
        }
    }

    /// Where libasound is installed. The two sides may settle on different periods; each
    /// side's transfer buffer must hold the frames a cycle moves through it whichever
    /// side's period became the stream's.
    #[test]
    fn each_sides_buffer_holds_the_streams_period_whatever_its_own() {
        let Ok(alsa) = Asound::get() else {
            return;
        };
        let Ok(mut io) = Io::open(alsa, &null_config(256)) else {
            eprintln!("the null PCM didn't open here");
            return;
        };
        let stream_period = io.info.period as usize;
        for direction in [Direction::Capture, Direction::Playback] {
            let side = io.side(direction).unwrap();
            assert_eq!(side.block, stream_period);
            assert_eq!(side.bytes.len(), stream_period * side.frame_bytes());
        }
        // A playback device whose own period is shorter than the stream's: the silence
        // prefill and a cycle both stay inside its buffer.
        let playback = io.side_mut(Direction::Playback).unwrap();
        playback.period = stream_period / 2;
        io.restart().unwrap();
        let shared = Shared::default();
        assert!(matches!(
            transfer(&mut io, Direction::Playback, 100, &shared),
            Ok(true)
        ));
    }

    /// Where libasound is installed: a callback that panics is silenced and reported, and
    /// the device thread keeps running without it.
    #[test]
    fn a_panicking_callback_does_not_stop_the_device_thread() {
        use std::sync::atomic::AtomicU32;
        if Asound::get().is_err() {
            return;
        }
        struct Faulty(Arc<AtomicU32>);
        impl DuplexCallback for Faulty {
            fn prepare(&mut self, _info: &StreamInfo) {}
            fn process(&mut self, _block: DuplexBlock<'_>) {
                self.0.fetch_add(1, Ordering::Relaxed);
                panic!("injected fault");
            }
        }
        let calls = Arc::new(AtomicU32::new(0));
        let events = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let sink: EventSink = {
            let events = events.clone();
            Arc::new(move |event| events.lock().push(event))
        };
        let backend = crate::backend(AudioApi::Alsa).unwrap();
        let stream = match backend.open(&null_config(256), Box::new(Faulty(calls.clone())), sink) {
            Ok(stream) => stream,
            Err((error, _)) => {
                eprintln!("the null PCM didn't open here: {error}");
                return;
            }
        };
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(*events.lock(), vec![DeviceEvent::CallbackFailed]);
        assert!(crate::downcast_callback::<Faulty>(stream.close()).is_some());
    }

    /// Runs a stream on ALSA's `null` PCM, which needs no hardware, where libasound is
    /// installed.
    #[test]
    fn a_stream_runs_on_the_null_pcm_and_hands_the_callback_back() {
        let Ok(backend) = AlsaBackend::new() else {
            return;
        };
        struct Count(u64, Option<StreamInfo>);
        impl DuplexCallback for Count {
            fn prepare(&mut self, info: &StreamInfo) {
                self.1 = Some(info.clone());
            }
            fn process(&mut self, block: DuplexBlock<'_>) {
                assert!(
                    block
                        .output
                        .iter()
                        .all(|c| c[..block.frames].iter().all(|s| *s == 0.0))
                );
                self.0 += 1;
            }
        }
        let stream = match backend.open(
            &null_config(256),
            Box::new(Count(0, None)),
            Arc::new(|_| {}),
        ) {
            Ok(stream) => stream,
            Err((error, _)) => {
                eprintln!("the null PCM didn't open here: {error}");
                return;
            }
        };
        std::thread::sleep(Duration::from_millis(300));
        let count = crate::downcast_callback::<Count>(stream.close()).unwrap();
        assert_eq!(count.1.unwrap().sample_rate, 48_000);
        assert!(count.0 > 0, "no blocks ran");
    }
}
