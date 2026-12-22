//! CoreAudio: an IOProc on the device (`AudioDeviceCreateIOProcID`), which receives input
//! and output in the same call when they are one device. Separate input and output devices
//! are joined in a private aggregate device with drift compensation on the input, the way
//! Apple recommends (two separate streams would drift apart).
//!
//! The HAL hands IOProcs Float32 buffers, interleaved per stream; `IoState` converts them
//! to and from the non-interleaved channels the callback sees. Listeners report devices
//! dying (`DeviceIsAlive`), overloads (xruns) and rate changes made by other apps.

#![expect(
    non_upper_case_globals,
    reason = "Apple's constants keep their names, in patterns too"
)]

use std::ffi::c_void;
use std::time::Duration;

use objc2_core_audio::{
    AudioObjectID, kAudioHardwarePropertyDefaultInputDevice,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyDevices,
    kAudioObjectSystemObject,
};
use objc2_core_foundation::CFString;

use crate::{
    AudioApi, AudioBackend, AudioResult, DeviceInfo, DuplexCallback, EventSink, OpenError, Stream,
    StreamConfig, Watch,
};
use listen::Listeners;
use property::{default_device, device_info, system_devices};
use stream::CoreAudioStream;

mod aggregate;
mod listen;
mod property;
mod stream;

type OSStatus = i32;

/// A `CFStringRef` as a property holds it.
type CFStringRef = *const CFString;

/// The rates offered when a device lists a continuous range, as the Audio MIDI Setup app
/// shows them.
const COMMON_RATES: [u32; 15] = [
    8_000, 11_025, 16_000, 22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000,
    352_800, 384_000, 705_600, 768_000,
];

/// The UID prefix of the private aggregate devices this backend makes.
const AGGREGATE_UID_PREFIX: &str = "com.freqlab.nova.standalone.aggregate";

/// How long a device may take to apply a new rate, or an aggregate to come up.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(2);

unsafe extern "C" {
    fn os_release(object: *mut c_void);
}

pub(crate) struct CoreAudioBackend;

impl AudioBackend for CoreAudioBackend {
    fn api(&self) -> AudioApi {
        AudioApi::CoreAudio
    }

    fn devices(&self) -> AudioResult<Vec<DeviceInfo>> {
        let default_in = default_device(kAudioHardwarePropertyDefaultInputDevice);
        let default_out = default_device(kAudioHardwarePropertyDefaultOutputDevice);
        Ok(system_devices()?
            .into_iter()
            .filter_map(|device| device_info(device, default_in, default_out))
            .collect())
    }

    fn open(
        &self,
        config: &StreamConfig,
        callback: Box<dyn DuplexCallback>,
        events: EventSink,
    ) -> Result<Box<dyn Stream>, OpenError> {
        CoreAudioStream::open(config, callback, events)
            .map(|stream| Box::new(stream) as Box<dyn Stream>)
    }

    fn watch(&self, events: EventSink) -> AudioResult<Option<Box<dyn Watch>>> {
        let system = kAudioObjectSystemObject as AudioObjectID;
        let listeners = Listeners::new(
            events,
            None,
            vec![
                (system, kAudioHardwarePropertyDevices),
                (system, kAudioHardwarePropertyDefaultInputDevice),
                (system, kAudioHardwarePropertyDefaultOutputDevice),
            ],
        )?;
        Ok(Some(Box::new(SystemWatch {
            _listeners: listeners,
        })))
    }
}

struct SystemWatch {
    _listeners: Listeners,
}

impl Watch for SystemWatch {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_list_with_their_uids_and_the_defaults() {
        // Every Mac has at least one output; a headless CI runner may have none, and then
        // the list is empty.
        let devices = CoreAudioBackend.devices().unwrap();
        for device in &devices {
            assert!(!device.id.is_empty());
            assert!(!device.id.starts_with(AGGREGATE_UID_PREFIX));
            assert_eq!(
                device.output_channel_names.len(),
                device.output_channels as usize
            );
        }
        assert!(
            devices
                .iter()
                .filter(|device| device.is_default_output)
                .count()
                <= 1
        );
    }
}
