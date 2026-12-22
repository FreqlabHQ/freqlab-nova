//! ALSA PCM devices, through `libasound.so.2`.
//!
//! Devices are the PCMs ALSA's name hints list as `hw:` (direct, the device's own formats)
//! and `plughw:` (converted by ALSA), plus `default`. Their IDs are the PCM names, which
//! hints give by card ID (`hw:CARD=PCH,DEV=0`), stable across reboots and plug order, unlike
//! card indices. Any other PCM name (`null`, `dmix:...`) opens too.
//!
//! A stream opens a capture and a playback PCM at the same rate and period, links them
//! (`snd_pcm_link`) when they are on one card so they start and stop together on one clock,
//! and runs both on one real-time thread of Nova's: read a period, call back, write it. The
//! format is the first of float, 32, 24 and 16 bits the device takes, converted to and from
//! Nova's channels by [`crate::convert`]. An xrun is recovered with `snd_pcm_recover`, counted,
//! and the pair restarted; a device that is gone (`-ENODEV`) ends the thread, and the
//! stream's [`Monitor`] reports it.
//!
//! Capture and playback on different cards run unlinked on their own clocks, without drift
//! correction ([`crate::StreamInfo::unsynced_devices`]): the slower side's xruns are
//! recovered as they come.

mod devices;
mod ffi;
mod stream;

use std::time::Duration;

use crate::linux::Monitor;
use crate::{
    AudioApi, AudioBackend, AudioError, AudioResult, DeviceEvent, DeviceInfo, DuplexCallback,
    EventSink, OpenError, Stream, StreamConfig, Watch,
};
use devices::{device_info, listed_hints, name_hints, probe};
use ffi::*;
use stream::{AlsaStream, Direction, Io};

const MIN_PERIOD: u32 = 16;
const MAX_PERIOD: u32 = 8192;

fn unavailable(reason: impl Into<String>) -> AudioError {
    AudioError::Unavailable {
        api: AudioApi::Alsa,
        reason: reason.into(),
    }
}

/// True when `libasound` loads (every ALSA system has it).
pub(super) fn is_present() -> bool {
    Asound::get().is_ok()
}

pub(super) struct AlsaBackend {
    alsa: &'static Asound,
}

impl AlsaBackend {
    pub(super) fn new() -> AudioResult<Self> {
        Ok(Self {
            alsa: Asound::get()
                .map_err(|reason| unavailable(format!("libasound.so.2: {reason}")))?,
        })
    }
}

impl AudioBackend for AlsaBackend {
    fn api(&self) -> AudioApi {
        AudioApi::Alsa
    }

    /// Probes each device, so a device another application holds lists without the
    /// direction it holds.
    fn devices(&self) -> AudioResult<Vec<DeviceInfo>> {
        let hints = listed_hints(name_hints(self.alsa)?);
        Ok(hints
            .iter()
            .filter_map(|hint| {
                let input = hint
                    .input
                    .then(|| probe(self.alsa, &hint.name, Direction::Capture).ok())
                    .flatten();
                let output = hint
                    .output
                    .then(|| probe(self.alsa, &hint.name, Direction::Playback).ok())
                    .flatten();
                (input.is_some() || output.is_some())
                    .then(|| device_info(hint, input.as_ref(), output.as_ref()))
            })
            .collect())
    }

    fn open(
        &self,
        config: &StreamConfig,
        mut callback: Box<dyn DuplexCallback>,
        events: EventSink,
    ) -> Result<Box<dyn Stream>, OpenError> {
        let io = match Io::open(self.alsa, config) {
            Ok(io) => io,
            Err(error) => return Err((error, callback)),
        };
        let info = io.info.clone();
        callback.prepare(&info);
        AlsaStream::start(io, callback, events)
    }

    /// Cards coming and going, from `/proc/asound/cards` once a second.
    fn watch(&self, events: EventSink) -> AudioResult<Option<Box<dyn Watch>>> {
        let read = || std::fs::read_to_string("/proc/asound/cards").unwrap_or_default();
        let mut cards = read();
        let monitor = Monitor::spawn("nova alsa watch", Duration::from_secs(1), move || {
            let now = read();
            if now != cards {
                cards = now;
                events(DeviceEvent::DevicesChanged);
            }
            true
        })
        .map_err(|error| AudioError::thread("the ALSA watch thread", &error))?;
        Ok(Some(Box::new(monitor)))
    }
}
