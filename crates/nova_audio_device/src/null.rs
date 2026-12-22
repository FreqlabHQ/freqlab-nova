//! [`AudioApi::Null`]: a device with no hardware. A real-time thread calls the callback once
//! per period at the stream's rate, with silent input, and throws the output away; for
//! `--no-audio` (the standalone's smoke tests) and for tests that need a running stream.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::{
    AudioApi, AudioBackend, AudioError, AudioResult, BlockTime, DeviceInfo, DuplexBlock,
    DuplexCallback, EventSink, OpenError, Stream, StreamConfig, StreamInfo, Watch, host_time_ns,
    realtime,
};

/// The null device's one ID.
pub const NULL_DEVICE_ID: &str = "null";

/// Channels the null device offers each way.
const CHANNELS: u32 = 2;

/// The null API: one device, [`NULL_DEVICE_ID`], with two inputs and two outputs at any
/// rate and period.
pub(crate) struct NullBackend;

impl NullBackend {
    fn device() -> DeviceInfo {
        DeviceInfo {
            api: AudioApi::Null,
            id: NULL_DEVICE_ID.to_string(),
            name: "No audio device".to_string(),
            input_channels: CHANNELS,
            output_channels: CHANNELS,
            input_channel_names: Vec::new(),
            output_channel_names: Vec::new(),
            sample_rates: Vec::new(),
            current_sample_rate: 0,
            min_period: 16,
            max_period: 8192,
            is_default_input: true,
            is_default_output: true,
        }
    }
}

impl AudioBackend for NullBackend {
    fn api(&self) -> AudioApi {
        AudioApi::Null
    }

    fn devices(&self) -> AudioResult<Vec<DeviceInfo>> {
        Ok(vec![Self::device()])
    }

    fn open(
        &self,
        config: &StreamConfig,
        mut callback: Box<dyn DuplexCallback>,
        _events: EventSink,
    ) -> Result<Box<dyn Stream>, OpenError> {
        for id in [&config.input_device, &config.output_device]
            .into_iter()
            .flatten()
        {
            if id != NULL_DEVICE_ID {
                return Err((AudioError::NoSuchDevice(id.clone()), callback));
            }
        }
        let device = Self::device();
        let info = StreamInfo {
            api: AudioApi::Null,
            input_device: (config.input_channels > 0).then(|| NULL_DEVICE_ID.to_string()),
            output_device: (config.output_channels > 0).then(|| NULL_DEVICE_ID.to_string()),
            sample_rate: config.sample_rate,
            period: device.clamp_period(config.period),
            input_channels: config.input_channels.min(CHANNELS),
            output_channels: config.output_channels.min(CHANNELS),
            input_latency: 0,
            output_latency: 0,
            share_mode: None,
            joined_devices: false,
            unsynced_devices: false,
        };
        callback.prepare(&info);
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            xruns: AtomicU64::new(0),
        });
        // Handed over through a slot rather than moved into the closure, so a thread that
        // fails to start leaves the callback here to give back.
        let slot = Arc::new(Mutex::new(Some(callback)));
        let thread = {
            let info = info.clone();
            let shared = shared.clone();
            let slot = slot.clone();
            std::thread::Builder::new()
                .name("nova null audio".into())
                .spawn(move || {
                    let callback = slot.lock().take();
                    callback.map(|callback| run(info, callback, &shared))
                })
        };
        match thread {
            Ok(thread) => Ok(Box::new(NullStream {
                info,
                shared,
                thread: Some(thread),
            })),
            Err(error) => {
                let callback = slot
                    .lock()
                    .take()
                    .unwrap_or_else(|| Box::new(crate::guarded::Lost));
                Err((
                    AudioError::thread("the null audio thread", &error),
                    callback,
                ))
            }
        }
    }

    fn watch(&self, _events: EventSink) -> AudioResult<Option<Box<dyn Watch>>> {
        Ok(None)
    }
}

struct Shared {
    stop: AtomicBool,
    xruns: AtomicU64,
}

struct NullStream {
    info: StreamInfo,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<Option<Box<dyn DuplexCallback>>>>,
}

impl NullStream {
    fn stop(&mut self) -> Option<Box<dyn DuplexCallback>> {
        self.shared.stop.store(true, Ordering::Release);
        let thread = self.thread.take()?;
        match thread.join() {
            Ok(callback) => callback,
            Err(_) => {
                log::error!("the null audio thread panicked");
                None
            }
        }
    }
}

