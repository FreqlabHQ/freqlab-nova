//! WASAPI endpoints: finding them, describing them as [`DeviceInfo`]s, and the wave formats
//! they are opened with.
//!
//! An endpoint is one direction of one device ("Speakers (USB Audio)", "Microphone (USB
//! Audio)"), so each is listed as a device with only inputs or only outputs. Its ID is the
//! endpoint ID string, stable across reboots and re-plugs on the same port.

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_EXCLUSIVE, DEVICE_STATE_ACTIVE, EDataFlow, IAudioClient, IAudioClient3,
    IDeviceTopology, IMMDevice, IMMDeviceEnumerator, IMMEndpoint, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eCapture, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows_core::{GUID, Interface, PCWSTR};

use crate::convert::SampleFormat;
use crate::win::{os_error, take_string, wide};
use crate::{AudioApi, AudioError, AudioResult, DeviceInfo, STANDARD_RATES};

/// The longest period offered: the standalone's `--period-size` limit. WASAPI states none
/// for event-driven streams below its 2-second exclusive buffer.
pub(super) const MAX_PERIOD: u32 = 8192;

/// `REFERENCE_TIME` units (100 ns) in a second.
const HNS_PER_SECOND: i64 = 10_000_000;

/// The sample formats tried for exclusive mode, best first: float, then integers from the
/// widest. WASAPI has no converter in exclusive mode, so the device must take one of them
/// as it is.
const EXCLUSIVE_FORMATS: [ExclusiveFormat; 5] = [
    ExclusiveFormat {
        bits: 32,
        valid_bits: 32,
        float: true,
    },
    ExclusiveFormat {
        bits: 32,
        valid_bits: 32,
        float: false,
    },
    ExclusiveFormat {
        bits: 32,
        valid_bits: 24,
        float: false,
    },
    ExclusiveFormat {
        bits: 24,
        valid_bits: 24,
        float: false,
    },
    ExclusiveFormat {
        bits: 16,
        valid_bits: 16,
        float: false,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ExclusiveFormat {
    bits: u16,
    valid_bits: u16,
    float: bool,
}

/// Which way an endpoint goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Input,
    Output,
}

impl Direction {
    fn flow(self) -> EDataFlow {
        match self {
            Direction::Input => eCapture,
            Direction::Output => eRender,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Direction::Input => "input",
            Direction::Output => "output",
        }
    }
}

pub(super) fn enumerator() -> AudioResult<IMMDeviceEnumerator> {
    // SAFETY: the system's endpoint enumerator, in this thread's apartment (or the MTA
    // `ensure_mta` keeps).
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|error| os_error("creating the audio endpoint enumerator", &error))
}

/// The endpoint `id`, or the system's default for `direction`, if it is active and goes
/// that way.
pub(super) fn find(
    enumerator: &IMMDeviceEnumerator,
    id: Option<&str>,
    direction: Direction,
) -> AudioResult<IMMDevice> {
    let missing = || {
        AudioError::NoSuchDevice(
            id.map_or_else(|| format!("default {}", direction.name()), str::to_string),
        )
    };
    // SAFETY: COM calls on a live enumerator with a null-terminated ID.
    let device = unsafe {
        match id {
            Some(id) => enumerator.GetDevice(PCWSTR(wide(id).as_ptr())),
            None => enumerator.GetDefaultAudioEndpoint(direction.flow(), eConsole),
        }
    }
    .map_err(|_| missing())?;
    // SAFETY: COM calls on the endpoint just found.
    let (state, flow) = unsafe {
        let state = device.GetState().map_err(|_| missing())?;
        let flow = device
            .cast::<IMMEndpoint>()
            .and_then(|endpoint| endpoint.GetDataFlow());
        (state, flow)
    };
    if state != DEVICE_STATE_ACTIVE {
        return Err(missing());
    }
    if flow.is_ok_and(|flow| flow != direction.flow()) {
        return Err(AudioError::Unsupported(format!(
            "{} is not an {} device",
            id.unwrap_or_default(),
            direction.name()
        )));
    }
    Ok(device)
}

