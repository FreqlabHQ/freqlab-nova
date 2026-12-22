//! Reading and setting CoreAudio object properties, and the device facts the backend
//! lists and opens with.

use std::mem::size_of;
use std::ptr::{NonNull, addr_of};
use std::time::{Duration, Instant};

use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectPropertyScope, AudioObjectPropertySelector,
    AudioObjectSetPropertyData, kAudioDevicePropertyAvailableNominalSampleRates,
    kAudioDevicePropertyBufferFrameSize, kAudioDevicePropertyBufferFrameSizeRange,
    kAudioDevicePropertyDeviceUID, kAudioDevicePropertyLatency,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertySafetyOffset,
    kAudioDevicePropertyStreamConfiguration, kAudioDevicePropertyStreams,
    kAudioHardwarePropertyDevices, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyElementName, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
    kAudioStreamPropertyVirtualFormat,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioValueRange,
    kAudioFormatFlagIsFloat, kAudioFormatLinearPCM,
};
use objc2_core_foundation::CFRetained;

use super::{AGGREGATE_UID_PREFIX, CFStringRef, COMMON_RATES, OSStatus, SETTLE_TIMEOUT};
use crate::{AudioApi, AudioError, AudioResult, DeviceInfo, StreamConfig};

pub(super) fn address(
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

pub(super) fn os_error(context: &str, status: OSStatus) -> AudioError {
    AudioError::Os {
        context: context.to_string(),
        code: i64::from(status),
    }
}

/// A fixed-size property.
pub(super) fn get<T: Copy>(
    object: AudioObjectID,
    selector: u32,
    scope: u32,
) -> Result<T, OSStatus> {
    let mut address = address(selector, scope);
    let mut value = std::mem::MaybeUninit::<T>::uninit();
    let mut size = size_of::<T>() as u32;
    // SAFETY: the buffer is `size` bytes; CoreAudio writes at most that many.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&mut address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(value.as_mut_ptr().cast()),
        )
    };
    if status != 0 {
        return Err(status);
    }
    if size as usize != size_of::<T>() {
        return Err(-1);
    }
    // SAFETY: CoreAudio filled all of it (checked above).
    Ok(unsafe { value.assume_init() })
}

/// An array property of `T`s.
pub(super) fn get_array<T: Copy>(
    object: AudioObjectID,
    selector: u32,
    scope: u32,
) -> Result<Vec<T>, OSStatus> {
    let bytes = get_bytes(object, selector, scope)?;
    let count = bytes.len() / size_of::<T>();
    // SAFETY: the bytes hold `count` `T`s as CoreAudio wrote them; read unaligned since the
    // byte buffer's alignment is u64's, which may be less than `T`'s.
    Ok((0..count)
        .map(|index| unsafe { bytes.as_ptr().cast::<T>().add(index).read_unaligned() })
        .collect())
}

/// A variable-size property, in a buffer aligned for any CoreAudio struct.
pub(super) fn get_bytes(
    object: AudioObjectID,
    selector: u32,
    scope: u32,
) -> Result<AlignedBytes, OSStatus> {
    let mut address = address(selector, scope);
    let mut size = 0u32;
    // SAFETY: valid address and out size.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            object,
            NonNull::from(&mut address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
        )
    };
    if status != 0 {
        return Err(status);
    }
    let mut bytes = AlignedBytes::new(size as usize);
    if size == 0 {
        return Ok(bytes);
    }
    // SAFETY: the buffer holds `size` bytes.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&mut address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(bytes.as_mut_ptr().cast()),
        )
    };
    if status != 0 {
        return Err(status);
    }
    bytes.len = size as usize;
    Ok(bytes)
}

/// Bytes aligned to 8, for property data that holds structs with pointers or doubles.
pub(super) struct AlignedBytes {
    words: Vec<u64>,
    len: usize,
}

impl AlignedBytes {
    fn new(len: usize) -> Self {
        Self {
            words: vec![0; len.div_ceil(8)],
            len,
        }
    }

    fn len(&self) -> usize {
        self.len
    }

    fn as_ptr(&self) -> *const u8 {
        self.words.as_ptr().cast()
    }

    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.words.as_mut_ptr().cast()
    }
}

pub(super) fn set<T>(
    object: AudioObjectID,
    selector: u32,
    scope: u32,
    value: &T,
) -> Result<(), OSStatus> {
    let mut address = address(selector, scope);
    // SAFETY: `value` is a live `T` of the declared size.
    let status = unsafe {
        AudioObjectSetPropertyData(
            object,
            NonNull::from(&mut address),
            0,
            std::ptr::null(),
            size_of::<T>() as u32,
            NonNull::from(value).cast(),
        )
    };
    if status == 0 { Ok(()) } else { Err(status) }
}

