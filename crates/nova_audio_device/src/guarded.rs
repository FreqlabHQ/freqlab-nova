//! The one way a device calls the stream's callback: behind a panic guard that latches.
//!
//! Device callbacks are foreign entry points (a CoreAudio IOProc, a JACK or PipeWire
//! process callback, an ASIO buffer switch) or the body of the stream's own real-time
//! thread. A panic in the callback must neither unwind into the driver nor kill the
//! thread, and a callback that panicked mid-block is never called again: the device plays
//! silence and the stream's owner hears [`DeviceEvent::CallbackFailed`].
//!
//! The event sink is the caller's code too, called from threads of the API's own (a
//! dispatch queue, a COM notification, a sound server's loop): each event reaches it
//! behind the plain guard, so a panicking sink loses that event and nothing else.
//!
//! [`crate::backend`] wraps every backend in [`GuardedBackend`], so no backend calls a
//! callback or a sink any other way and none needs a guard of its own for them. A backend
//! guards only its own code, where the API calls straight into it (an IOProc, a process
//! callback). The wrapper also checks, once for every API, that the rate is in
//! [`SAMPLE_RATES`].

use std::sync::Arc;

use nova_format_runtime::{FaultLatch, Outcome, guard};

use crate::{
    AudioApi, AudioBackend, AudioError, AudioResult, DeviceEvent, DeviceInfo, DuplexBlock,
    DuplexCallback, EventSink, OpenError, SAMPLE_RATES, Stream, StreamConfig, StreamInfo, Watch,
};

/// Stands in for a callback a stream could not hand back, because its device thread
/// could not be joined.
pub(crate) struct Lost;

impl DuplexCallback for Lost {
    fn prepare(&mut self, _info: &StreamInfo) {}
    fn process(&mut self, _block: DuplexBlock<'_>) {}
}

/// The caller's callback as the backends see it.
struct Guarded {
    callback: Box<dyn DuplexCallback>,
    latch: FaultLatch,
    events: EventSink,
}

impl DuplexCallback for Guarded {
    fn prepare(&mut self, info: &StreamInfo) {
        self.callback.prepare(info);
    }

    fn process(&mut self, block: DuplexBlock<'_>) {
        let DuplexBlock {
            frames,
            input,
            output,
            time,
        } = block;
        let callback = &mut self.callback;
        let outcome = self.latch.run("the audio callback", || {
            callback.process(DuplexBlock {
                frames,
                input,
                output: &mut *output,
                time,
            });
        });
        match outcome {
            Outcome::Ran(()) => {}
            // Blocks arrive zeroed, so only the block the panic interrupted needs clearing.
            Outcome::Panicked => {
                for channel in output.iter_mut() {
                    let frames = frames.min(channel.len());
                    channel[..frames].fill(0.0);
                }
                report_failure(&self.events);
            }
            Outcome::Latched => {}
        }
    }
}

/// Tells the stream's owner, from a thread of its own: the sink may take locks or close
/// the stream, neither of which the device thread can wait for. The panic has already
/// cost this block its deadline, so starting a thread here costs nothing more.
fn report_failure(events: &EventSink) {
    let events = events.clone();
    let spawned = std::thread::Builder::new()
        .name("nova audio fault".into())
        .spawn(move || events(DeviceEvent::CallbackFailed));
    if let Err(error) = spawned {
        log::error!("no thread to report the failed audio callback on: {error}");
    }
}

/// The caller's sink as the backends see it: a panic in it stays here.
fn guarded_sink(events: EventSink) -> EventSink {
    Arc::new(move |event| guard("the audio device event sink", (), || events(event)))
}

/// The caller's own callback out of what a backend hands back.
fn unwrap(callback: Box<dyn DuplexCallback>) -> Box<dyn DuplexCallback> {
    let callback: Box<dyn std::any::Any> = callback;
    match callback.downcast::<Guarded>() {
        Ok(guarded) => guarded.callback,
        // Only `Lost` is ever handed back in place of what a backend was given.
        Err(_) => Box::new(Lost),
    }
}

/// A backend whose streams call their callbacks through the guard.
pub(crate) struct GuardedBackend(pub(crate) Box<dyn AudioBackend>);

impl AudioBackend for GuardedBackend {
    fn api(&self) -> AudioApi {
        self.0.api()
    }

    fn devices(&self) -> AudioResult<Vec<DeviceInfo>> {
        self.0.devices()
    }