/// Whether the system still lists endpoint `id` as active.
pub(super) fn is_active(id: &str) -> bool {
    let Ok(enumerator) = enumerator() else {
        return false;
    };
    // SAFETY: COM calls on a live enumerator with a null-terminated ID, and on the
    // endpoint it returns.
    unsafe {
        enumerator
            .GetDevice(PCWSTR(wide(id).as_ptr()))
            .and_then(|device| device.GetState())
            .is_ok_and(|state| state == DEVICE_STATE_ACTIVE)
    }
}

pub(super) fn id_of(device: &IMMDevice) -> AudioResult<String> {
    // SAFETY: a COM call on a live endpoint; the string is freed by `take_string`.
    unsafe { device.GetId() }
        .map(take_string)
        .map_err(|error| os_error("reading an endpoint's ID", &error))
}

pub(super) fn activate(device: &IMMDevice) -> AudioResult<IAudioClient> {
    // SAFETY: a COM call on a live endpoint, no activation parameters.
    unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }
        .map_err(|error| os_error("opening an audio endpoint", &error))
}

/// Every active endpoint, outputs first.
pub(super) fn list() -> AudioResult<Vec<DeviceInfo>> {
    let enumerator = enumerator()?;
    let mut devices = Vec::new();
    for direction in [Direction::Output, Direction::Input] {
        let default = find(&enumerator, None, direction)
            .and_then(|device| id_of(&device))
            .ok();
        // SAFETY: COM calls on a live enumerator and the collection it returns.
        let endpoints = unsafe {
            enumerator
                .EnumAudioEndpoints(direction.flow(), DEVICE_STATE_ACTIVE)
                .and_then(|collection| {
                    let count = collection.GetCount()?;
                    (0..count)
                        .map(|index| collection.Item(index))
                        .collect::<Result<Vec<_>, _>>()
                })
        }
        .map_err(|error| os_error("listing audio endpoints", &error))?;
        for endpoint in endpoints {
            match describe(&endpoint, direction) {
                Ok(mut device) => {
                    let is_default = default.as_deref() == Some(device.id.as_str());
                    match direction {
                        Direction::Input => device.is_default_input = is_default,
                        Direction::Output => device.is_default_output = is_default,
                    }
                    devices.push(device);
                }
                // An endpoint that went away or can't be opened while listing.
                Err(error) => log::warn!("skipping an audio endpoint: {error}"),
            }
        }
    }
    Ok(devices)
}

fn describe(device: &IMMDevice, direction: Direction) -> AudioResult<DeviceInfo> {
    let id = id_of(device)?;
    let name = friendly_name(device).unwrap_or_else(|| id.clone());
    let client = activate(device)?;
    let mix = MixFormat::of(&client)?;
    let channels = u32::from(mix.channels());
    let channel_names = speaker_names(mix.channel_mask(), mix.channels());

    let mut sample_rates: Vec<u32> = STANDARD_RATES
        .into_iter()
        .filter(|&rate| negotiate_exclusive(&client, rate, &mix).is_some())
        .collect();
    sample_rates.push(mix.rate());
    sample_rates.sort_unstable();
    sample_rates.dedup();

    // Exclusive mode's minimum, or IAudioClient3's shared one when that is shorter.
    let (_, exclusive_minimum) = device_periods(&client, mix.rate())?;
    let min_period = shared_engine_periods(&client, &mix).map_or(exclusive_minimum, |shared| {
        exclusive_minimum.min(shared.minimum)
    });
    let (input_channels, output_channels, input_channel_names, output_channel_names) =
        match direction {
            Direction::Input => (channels, 0, channel_names, Vec::new()),
            Direction::Output => (0, channels, Vec::new(), channel_names),
        };
    Ok(DeviceInfo {
        api: AudioApi::Wasapi,
        id,
        name,
        input_channels,
        output_channels,
        input_channel_names,
        output_channel_names,
        sample_rates,
        current_sample_rate: mix.rate(),
        min_period: min_period.min(MAX_PERIOD),
        max_period: MAX_PERIOD,
        is_default_input: false,
        is_default_output: false,
    })
}