/// A `CFStringRef` property.
pub(super) fn get_string(object: AudioObjectID, selector: u32) -> Option<String> {
    let raw: CFStringRef = get(object, selector, kAudioObjectPropertyScopeGlobal).ok()?;
    let raw = NonNull::new(raw.cast_mut())?;
    // SAFETY: CoreAudio returns string properties retained, as a CFString.
    let string = unsafe { CFRetained::from_raw(raw) };
    Some(string.to_string())
}

pub(super) fn system_devices() -> AudioResult<Vec<AudioObjectID>> {
    get_array::<AudioObjectID>(
        kAudioObjectSystemObject as AudioObjectID,
        kAudioHardwarePropertyDevices,
        kAudioObjectPropertyScopeGlobal,
    )
    .map_err(|status| os_error("listing the audio devices", status))
}

pub(super) fn default_device(selector: u32) -> Option<AudioObjectID> {
    get::<AudioObjectID>(
        kAudioObjectSystemObject as AudioObjectID,
        selector,
        kAudioObjectPropertyScopeGlobal,
    )
    .ok()
    .filter(|&device| device != 0)
}

/// The channel counts of each of the device's streams in `scope`, in order.
pub(super) fn stream_channels(device: AudioObjectID, scope: u32) -> Vec<u32> {
    let Ok(bytes) = get_bytes(device, kAudioDevicePropertyStreamConfiguration, scope) else {
        return Vec::new();
    };
    if bytes.len() < size_of::<u32>() {
        return Vec::new();
    }
    let list = bytes.as_ptr().cast::<AudioBufferList>();
    // SAFETY: CoreAudio wrote an AudioBufferList with `mNumberBuffers` entries into the
    // buffer, which is aligned for it.
    unsafe { buffer_list_channels(list, bytes.len()) }
}

/// The channels of each buffer of `list`, reading no further than `len` bytes.
///
/// # Safety
///
/// `list` points at `len` readable bytes holding an `AudioBufferList`.
pub(super) unsafe fn buffer_list_channels(list: *const AudioBufferList, len: usize) -> Vec<u32> {
    // SAFETY: the count is the first field.
    let count = unsafe { (*list).mNumberBuffers } as usize;
    // SAFETY: a field of the list.
    let first = unsafe { addr_of!((*list).mBuffers) }.cast::<AudioBuffer>();
    let header = first as usize - list as usize;
    let fits = len.saturating_sub(header) / size_of::<AudioBuffer>();
    (0..count.min(fits))
        // SAFETY: within the bytes, as just bounded.
        .map(|index| unsafe { (*first.add(index)).mNumberChannels })
        .collect()
}

pub(super) fn channel_names(device: AudioObjectID, scope: u32, channels: u32) -> Vec<String> {
    (1..=channels)
        .map(|channel| {
            let mut address = AudioObjectPropertyAddress {
                mSelector: kAudioObjectPropertyElementName,
                mScope: scope,
                mElement: channel,
            };
            let mut raw: CFStringRef = std::ptr::null();
            let mut size = size_of::<CFStringRef>() as u32;
            // SAFETY: an out pointer of the declared size.
            let status = unsafe {
                AudioObjectGetPropertyData(
                    device,
                    NonNull::from(&mut address),
                    0,
                    std::ptr::null(),
                    NonNull::from(&mut size),
                    NonNull::from(&mut raw).cast(),
                )
            };
            NonNull::new(raw.cast_mut())
                .filter(|_| status == 0)
                // SAFETY: a retained CFString, as CoreAudio returns names.
                .map(|raw| unsafe { CFRetained::from_raw(raw) }.to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| channel.to_string())
        })
        .collect()
}

pub(super) fn sample_rates(device: AudioObjectID) -> Vec<u32> {
    let ranges = get_array::<AudioValueRange>(
        device,
        kAudioDevicePropertyAvailableNominalSampleRates,
        kAudioObjectPropertyScopeGlobal,
    )
    .unwrap_or_default();
    let mut rates: Vec<u32> = Vec::new();
    for range in &ranges {
        if range.mMinimum == range.mMaximum {
            rates.push(range.mMinimum.round() as u32);
        } else {
            rates.extend(COMMON_RATES.iter().copied().filter(|&rate| {
                f64::from(rate) >= range.mMinimum && f64::from(rate) <= range.mMaximum
            }));
        }
    }
    rates.sort_unstable();
    rates.dedup();
    rates
}