impl Stream for NullStream {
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

impl Drop for NullStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The device thread: a block every period, on a deadline kept from the start so the
/// rate doesn't drift with the time each block takes. A block that finishes past the next
/// deadline counts as an xrun, and the schedule restarts from now.
fn run(
    info: StreamInfo,
    mut callback: Box<dyn DuplexCallback>,
    shared: &Shared,
) -> Box<dyn DuplexCallback> {
    let period = info.period as usize;
    let period_duration =
        Duration::from_secs_f64(f64::from(info.period) / f64::from(info.sample_rate));
    let _realtime = realtime::promote_current_thread(period_duration);
    let input = vec![vec![0.0f32; period]; info.input_channels as usize];
    let mut output = vec![vec![0.0f32; period]; info.output_channels as usize];
    let mut start = Instant::now();
    let mut blocks_since_start = 0u32;
    let mut position = 0u64;
    while !shared.stop.load(Ordering::Acquire) {
        for channel in &mut output {
            channel.fill(0.0);
        }
        callback.process(DuplexBlock {
            frames: period,
            input: &input,
            output: &mut output,
            time: BlockTime {
                host_time_ns: host_time_ns(),
                sample_position: position,
            },
        });
        position += period as u64;
        blocks_since_start += 1;
        let deadline = start + period_duration * blocks_since_start;
        let now = Instant::now();
        if now > deadline + period_duration {
            shared.xruns.fetch_add(1, Ordering::Relaxed);
            start = now;
            blocks_since_start = 0;
        } else if deadline > now {
            std::thread::sleep(deadline - now);
        }
    }
    callback
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::downcast_callback;

    #[derive(Default)]
    struct Recorder {
        prepared: Option<StreamInfo>,
        blocks: u64,
        frames: u64,
        last_position: u64,
        /// The block count, for the test thread to wait on while the stream runs.
        processed: Arc<AtomicU64>,
    }

    impl DuplexCallback for Recorder {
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
            self.blocks += 1;
            self.frames += block.frames as u64;
            self.last_position = block.time.sample_position;
            self.processed.store(self.blocks, Ordering::Release);
        }
    }

    fn config(rate: u32, period: u32) -> StreamConfig {
        StreamConfig {
            input_device: None,
            output_device: Some(NULL_DEVICE_ID.into()),
            sample_rate: rate,
            period,
            input_channels: 0,
            output_channels: 2,
            share_mode: Default::default(),
            client_name: None,
        }
    }

    #[test]
    fn the_null_device_runs_at_its_rate_and_hands_the_callback_back() {
        const BLOCKS: u64 = 20;
        let processed = Arc::new(AtomicU64::new(0));
        let recorder = Box::new(Recorder {
            processed: processed.clone(),
            ..Recorder::default()
        });
        let opened = Instant::now();
        let stream = NullBackend
            .open(&config(48_000, 480), recorder, Arc::new(|_| {}))
            .map_err(|(error, _)| error)
            .unwrap();
        assert_eq!(stream.info().period, 480);
        assert_eq!(stream.info().input_channels, 0);
        // Waits for the blocks rather than sleeping a fixed time: a loaded machine may
        // run the device late, but never early.
        let limit = opened + Duration::from_secs(10);
        while processed.load(Ordering::Acquire) < BLOCKS {
            assert!(Instant::now() < limit, "the null device stalled");
            std::thread::sleep(Duration::from_millis(1));
        }
        // The first block runs at once and each one after it a 10 ms period later.
        let elapsed = opened.elapsed();
        assert!(
            elapsed >= Duration::from_millis(10) * (BLOCKS as u32 - 1),
            "{BLOCKS} blocks in {elapsed:?}"
        );
        let recorder = downcast_callback::<Recorder>(stream.close()).unwrap();
        assert_eq!(recorder.prepared.unwrap().sample_rate, 48_000);
        assert!(recorder.blocks >= BLOCKS);
        assert_eq!(recorder.frames, recorder.blocks * 480);
        assert_eq!(recorder.last_position, (recorder.blocks - 1) * 480);
    }

    #[test]
    fn an_unknown_device_is_refused_with_the_callback() {
        let mut wrong = config(48_000, 64);
        wrong.output_device = Some("speakers".into());
        let recorder = Box::<Recorder>::default();
        let Err((error, callback)) = NullBackend.open(&wrong, recorder, Arc::new(|_| {})) else {
            panic!("opened an unknown device");
        };
        assert_eq!(error, AudioError::NoSuchDevice("speakers".into()));
        assert!(downcast_callback::<Recorder>(callback).is_some());
    }
}