fn friendly_name(device: &IMMDevice) -> Option<String> {
    // SAFETY: COM calls on a live endpoint; the PROPVARIANT is cleared and the string
    // freed (by `take_string`) on every path.
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let mut value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let name = PropVariantToStringAlloc(&value).ok().map(take_string);
        if let Err(error) = PropVariantClear(&mut value) {
            log::warn!("clearing an endpoint's name failed: {error}");
        }
        name.filter(|name| !name.is_empty())
    }
}

/// The endpoint's engine period (what a shared stream gets an event for) and its shortest
/// exclusive period, in frames at `rate`.
pub(super) fn device_periods(client: &IAudioClient, rate: u32) -> AudioResult<(u32, u32)> {
    let (mut engine, mut minimum) = (0i64, 0i64);
    // SAFETY: a COM call on a live client with two out pointers.
    unsafe { client.GetDevicePeriod(Some(&mut engine), Some(&mut minimum)) }
        .map_err(|error| os_error("reading an endpoint's period", &error))?;
    Ok((
        frames_of(engine, rate).max(1),
        frames_of_rounding_up(minimum, rate).max(1),
    ))
}

/// IAudioClient3's shared-mode periods, in frames at the mix rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SharedPeriods {
    pub(super) default: u32,
    /// The step between the periods the engine takes.
    pub(super) fundamental: u32,
    pub(super) minimum: u32,
    pub(super) maximum: u32,
}

impl SharedPeriods {
    /// The engine's period nearest above `period`: within its range, a whole number of
    /// fundamentals.
    pub(super) fn align(&self, period: u32) -> u32 {
        let period = period.clamp(self.minimum, self.maximum);
        let aligned = period.div_ceil(self.fundamental) * self.fundamental;
        if aligned > self.maximum {
            self.maximum / self.fundamental * self.fundamental
        } else {
            aligned
        }
    }
}

/// IAudioClient3's shared-mode periods for `mix`. `None` before Windows 10 or when the
/// driver has no small periods (its minimum is its default).
pub(super) fn shared_engine_periods(
    client: &IAudioClient,
    mix: &MixFormat,
) -> Option<SharedPeriods> {
    let client = client.cast::<IAudioClient3>().ok()?;
    let (mut default, mut fundamental, mut minimum, mut maximum) = (0, 0, 0, 0);
    // SAFETY: a COM call on a live client with the mix format it returned and four out
    // pointers.
    unsafe {
        client.GetSharedModeEnginePeriod(
            mix.as_ptr(),
            &mut default,
            &mut fundamental,
            &mut minimum,
            &mut maximum,
        )
    }
    .ok()?;
    (fundamental > 0 && minimum < default && minimum <= maximum).then_some(SharedPeriods {
        default,
        fundamental,
        minimum,
        maximum,
    })
}

/// The endpoint's clock, as the hardware it is on: endpoints on one device instance (a USB
/// interface, an HD Audio codec) share a clock, so input and output on it need no drift
/// correction. `None` when the topology doesn't say.
pub(super) fn clock_domain(device: &IMMDevice) -> Option<String> {
    // SAFETY: COM calls on a live endpoint; the string is freed by `take_string`.
    let path = unsafe {
        let topology = device.Activate::<IDeviceTopology>(CLSCTX_ALL, None).ok()?;
        let connector = topology.GetConnector(0).ok()?;
        take_string(connector.GetDeviceIdConnectedTo().ok()?)
    };
    (!path.is_empty()).then(|| device_instance(&path))
}