    fn open(
        &self,
        config: &StreamConfig,
        callback: Box<dyn DuplexCallback>,
        events: EventSink,
    ) -> Result<Box<dyn Stream>, OpenError> {
        if !SAMPLE_RATES.contains(&config.sample_rate) {
            return Err((
                AudioError::Unsupported(format!("{} Hz", config.sample_rate)),
                callback,
            ));
        }
        let events = guarded_sink(events);
        let guarded = Box::new(Guarded {
            callback,
            latch: FaultLatch::new(),
            events: events.clone(),
        });
        match self.0.open(config, guarded, events) {
            Ok(stream) => Ok(Box::new(GuardedStream(stream))),
            Err((error, callback)) => Err((error, unwrap(callback))),
        }
    }

    fn watch(&self, events: EventSink) -> AudioResult<Option<Box<dyn Watch>>> {
        self.0.watch(guarded_sink(events))
    }
}

struct GuardedStream(Box<dyn Stream>);

impl Stream for GuardedStream {
    fn info(&self) -> &StreamInfo {
        self.0.info()
    }

    fn xruns(&self) -> u64 {
        self.0.xruns()
    }

    fn workgroup(&self) -> Option<nova_plugin_api::AudioWorkgroup> {
        self.0.workgroup()
    }

    fn close(self: Box<Self>) -> Box<dyn DuplexCallback> {
        unwrap(self.0.close())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::{NULL_DEVICE_ID, ShareMode, downcast_callback};

    /// Writes a full-scale block, and panics halfway through its third.
    struct Faulty {
        calls: Arc<AtomicU32>,
    }

    impl DuplexCallback for Faulty {
        fn prepare(&mut self, _info: &StreamInfo) {}

        fn process(&mut self, block: DuplexBlock<'_>) {
            let call = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
            for channel in block.output.iter_mut() {
                channel[..block.frames].fill(1.0);
            }
            assert!(call < 3, "injected fault");
        }
    }

    fn sink() -> (EventSink, Arc<Mutex<Vec<DeviceEvent>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let events = seen.clone();
        (
            Arc::new(move |event| events.lock().unwrap().push(event)),
            seen,
        )
    }

    fn wait_for(seen: &Mutex<Vec<DeviceEvent>>) -> Vec<DeviceEvent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while seen.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        seen.lock().unwrap().clone()
    }

    #[test]
    fn a_panicking_callback_is_silenced_never_called_again_and_reported() {
        let calls = Arc::new(AtomicU32::new(0));
        let (events, seen) = sink();
        let mut guarded = Guarded {
            callback: Box::new(Faulty {
                calls: calls.clone(),
            }),
            latch: FaultLatch::new(),
            events,
        };
        let run = |guarded: &mut Guarded| {
            let mut output = vec![vec![0.0f32; 8]; 2];
            guarded.process(DuplexBlock {
                frames: 8,
                input: &[],
                output: &mut output,
                time: Default::default(),
            });
            output
        };
        assert_eq!(run(&mut guarded), vec![vec![1.0; 8]; 2]);
        assert_eq!(run(&mut guarded), vec![vec![1.0; 8]; 2]);
        // The block it panicked in was half written: the device gets silence.
        assert_eq!(run(&mut guarded), vec![vec![0.0; 8]; 2]);
        assert_eq!(run(&mut guarded), vec![vec![0.0; 8]; 2]);
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        assert_eq!(wait_for(&seen), vec![DeviceEvent::CallbackFailed]);
    }

    #[test]
    fn a_stream_survives_its_callback_panicking_and_hands_it_back() {
        let calls = Arc::new(AtomicU32::new(0));
        let (events, seen) = sink();
        let backend = crate::backend(AudioApi::Null).unwrap();
        let stream = backend
            .open(
                &StreamConfig {
                    input_device: None,
                    output_device: Some(NULL_DEVICE_ID.into()),
                    sample_rate: 48_000,
                    period: 64,
                    input_channels: 0,
                    output_channels: 2,
                    share_mode: ShareMode::default(),
                    client_name: None,
                },
                Box::new(Faulty {
                    calls: calls.clone(),
                }),
                events,
            )
            .map_err(|(error, _)| error)
            .unwrap();
        assert_eq!(wait_for(&seen), vec![DeviceEvent::CallbackFailed]);
        // The device thread is still running blocks, none of which reach the callback.
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        let callback = stream.close();
        assert!(downcast_callback::<Faulty>(callback).is_some());
    }