pub(super) fn device_info(
    device: AudioObjectID,
    default_in: Option<AudioObjectID>,
    default_out: Option<AudioObjectID>,
) -> Option<DeviceInfo> {
    let id = get_string(device, kAudioDevicePropertyDeviceUID)?;
    if id.starts_with(AGGREGATE_UID_PREFIX) {
        return None;
    }
    let name = get_string(device, kAudioObjectPropertyName).unwrap_or_else(|| id.clone());
    let input_channels: u32 = stream_channels(device, kAudioObjectPropertyScopeInput)
        .iter()
        .sum();
    let output_channels: u32 = stream_channels(device, kAudioObjectPropertyScopeOutput)
        .iter()
        .sum();
    let range = get::<AudioValueRange>(
        device,
        kAudioDevicePropertyBufferFrameSizeRange,
        kAudioObjectPropertyScopeGlobal,
    )
    .ok();
    let current = get::<f64>(
        device,
        kAudioDevicePropertyNominalSampleRate,
        kAudioObjectPropertyScopeGlobal,
    )
    .map_or(0, |rate| rate.round() as u32);
    Some(DeviceInfo {
        api: AudioApi::CoreAudio,
        id,
        name,
        input_channels,
        output_channels,
        input_channel_names: channel_names(device, kAudioObjectPropertyScopeInput, input_channels),
        output_channel_names: channel_names(
            device,
            kAudioObjectPropertyScopeOutput,
            output_channels,
        ),
        sample_rates: sample_rates(device),
        current_sample_rate: current,
        min_period: range.map_or(0, |range| range.mMinimum.round() as u32),
        max_period: range.map_or(0, |range| range.mMaximum.round() as u32),
        is_default_input: input_channels > 0 && default_in == Some(device),
        is_default_output: output_channels > 0 && default_out == Some(device),
    })
}

/// The device with this UID.
pub(super) fn device_by_uid(uid: &str) -> AudioResult<AudioObjectID> {
    system_devices()?
        .into_iter()
        .find(|&device| get_string(device, kAudioDevicePropertyDeviceUID).as_deref() == Some(uid))
        .ok_or_else(|| AudioError::NoSuchDevice(uid.to_string()))
}

/// Waits until `ready` holds, polling.
pub(super) fn settle(mut ready: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !ready() {
        if start.elapsed() > SETTLE_TIMEOUT {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Whether every stream of the device in `scope` hands IOProcs 32-bit float samples.
pub(super) fn streams_are_float32(device: AudioObjectID, scope: u32) -> bool {
    let streams =
        get_array::<AudioObjectID>(device, kAudioDevicePropertyStreams, scope).unwrap_or_default();
    streams.iter().all(|&stream| {
        get::<AudioStreamBasicDescription>(
            stream,
            kAudioStreamPropertyVirtualFormat,
            kAudioObjectPropertyScopeGlobal,
        )
        .is_ok_and(|format| {
            format.mFormatID == kAudioFormatLinearPCM
                && format.mFormatFlags & kAudioFormatFlagIsFloat != 0
                && format.mBitsPerChannel == 32
        })
    })
}

pub(super) fn latency(device: AudioObjectID, scope: u32) -> u32 {
    let frames = |selector| get::<u32>(device, selector, scope).unwrap_or(0);
    frames(kAudioDevicePropertyLatency) + frames(kAudioDevicePropertySafetyOffset)
}

/// Sets the device's rate and period, waiting for a rate change to apply.
pub(super) fn configure(device: AudioObjectID, config: &StreamConfig) -> AudioResult<()> {
    let global = kAudioObjectPropertyScopeGlobal;
    let current = get::<f64>(device, kAudioDevicePropertyNominalSampleRate, global).unwrap_or(0.0);
    let wanted = f64::from(config.sample_rate);
    if (current - wanted).abs() > 0.5 {
        let rates = sample_rates(device);
        if !rates.is_empty() && !rates.contains(&config.sample_rate) {
            return Err(AudioError::Unsupported(format!(
                "{} Hz",
                config.sample_rate
            )));
        }
        set(
            device,
            kAudioDevicePropertyNominalSampleRate,
            global,
            &wanted,
        )
        .map_err(|status| os_error("setting the sample rate", status))?;
        let applied = settle(|| {
            get::<f64>(device, kAudioDevicePropertyNominalSampleRate, global)
                .is_ok_and(|rate| (rate - wanted).abs() < 0.5)
        });
        if !applied {
            return Err(AudioError::Unsupported(format!(
                "the device didn't switch to {} Hz",
                config.sample_rate
            )));
        }
    }
    let period =
        match get::<AudioValueRange>(device, kAudioDevicePropertyBufferFrameSizeRange, global) {
            Ok(range) => f64::from(config.period).clamp(range.mMinimum, range.mMaximum) as u32,
            Err(_) => config.period,
        };
    set(device, kAudioDevicePropertyBufferFrameSize, global, &period)
        .map_err(|status| os_error("setting the buffer size", status))
}