/// The device instance part of a kernel-streaming interface path, lower case: the path
/// without its `#{interface class}\reference` tail.
fn device_instance(interface_path: &str) -> String {
    let path = interface_path.to_lowercase();
    match path.rfind("#{") {
        Some(end) => path[..end].to_string(),
        None => path,
    }
}

/// The format WASAPI mixes an endpoint at, freed on drop.
pub(super) struct MixFormat(*mut WAVEFORMATEX);

impl MixFormat {
    pub(super) fn of(client: &IAudioClient) -> AudioResult<Self> {
        // SAFETY: a COM call on a live client; the format is freed in `drop`.
        unsafe { client.GetMixFormat() }
            .map(Self)
            .map_err(|error| os_error("reading an endpoint's format", &error))
    }

    pub(super) fn as_ptr(&self) -> *const WAVEFORMATEX {
        self.0
    }

    fn header(&self) -> WAVEFORMATEX {
        // SAFETY: GetMixFormat returned a valid WAVEFORMATEX (packed, so read unaligned).
        unsafe { self.0.read_unaligned() }
    }

    /// The extensible part, when the format has one.
    fn extensible(&self) -> Option<WAVEFORMATEXTENSIBLE> {
        let header = self.header();
        let extensible = u32::from(header.wFormatTag) == WAVE_FORMAT_EXTENSIBLE
            && usize::from(header.cbSize) >= EXTENSIBLE_EXTRA;
        // SAFETY: a WAVE_FORMAT_EXTENSIBLE header with the extension's size behind it.
        extensible.then(|| unsafe { self.0.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() })
    }

    pub(super) fn channels(&self) -> u16 {
        self.header().nChannels
    }

    pub(super) fn rate(&self) -> u32 {
        self.header().nSamplesPerSec
    }

    pub(super) fn channel_mask(&self) -> u32 {
        self.extensible().map_or(0, |format| format.dwChannelMask)
    }

    pub(super) fn sample_format(&self) -> Option<SampleFormat> {
        let header = self.header();
        match self.extensible() {
            Some(format) => {
                // SAFETY: every member of this union is a u16.
                let valid_bits = unsafe { format.Samples.wValidBitsPerSample };
                sample_format(format.SubFormat, header.wBitsPerSample, valid_bits)
            }
            None => {
                let subformat = match u32::from(header.wFormatTag) {
                    WAVE_FORMAT_IEEE_FLOAT => KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
                    _ => KSDATAFORMAT_SUBTYPE_PCM,
                };
                sample_format(subformat, header.wBitsPerSample, header.wBitsPerSample)
            }
        }
    }
}

impl Drop for MixFormat {
    fn drop(&mut self) {
        // SAFETY: GetMixFormat allocated it with CoTaskMemAlloc; freed once.
        unsafe { CoTaskMemFree(Some(self.0 as *const _)) };
    }
}

/// The bytes WAVEFORMATEXTENSIBLE adds to WAVEFORMATEX (its `cbSize`).
const EXTENSIBLE_EXTRA: usize =
    std::mem::size_of::<WAVEFORMATEXTENSIBLE>() - std::mem::size_of::<WAVEFORMATEX>();

/// The sample format Nova converts for a subformat and its container and valid bits.
fn sample_format(subformat: GUID, bits: u16, valid_bits: u16) -> Option<SampleFormat> {
    if subformat == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
        return (bits == 32).then_some(SampleFormat::F32);
    }
    if subformat != KSDATAFORMAT_SUBTYPE_PCM {
        return None;
    }
    match (bits, valid_bits) {
        (16, 16) => Some(SampleFormat::I16),
        (24, 24) => Some(SampleFormat::I24),
        // WASAPI puts 24 (or 20) valid bits in the top of the container.
        (32, 16..=32) => Some(SampleFormat::I32),
        _ => None,
    }
}

