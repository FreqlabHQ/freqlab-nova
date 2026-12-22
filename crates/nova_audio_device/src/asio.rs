//! [`AudioApi::Asio`]: Steinberg's low-latency driver API on Windows, through a host
//! written in Rust. Opt-in: the `asio` feature, off by default.
//!
//! # Licence
//!
//! Nova doesn't use or ship Steinberg's ASIO SDK: the driver interface is declared in
//! [`sys`] from its public behaviour (the vtable drivers export, the structures they take).
//! That keeps SDK code out of Nova's source and build, but it doesn't settle the licence
//! question. Steinberg licenses "ASIO interface technology" itself, not only the SDK files,
//! under its proprietary ASIO licence agreement (free, signed with Steinberg) or GPLv3, and
//! "ASIO" is its trademark. Whether a host written independently needs that licence is
//! untested. Nova's position: **enabling `asio` means accepting Steinberg's licence**.
//! Before shipping a build with it, a developer signs Steinberg's ASIO licence agreement (or
//! ships under GPLv3) and follows its trademark and notice terms.
//!
//! # Behaviour
//!
//! - Drivers are listed from the registry (`HKLM\SOFTWARE\ASIO\<name>\CLSID`); the CLSID is
//!   the device ID. A driver is both an input and an output device; a stream's input and
//!   output must be the same driver.
//! - Listing loads each driver in turn to read its channels, rates and buffer sizes, which
//!   is slow and can't happen while a stream runs (ASIO loads one driver at a time): the
//!   last listing is returned then.
//! - Every driver call but the buffer switch's runs on one single-threaded-apartment host
//!   thread that pumps messages ([`host`]). The callback runs on the driver's own thread,
//!   which the driver makes real-time.
//! - Reset requests, buffer-size changes and rate changes are [`DeviceEvent::RestartNeeded`].
//!   ASIO has no hot-plug notifications, so [`AudioBackend::watch`] gives `None`.
//!
//! [`DeviceEvent::RestartNeeded`]: crate::DeviceEvent::RestartNeeded

mod driver;
mod host;
mod registry;
mod stream;
mod sys;

use std::cell::RefCell;
use std::collections::HashMap;

use driver::Driver;
use registry::Registered;

use crate::{
    AudioApi, AudioBackend, AudioResult, DeviceInfo, DuplexCallback, EventSink, OpenError,
    STANDARD_RATES, Stream, StreamConfig, Watch,
};

pub(crate) fn backend() -> AudioResult<Box<dyn AudioBackend>> {
    Ok(Box::new(AsioBackend))
}

struct AsioBackend;

impl AudioBackend for AsioBackend {
    fn api(&self) -> AudioApi {
        AudioApi::Asio
    }

    fn devices(&self) -> AudioResult<Vec<DeviceInfo>> {
        let drivers = registry::drivers();
        host::call(move || list_on_host(&drivers))
    }

    fn open(
        &self,
        config: &StreamConfig,
        callback: Box<dyn DuplexCallback>,
        events: EventSink,
    ) -> Result<Box<dyn Stream>, OpenError> {
        stream::open(config, callback, events, registry::drivers())
    }

    fn watch(&self, _events: EventSink) -> AudioResult<Option<Box<dyn Watch>>> {
        Ok(None)
    }
}

thread_local! {
    /// The last description of each driver, by ID, on the host thread.
    static DESCRIBED: RefCell<HashMap<String, DeviceInfo>> = RefCell::new(HashMap::new());
}

/// Describes every driver (host thread), from the last listing for any that can't be
/// loaded now.
fn list_on_host(drivers: &[Registered]) -> Vec<DeviceInfo> {
    let streaming = stream::is_loaded();
    drivers
        .iter()
        .map(|registered| {
            let cached = DESCRIBED.with_borrow(|described| described.get(&registered.id).cloned());
            if streaming {
                return cached.unwrap_or_else(|| unprobed(registered));
            }
            match describe(registered) {
                Ok(info) => {
                    DESCRIBED.with_borrow_mut(|described| {
                        described.insert(registered.id.clone(), info.clone())
                    });
                    info
                }
                Err(error) => {
                    log::warn!("the ASIO driver {} can't be read: {error}", registered.name);
                    cached.unwrap_or_else(|| unprobed(registered))
                }
            }
        })
        .collect()
}

fn describe(registered: &Registered) -> AudioResult<DeviceInfo> {
    let driver = Driver::load(registered.clsid, &registered.name)?;
    let (inputs, outputs) = driver
        .channels()
        .map_err(|status| driver::error("reading the driver's channels", status))?;
    let names = |count: u32, input: bool| -> Vec<String> {
        (0..count)
            .map(|channel| {
                driver
                    .channel_info(channel, input)
                    .map(|info| driver::c_string(&info.name))
                    .unwrap_or_else(|_| format!("Channel {}", channel + 1))
            })
            .collect()
    };
    let sizes = driver.buffer_sizes().ok();
    Ok(DeviceInfo {
        api: AudioApi::Asio,
        id: registered.id.clone(),
        name: registered.name.clone(),
        input_channels: inputs,
        output_channels: outputs,
        input_channel_names: names(inputs, true),
        output_channel_names: names(outputs, false),
        sample_rates: STANDARD_RATES
            .into_iter()
            .filter(|&rate| driver.can_sample_rate(rate))
            .collect(),
        current_sample_rate: driver.sample_rate().unwrap_or(0),
        min_period: sizes.map_or(0, |sizes| sizes.minimum.max(0) as u32),
        max_period: sizes.map_or(0, |sizes| sizes.maximum.max(0) as u32),
        is_default_input: false,
        is_default_output: false,
    })
}

/// A driver known only by its registry entry.
fn unprobed(registered: &Registered) -> DeviceInfo {
    DeviceInfo {
        api: AudioApi::Asio,
        id: registered.id.clone(),
        name: registered.name.clone(),
        input_channels: 0,
        output_channels: 0,
        input_channel_names: Vec::new(),
        output_channel_names: Vec::new(),
        sample_rates: Vec::new(),
        current_sample_rate: 0,
        min_period: 0,
        max_period: 0,
        is_default_input: false,
        is_default_output: false,
    }
}
