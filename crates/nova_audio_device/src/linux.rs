//! Linux: PipeWire, JACK and ALSA, in that default order.
//!
//! Each library (`libpipewire-0.3.so.0`, `libjack.so.0`, `libasound.so.2`) is opened at run
//! time through hand-written declarations of the few functions and structs used
//! (`nova_format_runtime::system_library!`), so building a plugin or the standalone needs
//! no system development package or bindgen, and a binary started on a system without JACK
//! or PipeWire doesn't list that API.
//!
//! - [`pipewire`]: a native `pw_filter` with a port per channel, so input and output run in
//!   one graph cycle and one callback, linked to the chosen sink and source nodes. No SPA
//!   POD is built or parsed: the ports are DSP ports (32-bit float mono), which need no
//!   format negotiation, and the rate comes from each cycle's `spa_io_position`.
//! - [`jack`]: a client per stream with a port per channel, connected to the device
//!   client's ports (`system` by default).
//! - [`alsa`]: linked capture and playback PCMs on one real-time thread of Nova's.
//!
//! The APIs' notifications (JACK's, which may come on the process thread and must not call
//! back into JACK; PipeWire's process cycle; ALSA's real-time thread) only set flags. A
//! [`Monitor`] thread per stream or watch turns them into [`DeviceEvent`]s.

mod alsa;
mod jack;
mod pipewire;

use std::ffi::CString;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use parking_lot::{Condvar, Mutex};

use crate::{
    AudioApi, AudioBackend, AudioError, AudioResult, DeviceEvent, EventSink, Watch, app_name,
};

/// The Linux APIs this system can open now, in the default order: PipeWire and JACK when
/// their library loads and a server answers, ALSA when its library loads.
pub(crate) fn available() -> Vec<AudioApi> {
    [
        (AudioApi::PipeWire, pipewire::is_running as fn() -> bool),
        (AudioApi::Jack, jack::is_running),
        (AudioApi::Alsa, alsa::is_present),
    ]
    .into_iter()
    .filter_map(|(api, usable)| usable().then_some(api))
    .collect()
}

pub(crate) fn backend(api: AudioApi) -> AudioResult<Box<dyn AudioBackend>> {
    match api {
        AudioApi::PipeWire => Ok(Box::new(pipewire::PipeWireBackend::new()?)),
        AudioApi::Jack => Ok(Box::new(jack::JackBackend::new()?)),
        AudioApi::Alsa => Ok(Box::new(alsa::AlsaBackend::new()?)),
        _ => Err(AudioError::Unavailable {
            api,
            reason: "not a Linux API".into(),
        }),
    }
}

/// `text` for a C API, without any NUL (which no name or property passed here has).
fn c_string(text: &str) -> CString {
    // With the NULs gone the conversion can't fail.
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

/// A thread that calls `tick` every `interval` until dropped or `tick` returns `false`.
struct Monitor {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Monitor {
    fn spawn(
        name: &str,
        interval: Duration,
        mut tick: impl FnMut() -> bool + Send + 'static,
    ) -> std::io::Result<Self> {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let thread = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    let (stopped, wake) = &*stop;
                    let mut stopped = stopped.lock();
                    while !*stopped {
                        wake.wait_for(&mut stopped, interval);
                        if *stopped {
                            break;
                        }
                        let keep_going = parking_lot::MutexGuard::unlocked(&mut stopped, &mut tick);
                        if !keep_going {
                            break;
                        }
                    }
                })?
        };
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        let (stopped, wake) = &*self.stop;
        *stopped.lock() = true;
        wake.notify_all();
        if let Some(thread) = self.thread.take() {
            if thread.thread().id() == std::thread::current().id() {
                // Dropped from its own tick (a sink that closed the stream): it ends after
                // this tick returns.
                return;
            }
            if thread.join().is_err() {
                log::error!("an audio monitor thread panicked");
            }
        }
    }
}

impl Watch for Monitor {}

/// How a stream ended on its own, reported once: the first cause wins.
#[derive(Default)]
struct StreamEnd {
    ended: AtomicBool,
    event: Mutex<Option<DeviceEvent>>,
}

impl StreamEnd {
    /// Records `event` unless the stream already ended. Not for the real-time thread.
    fn end(&self, event: DeviceEvent) {
        if !self.ended.swap(true, Ordering::AcqRel) {
            *self.event.lock() = Some(event);
        }
    }

    /// Delivers the recorded event to `events`, once.
    fn report(&self, events: &EventSink) {
        let event = self.event.lock().take();
        if let Some(event) = event {
            events(event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn a_monitor_ticks_until_dropped() {
        let ticks = Arc::new(AtomicU32::new(0));
        let monitor = {
            let ticks = ticks.clone();
            Monitor::spawn("test monitor", Duration::from_millis(5), move || {
                ticks.fetch_add(1, Ordering::Relaxed);
                true
            })
            .unwrap()
        };
        std::thread::sleep(Duration::from_millis(60));
        drop(monitor);
        let seen = ticks.load(Ordering::Relaxed);
        assert!(seen >= 2, "{seen} ticks");
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(ticks.load(Ordering::Relaxed), seen);
    }

    #[test]
    fn a_stream_end_is_reported_once_with_its_first_cause() {
        let end = StreamEnd::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let events: EventSink = {
            let seen = seen.clone();
            Arc::new(move |event| seen.lock().push(event))
        };
        end.report(&events);
        end.end(DeviceEvent::DeviceLost("hw:CARD=USB,DEV=0".into()));
        end.end(DeviceEvent::RestartNeeded("later".into()));
        end.report(&events);
        end.report(&events);
        assert_eq!(
            *seen.lock(),
            vec![DeviceEvent::DeviceLost("hw:CARD=USB,DEV=0".into())]
        );
    }

    #[test]
    fn apis_without_their_library_or_server_are_left_out() {
        // Whatever this machine has, the order is PipeWire, JACK, ALSA, and an API is only
        // listed when its library loads (and, for the servers, one answers).
        let apis = available();
        let order = [AudioApi::PipeWire, AudioApi::Jack, AudioApi::Alsa];
        let positions: Vec<usize> = apis
            .iter()
            .map(|api| order.iter().position(|o| o == api).unwrap())
            .collect();
        assert!(positions.windows(2).all(|w| w[0] < w[1]), "{apis:?}");
        // A backend is made exactly when its library loads.
        let loads = order.map(|api| backend(api).is_ok());
        assert_eq!(
            apis.contains(&AudioApi::PipeWire),
            loads[0] && pipewire::is_running()
        );
        assert_eq!(
            apis.contains(&AudioApi::Jack),
            loads[1] && jack::is_running()
        );
        assert_eq!(apis.contains(&AudioApi::Alsa), loads[2]);
        for (api, loads) in order.into_iter().zip(loads) {
            if !loads {
                assert!(matches!(
                    backend(api).err(),
                    Some(AudioError::Unavailable { api: unavailable, .. }) if unavailable == api
                ));
            }
        }
    }
}