/// A WAVEFORMATEXTENSIBLE for `format` at `rate`, with the endpoint's channels and mask (or
/// the first `channels` speakers when it has none).
pub(super) fn wave_format(
    format: ExclusiveFormat,
    rate: u32,
    channels: u16,
    channel_mask: u32,
) -> WAVEFORMATEXTENSIBLE {
    let block_align = channels * format.bits / 8;
    let channel_mask = if channel_mask != 0 {
        channel_mask
    } else {
        1u32.checked_shl(u32::from(channels))
            .map_or(u32::MAX, |bit| bit - 1)
    };
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * u32::from(block_align),
            nBlockAlign: block_align,
            wBitsPerSample: format.bits,
            cbSize: EXTENSIBLE_EXTRA as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: format.valid_bits,
        },
        dwChannelMask: channel_mask,
        SubFormat: if format.float {
            KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        } else {
            KSDATAFORMAT_SUBTYPE_PCM
        },
    }
}

/// Float at `rate` in the mix format's layout: what a shared stream asks for, converted by
/// the engine (`AUTOCONVERTPCM`).
pub(super) fn shared_float_format(rate: u32, mix: &MixFormat) -> WAVEFORMATEXTENSIBLE {
    wave_format(
        EXCLUSIVE_FORMATS[0],
        rate,
        mix.channels(),
        mix.channel_mask(),
    )
}

/// The first of [`EXCLUSIVE_FORMATS`] the endpoint takes at `rate` exclusively, with the
/// mix format's channels.
pub(super) fn negotiate_exclusive(
    client: &IAudioClient,
    rate: u32,
    mix: &MixFormat,
) -> Option<(WAVEFORMATEXTENSIBLE, SampleFormat)> {
    EXCLUSIVE_FORMATS.into_iter().find_map(|candidate| {
        let format = wave_format(candidate, rate, mix.channels(), mix.channel_mask());
        // SAFETY: a COM call on a live client with a complete WAVEFORMATEXTENSIBLE; no
        // closest match is asked for (exclusive mode never gives one).
        let supported =
            unsafe { client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &format.Format, None) };
        let sample_format = sample_format(format.SubFormat, candidate.bits, candidate.valid_bits)?;
        (supported.0 == 0).then_some((format, sample_format))
    })
}

/// A `REFERENCE_TIME` (100 ns units) in frames at `rate`, to the nearest frame.
pub(super) fn frames_of(duration: i64, rate: u32) -> u32 {
    let rate = i64::from(rate);
    ((duration * rate + HNS_PER_SECOND / 2) / HNS_PER_SECOND).clamp(0, i64::from(u32::MAX)) as u32
}

/// As [`frames_of`], rounding up: a minimum period rounded down to frames is shorter than
/// the minimum (132 frames for 3 ms at 44.1 kHz), and `IAudioClient::Initialize` takes no
/// exclusive period below it.
pub(super) fn frames_of_rounding_up(duration: i64, rate: u32) -> u32 {
    let rate = i64::from(rate);
    ((duration * rate + HNS_PER_SECOND - 1) / HNS_PER_SECOND).clamp(0, i64::from(u32::MAX)) as u32
}

/// `frames` at `rate` as a `REFERENCE_TIME`, rounding up so it is never short a frame.
pub(super) fn duration_of(frames: u32, rate: u32) -> i64 {
    let rate = i64::from(rate.max(1));
    (i64::from(frames) * HNS_PER_SECOND + rate - 1) / rate
}

