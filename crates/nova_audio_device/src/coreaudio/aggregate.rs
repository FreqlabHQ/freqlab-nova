//! The private aggregate device that joins a separate input and output device.

use std::ptr::NonNull;
use std::sync::atomic::Ordering;

use objc2_core_audio::{
    AudioHardwareCreateAggregateDevice, AudioHardwareDestroyAggregateDevice, AudioObjectID,
    kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceMainSubDeviceKey,
    kAudioAggregateDeviceNameKey, kAudioAggregateDeviceSubDeviceListKey,
    kAudioAggregateDeviceUIDKey, kAudioSubDeviceDriftCompensationKey, kAudioSubDeviceUIDKey,
};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFString, CFType};

use super::AGGREGATE_UID_PREFIX;
use super::property::os_error;
use crate::AudioResult;

/// A private aggregate of an input and an output device, destroyed on drop.
pub(super) struct Aggregate(pub(super) AudioObjectID);

impl Aggregate {
    /// Joins the two devices as a device called `name`.
    pub(super) fn create(name: &str, input_uid: &str, output_uid: &str) -> AudioResult<Self> {
        use std::sync::atomic::AtomicUsize;
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let uid = format!(
            "{AGGREGATE_UID_PREFIX}.{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let key = |key: &std::ffi::CStr| CFString::from_str(&key.to_string_lossy());
        let string = |text: &str| CFString::from_str(text);
        let one = CFNumber::new_i32(1);
        // The output is the clock; the input is resampled to it.
        let output_entry = CFDictionary::<CFString, CFType>::from_slices(
            &[&*key(kAudioSubDeviceUIDKey)],
            &[string(output_uid).as_ref()],
        );
        let input_entry = CFDictionary::<CFString, CFType>::from_slices(
            &[
                &*key(kAudioSubDeviceUIDKey),
                &*key(kAudioSubDeviceDriftCompensationKey),
            ],
            &[string(input_uid).as_ref(), one.as_ref()],
        );
        let subdevices =
            CFArray::<CFType>::from_objects(&[output_entry.as_ref(), input_entry.as_ref()]);
        let name = string(name);
        let uid_string = string(&uid);
        let main = string(output_uid);
        let description = CFDictionary::<CFString, CFType>::from_slices(
            &[
                &*key(kAudioAggregateDeviceUIDKey),
                &*key(kAudioAggregateDeviceNameKey),
                &*key(kAudioAggregateDeviceIsPrivateKey),
                &*key(kAudioAggregateDeviceMainSubDeviceKey),
                &*key(kAudioAggregateDeviceSubDeviceListKey),
            ],
            &[
                uid_string.as_ref(),
                name.as_ref(),
                one.as_ref(),
                main.as_ref(),
                subdevices.as_ref(),
            ],
        );
        let mut device: AudioObjectID = 0;
        // SAFETY: a description dictionary of the documented keys; an out ID.
        let status = unsafe {
            AudioHardwareCreateAggregateDevice(description.as_opaque(), NonNull::from(&mut device))
        };
        if status != 0 || device == 0 {
            return Err(os_error("joining the input and output devices", status));
        }
        Ok(Self(device))
    }
}

impl Drop for Aggregate {
    fn drop(&mut self) {
        // SAFETY: the aggregate this value created.
        let status = unsafe { AudioHardwareDestroyAggregateDevice(self.0) };
        if status != 0 {
            log::warn!("couldn't remove the joined audio device (status {status})");
        }
    }
}