    /// A backend that reports events from `watch` and `open`, on the caller's thread, as
    /// an API's notification thread would.
    struct Reporting;

    struct Idle(StreamInfo, Box<dyn DuplexCallback>);

    impl Stream for Idle {
        fn info(&self) -> &StreamInfo {
            &self.0
        }
        fn xruns(&self) -> u64 {
            0
        }
        fn close(self: Box<Self>) -> Box<dyn DuplexCallback> {
            self.1
        }
    }

    struct Watching;
    impl Watch for Watching {}

    impl AudioBackend for Reporting {
        fn api(&self) -> AudioApi {
            AudioApi::Null
        }

        fn devices(&self) -> AudioResult<Vec<DeviceInfo>> {
            Ok(Vec::new())
        }

        fn open(
            &self,
            config: &StreamConfig,
            callback: Box<dyn DuplexCallback>,
            events: EventSink,
        ) -> Result<Box<dyn Stream>, OpenError> {
            events(DeviceEvent::DeviceLost("gone".into()));
            let info = StreamInfo {
                api: AudioApi::Null,
                input_device: None,
                output_device: None,
                sample_rate: config.sample_rate,
                period: config.period,
                input_channels: 0,
                output_channels: config.output_channels,
                input_latency: 0,
                output_latency: 0,
                share_mode: None,
                joined_devices: false,
                unsynced_devices: false,
            };
            Ok(Box::new(Idle(info, callback)))
        }

        fn watch(&self, events: EventSink) -> AudioResult<Option<Box<dyn Watch>>> {
            events(DeviceEvent::DevicesChanged);
            events(DeviceEvent::DefaultDeviceChanged);
            Ok(Some(Box::new(Watching)))
        }
    }

    #[test]
    fn a_panicking_event_sink_loses_that_event_and_nothing_else() {
        let backend = GuardedBackend(Box::new(Reporting));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink: EventSink = {
            let seen = seen.clone();
            Arc::new(move |event| {
                assert_ne!(event, DeviceEvent::DevicesChanged, "injected fault");
                seen.lock().unwrap().push(event);
            })
        };
        // Neither call unwinds into what stands in for the API's thread.
        assert!(backend.watch(sink.clone()).is_ok());
        let stream = backend.open(
            &StreamConfig {
                input_device: None,
                output_device: None,
                sample_rate: 48_000,
                period: 64,
                input_channels: 0,
                output_channels: 2,
                share_mode: ShareMode::default(),
                client_name: None,
            },
            Box::new(Faulty {
                calls: Arc::default(),
            }),
            sink,
        );
        assert!(stream.is_ok());
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                DeviceEvent::DefaultDeviceChanged,
                DeviceEvent::DeviceLost("gone".into())
            ]
        );
    }

    #[test]
    fn a_rate_that_is_no_rate_is_refused_by_every_api() {
        for api in AudioApi::available() {
            let Ok(backend) = crate::backend(api) else {
                continue;
            };
            for sample_rate in [0, 4_000, 1_000_000] {
                let Err((error, callback)) = backend.open(
                    &StreamConfig {
                        input_device: None,
                        output_device: None,
                        sample_rate,
                        period: 64,
                        input_channels: 0,
                        output_channels: 2,
                        share_mode: ShareMode::default(),
                        client_name: None,
                    },
                    Box::new(Faulty {
                        calls: Arc::default(),
                    }),
                    Arc::new(|_| {}),
                ) else {
                    panic!("{api} opened at {sample_rate} Hz");
                };
                assert!(
                    matches!(error, AudioError::Unsupported(_)),
                    "{api}: {error}"
                );
                assert!(downcast_callback::<Faulty>(callback).is_some());
            }
        }
    }

    #[test]
    fn a_refused_open_hands_the_callers_own_callback_back() {
        let backend = crate::backend(AudioApi::Null).unwrap();
        let Err((_, callback)) = backend.open(
            &StreamConfig {
                input_device: None,
                output_device: Some("speakers".into()),
                sample_rate: 48_000,
                period: 64,
                input_channels: 0,
                output_channels: 2,
                share_mode: ShareMode::default(),
                client_name: None,
            },
            Box::new(Faulty {
                calls: Arc::default(),
            }),
            Arc::new(|_| {}),
        ) else {
            panic!("opened an unknown device");
        };
        assert!(downcast_callback::<Faulty>(callback).is_some());
    }
}