/// Speaker names for the bits of a channel mask, in channel order; `Channel n` past the
/// mask's speakers. Empty when there is no mask.
fn speaker_names(channel_mask: u32, channels: u16) -> Vec<String> {
    const SPEAKERS: [&str; 18] = [
        "Front Left",
        "Front Right",
        "Front Center",
        "LFE",
        "Back Left",
        "Back Right",
        "Front Left of Center",
        "Front Right of Center",
        "Back Center",
        "Side Left",
        "Side Right",
        "Top Center",
        "Top Front Left",
        "Top Front Center",
        "Top Front Right",
        "Top Back Left",
        "Top Back Center",
        "Top Back Right",
    ];
    if channel_mask == 0 {
        return Vec::new();
    }
    let mut speakers = SPEAKERS
        .iter()
        .enumerate()
        .filter(|(bit, _)| channel_mask & (1 << bit) != 0)
        .map(|(_, name)| name.to_string());
    (1..=channels)
        .map(|channel| {
            speakers
                .next()
                .unwrap_or_else(|| format!("Channel {channel}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_convert_to_whole_frames() {
        assert_eq!(frames_of(100_000, 48_000), 480);
        assert_eq!(frames_of(30_000, 44_100), 132);
        assert_eq!(frames_of_rounding_up(30_000, 44_100), 133);
        assert_eq!(duration_of(480, 48_000), 100_000);
        // Never a frame short when Windows converts it back.
        assert!(frames_of(duration_of(133, 44_100), 44_100) >= 133);
    }

    #[test]
    fn wave_formats_are_complete_and_consistent() {
        let format = wave_format(EXCLUSIVE_FORMATS[2], 96_000, 2, 0);
        let header = format.Format;
        assert_eq!({ header.nBlockAlign }, 8);
        assert_eq!({ header.nAvgBytesPerSec }, 768_000);
        assert_eq!(usize::from(header.cbSize), 22);
        assert_eq!({ format.dwChannelMask }, 0b11);
        // SAFETY: every member of the union is a u16.
        assert_eq!(unsafe { format.Samples.wValidBitsPerSample }, 24);
        assert_eq!(
            sample_format(format.SubFormat, 32, 24),
            Some(SampleFormat::I32),
            "24 valid bits in 32 convert as 32-bit"
        );
        assert_eq!(
            sample_format(KSDATAFORMAT_SUBTYPE_PCM, 24, 24),
            Some(SampleFormat::I24)
        );
        assert_eq!(sample_format(KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, 64, 64), None);
    }

    #[test]
    fn small_shared_periods_align_to_the_engine() {
        // A typical HD Audio driver at 48 kHz: 10 ms default, 2.67 ms steps from 2.67 ms.
        let periods = SharedPeriods {
            default: 480,
            fundamental: 128,
            minimum: 128,
            maximum: 480,
        };
        assert_eq!(periods.align(64), 128);
        assert_eq!(periods.align(129), 256);
        assert_eq!(periods.align(256), 256);
        assert_eq!(periods.align(470), 384);
        assert_eq!(periods.align(4096), 384);
    }

    #[test]
    fn channel_masks_name_their_speakers() {
        assert_eq!(speaker_names(0b11, 2), ["Front Left", "Front Right"]);
        // 5.1 with side speakers (KSAUDIO_SPEAKER_5POINT1_SURROUND).
        assert_eq!(
            speaker_names(0x60F, 6),
            [
                "Front Left",
                "Front Right",
                "Front Center",
                "LFE",
                "Side Left",
                "Side Right"
            ]
        );
        assert_eq!(speaker_names(0b100, 2), ["Front Center", "Channel 2"]);
        assert!(speaker_names(0, 2).is_empty());
    }

    #[test]
    fn endpoints_on_one_device_instance_share_a_clock() {
        let render = r"\\?\USB#VID_1235&PID_8211&MI_00#7&1a2b&0&0000#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\global";
        let capture = r"\\?\usb#vid_1235&pid_8211&mi_00#7&1a2b&0&0000#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\input";
        let other = r"\\?\hdaudio#func_01&ven_10ec#4&2b4b&0&0001#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\erealtekwave";
        assert_eq!(device_instance(render), device_instance(capture));
        assert_ne!(device_instance(render), device_instance(other));
        assert_eq!(device_instance("no-class"), "no-class");
    }
}
