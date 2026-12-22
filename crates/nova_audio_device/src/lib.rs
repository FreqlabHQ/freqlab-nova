//! Audio devices for Nova's standalone app: one duplex callback per device cycle, with input
//! and output in the same call, on a real-time thread.
//!
//! Each platform API is a [`AudioBackend`]: CoreAudio on macOS; WASAPI (shared or exclusive,
//! event-driven) and, behind the opt-in `asio` feature, ASIO on Windows; JACK, PipeWire and
//! ALSA on Linux. [`AudioApi::Null`] is a timer-driven device with no hardware, for
//! `--no-audio` and tests. A backend lists devices, opens a [`Stream`] that calls a
//! [`DuplexCallback`] with non-interleaved `f32` buffers, and reports device changes
//! ([`DeviceEvent`]) on a non-real-time thread.
//!
//! The callback is owned by the stream while it runs and handed back by [`Stream::close`]
//! (or with the error when [`AudioBackend::open`] fails), so what it holds outlives device
//! restarts.
//!
//! Device IDs are each API's stable ID: the CoreAudio device UID, the WASAPI endpoint ID, the
//! ASIO driver's CLSID, the JACK client or ALSA PCM name. Names are for people and for the
//! fallback when an ID is gone (a device re-plugged on another port on some systems).

mod guarded;
mod null;
mod pieces;
mod quirks;
mod realtime;

#[cfg(target_os = "macos")]
mod coreaudio;

// Device formats and the input join, for the backends that hand over raw buffers (WASAPI,
// ASIO, ALSA); built everywhere under test so their tests run on any machine.
#[cfg(any(windows, target_os = "linux", test))]
mod convert;
#[cfg(any(windows, test))]
mod input_join;

#[cfg(windows)]
mod wasapi;
#[cfg(windows)]
mod win;

#[cfg(all(windows, feature = "asio"))]
mod asio;

#[cfg(target_os = "linux")]
mod linux;

use std::any::Any;
use std::fmt;
use std::sync::Arc;

/// The rates a device is asked about when its API has no list to give (WASAPI exclusive
/// mode, ASIO, ALSA).
#[cfg(any(windows, target_os = "linux"))]
const STANDARD_RATES: [u32; 10] = [
    22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000,
];

/// Now on the host clock, in nanoseconds: the clock [`BlockTime::host_time_ns`] is on, and
/// the one `nova_midi_device` stamps messages with.
pub use nova_format_runtime::clock::now_ns as host_time_ns;
pub use null::NULL_DEVICE_ID;
pub use pieces::{Pieces, pieces};

/// The audio APIs Nova can drive. Which are compiled in depends on the platform (and, for
/// ASIO, the `asio` feature): [`AudioApi::available`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AudioApi {
    /// Core Audio (macOS).
    CoreAudio,
    /// WASAPI, shared or exclusive, event-driven (Windows).
    Wasapi,
    /// ASIO drivers (Windows, with the `asio` feature).
    Asio,
    /// A JACK server (Linux).
    Jack,
    /// A PipeWire server (Linux).
    PipeWire,
    /// ALSA PCMs, driven directly (Linux).
    Alsa,
    /// No hardware: a thread that calls the callback at the stream's rate.
    Null,
}

impl AudioApi {
    /// Every API, in the order the IDs are documented.
    pub const ALL: [AudioApi; 7] = [
        AudioApi::CoreAudio,
        AudioApi::Wasapi,
        AudioApi::Asio,
        AudioApi::Jack,
        AudioApi::PipeWire,
        AudioApi::Alsa,
        AudioApi::Null,
    ];

    /// The ID used on the command line (`--audio-api`) and in saved settings.
    pub fn id(self) -> &'static str {
        match self {
            AudioApi::CoreAudio => "coreaudio",
            AudioApi::Wasapi => "wasapi",
            AudioApi::Asio => "asio",
            AudioApi::Jack => "jack",
            AudioApi::PipeWire => "pipewire",
            AudioApi::Alsa => "alsa",
            AudioApi::Null => "null",
        }
    }

    /// The name shown in the settings page.
    pub fn display_name(self) -> &'static str {
        match self {
            AudioApi::CoreAudio => "Core Audio",
            AudioApi::Wasapi => "Windows Audio (WASAPI)",
            AudioApi::Asio => "ASIO",
            AudioApi::Jack => "JACK",
            AudioApi::PipeWire => "PipeWire",
            AudioApi::Alsa => "ALSA",
            AudioApi::Null => "No audio device",
        }
    }

    /// The API with this ID, ignoring case.
    pub fn from_id(id: &str) -> Option<AudioApi> {
        AudioApi::ALL
            .into_iter()
            .find(|api| api.id().eq_ignore_ascii_case(id.trim()))
    }

    /// The APIs this build can open, the platform's default first: CoreAudio; WASAPI then
    /// ASIO (with the `asio` feature); PipeWire, JACK, then ALSA. [`AudioApi::Null`] is
    /// last everywhere.
    #[allow(
        clippy::vec_init_then_push,
        reason = "which pushes there are depends on the platform, which `vec![]` can't spell"
    )]
    pub fn available() -> Vec<AudioApi> {
        let mut apis = Vec::new();
        #[cfg(target_os = "macos")]
        apis.push(AudioApi::CoreAudio);
        #[cfg(windows)]
        apis.push(AudioApi::Wasapi);
        #[cfg(all(windows, feature = "asio"))]
        apis.push(AudioApi::Asio);
        #[cfg(target_os = "linux")]
        apis.extend(linux::available());
        apis.push(AudioApi::Null);
        apis
    }
}

impl fmt::Display for AudioApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// What went wrong talking to an audio API.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioError {
    /// The API isn't in this build or on this system (no JACK server, no ASIO driver).
    Unavailable {
        /// The API asked for.
        api: AudioApi,
        /// Why it can't be used, for people.
        reason: String,
    },
    /// No device has this ID.
    NoSuchDevice(String),
    /// The device refused the configuration (rate, period, channels, exclusive mode).
    Unsupported(String),
    /// The device is in use by another application (WASAPI exclusive mode, ALSA `hw:`).
    Busy(String),
    /// The system's microphone permission is denied (macOS).
    PermissionDenied,
    /// An OS call failed: what was being done, and the OS's status code.
    Os {
        /// What was being done, as a phrase ("starting the ALSA audio thread").
        context: String,
        /// The OS or API status code, or -1 when there was none.
        code: i64,
    },
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AudioError::Unavailable { api, reason } => {
                write!(f, "{} is not available: {reason}", api.display_name())
            }
            AudioError::NoSuchDevice(id) => write!(f, "no audio device {id}"),
            AudioError::Unsupported(what) => write!(f, "the device can't do that: {what}"),
            AudioError::Busy(device) => write!(f, "{device} is in use by another application"),
            AudioError::PermissionDenied => f.write_str(
                "microphone access is denied; allow it in System Settings > Privacy & Security",
            ),
            AudioError::Os { context, code } => write!(f, "{context} failed (status {code})"),
        }
    }
}

impl std::error::Error for AudioError {}

impl AudioError {
    /// A thread a backend needs didn't start. `what` names it after "starting":
    /// "the ALSA audio thread".
    pub(crate) fn thread(what: &str, error: &std::io::Error) -> Self {
        AudioError::Os {
            context: format!("starting {what}"),
            code: error.raw_os_error().map_or(-1, i64::from),
        }
    }
}

/// A result whose error is an [`AudioError`].
pub type AudioResult<T> = Result<T, AudioError>;

/// One device as an API lists it. A device may have inputs, outputs or both.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceInfo {
    /// The API that lists it.
    pub api: AudioApi,
    /// The API's stable ID (see the crate docs).
    pub id: String,
    /// The name shown to people; not unique, and not stable across systems.
    pub name: String,
    /// Input channels the device has (0 for an output-only device).
    pub input_channels: u32,
    /// Output channels the device has (0 for an input-only device).
    pub output_channels: u32,
    /// Channel names, where the API has them (`input_channels` long, or empty).
    pub input_channel_names: Vec<String>,
    /// Output channel names, where the API has them (`output_channels` long, or empty).
    pub output_channel_names: Vec<String>,
    /// The rates the device can run at, ascending. Empty when any rate goes (JACK runs at
    /// the server's, which is then the only entry).
    pub sample_rates: Vec<u32>,
    /// The rate it runs at now, or 0 when unknown.
    pub current_sample_rate: u32,
    /// The smallest period (frames per callback) it accepts, or 0 when unknown.
    pub min_period: u32,
    /// The largest period it accepts, inclusive.
    pub max_period: u32,
    /// The system's default input device.
    pub is_default_input: bool,
    /// The system's default output device.
    pub is_default_output: bool,
}

impl DeviceInfo {
    /// The rate closest to `wanted` the device lists (`wanted` itself when it lists none).
    pub fn closest_sample_rate(&self, wanted: u32) -> u32 {
        self.sample_rates
            .iter()
            .copied()
            .min_by_key(|rate| rate.abs_diff(wanted))
            .unwrap_or(wanted)
    }

    /// `period` within the device's range (`period` when the range is unknown).
    pub fn clamp_period(&self, period: u32) -> u32 {
        if self.min_period == 0 || self.max_period < self.min_period {
            return period;
        }
        period.clamp(self.min_period, self.max_period)
    }
}

/// The sample rates a stream may be opened at, in Hz.
pub const SAMPLE_RATES: std::ops::RangeInclusive<u32> = 8_000..=768_000;

/// How WASAPI shares the device. Ignored by the other APIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShareMode {
    /// Exclusive: the app owns the device at its own rate and period, for the lowest
    /// latency. Falls back to shared when another app holds the device.
    #[default]
    Exclusive,
    /// Shared with the system mixer, at the mixer's rate.
    Shared,
}

/// What to open. `None` devices mean the API's default; a device with no channels of a
/// direction is opened for the other only. Made with [`StreamConfig::new`], then set
/// field by field.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct StreamConfig {
    /// The input device's ID ([`DeviceInfo::id`]), or `None` for the API's default.
    pub input_device: Option<String>,
    /// The output device's ID, or `None` for the API's default.
    pub output_device: Option<String>,
    /// The rate asked for, within [`SAMPLE_RATES`] (every API refuses one outside it as
    /// [`AudioError::Unsupported`]). A device that only runs at another reports that in
    /// [`StreamInfo::sample_rate`].
    pub sample_rate: u32,
    /// Frames per callback asked for. The device may round it ([`StreamInfo::period`]).
    pub period: u32,
    /// Input channels wanted, at most the device's; 0 opens no input.
    pub input_channels: u32,
    /// Output channels wanted, at most the device's; 0 opens no output.
    pub output_channels: u32,
    /// How WASAPI shares the device; the other APIs ignore it.
    pub share_mode: ShareMode,
    /// The name for what the stream itself adds to the system where people may see it:
    /// the CoreAudio aggregate that joins two devices. `None` is the executable's name,
    /// which is what JACK and PipeWire clients are always called.
    pub client_name: Option<String>,
}

impl StreamConfig {
    /// The API's default devices at `sample_rate` and `period`, with no channels yet: set
    /// `input_channels`, `output_channels` or both before opening.
    pub fn new(sample_rate: u32, period: u32) -> Self {
        Self {
            input_device: None,
            output_device: None,
            sample_rate,
            period,
            input_channels: 0,
            output_channels: 0,
            share_mode: ShareMode::default(),
            client_name: None,
        }
    }
}

/// The name other applications see for a client, node or device of ours when the caller
/// gave none: the executable's, which for the standalone is the plugin's.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn app_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.file_stem()?.to_str().map(str::to_owned))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Nova".to_owned())
}

/// What a stream actually runs with, which can differ from the [`StreamConfig`]: a device
/// that runs at the system's rate, rounds the period, or has fewer channels.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamInfo {
    /// The API running the stream.
    pub api: AudioApi,
    /// The input device's ID, or `None` when the stream has no input.
    pub input_device: Option<String>,
    /// The output device's ID, or `None` when the stream has no output.
    pub output_device: Option<String>,
    /// The rate the device runs at, in Hz.
    pub sample_rate: u32,
    /// The largest block the callback is given. Blocks may be shorter (WASAPI shared
    /// mode, a device that changes its period).
    pub period: u32,
    /// Input channels the callback is given (`DuplexBlock::input`'s length).
    pub input_channels: u32,
    /// Output channels the callback fills (`DuplexBlock::output`'s length).
    pub output_channels: u32,
    /// Input latency in frames, as the API reports it (0 when unknown).
    pub input_latency: u32,
    /// Output latency in frames, as the API reports it (0 when unknown).
    pub output_latency: u32,
    /// The mode WASAPI opened the device in (exclusive may have fallen back to shared);
    /// `None` on the other APIs.
    pub share_mode: Option<ShareMode>,
    /// Input and output are separate devices on separate clocks, joined with drift
    /// correction: by the API (a CoreAudio aggregate) or by Nova's resampler (WASAPI).
    /// False where a sound server runs both in one graph on one clock (JACK, PipeWire).
    pub joined_devices: bool,
    /// Input and output are separate devices on separate clocks and nothing corrects
    /// their drift (ALSA PCMs on different cards): expect an xrun each time they have
    /// drifted a period apart.
    pub unsynced_devices: bool,
}

/// The time of a block's first frame.
///
/// How near a backend comes to it: CoreAudio, WASAPI and PipeWire pass on the device's
/// own timestamp. ASIO and JACK read the clock as the cycle starts (ASIO less the period
/// its input was captured over). ALSA reads it before waiting for the period, and with no
/// input that is when the block is written, not when it sounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BlockTime {
    /// When the first input frame was captured (or the first output frame is due, when
    /// there is no input), in nanoseconds on [`host_time_ns`]'s clock.
    pub host_time_ns: u64,
    /// Frames since the stream started.
    pub sample_position: u64,
}

/// One device cycle. Each channel buffer holds at least `frames` samples; read and write
/// `[..frames]`. Output buffers arrive zeroed.
pub struct DuplexBlock<'a> {
    /// Frames in this block, at most [`StreamInfo::period`].
    pub frames: usize,
    /// One buffer per input channel ([`StreamInfo::input_channels`] of them).
    pub input: &'a [Vec<f32>],
    /// One buffer per output channel ([`StreamInfo::output_channels`] of them), zeroed.
    pub output: &'a mut [Vec<f32>],
    /// When the block's first frame was captured or is due.
    pub time: BlockTime,
}

impl fmt::Debug for DuplexBlock<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DuplexBlock")
            .field("frames", &self.frames)
            .field("input_channels", &self.input.len())
            .field("output_channels", &self.output.len())
            .field("time", &self.time)
            .finish_non_exhaustive()
    }
}

/// The code a stream calls each device cycle, on the device's real-time thread: no
/// allocation, locks or system calls in [`DuplexCallback::process`].
pub trait DuplexCallback: Any + Send {
    /// Called once, with what the stream runs at, on the thread that calls
    /// [`AudioBackend::open`] and before `open` returns or the first block. Allocate here.
    fn prepare(&mut self, info: &StreamInfo);

    /// One device cycle.
    fn process(&mut self, block: DuplexBlock<'_>);
}

/// An open stream. Dropping it stops the device; [`Stream::close`] also returns the
/// callback.
pub trait Stream: Send {
    /// What the stream runs with, fixed for its life.
    fn info(&self) -> &StreamInfo;

    /// Overloads and dropouts the API has reported since the stream started.
    fn xruns(&self) -> u64;

    /// The device's audio workgroup (macOS 11 and later), for threads that render with
    /// the device's IO thread.
    fn workgroup(&self) -> Option<nova_plugin_api::AudioWorkgroup> {
        None
    }

    /// Stops the device, waits for the callback to finish its last block, and returns it.
    fn close(self: Box<Self>) -> Box<dyn DuplexCallback>;
}

/// A change an API reports, delivered on one of its threads (never the real-time one).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DeviceEvent {
    /// Devices were added or removed.
    DevicesChanged,
    /// The system's default input or output changed.
    DefaultDeviceChanged,
    /// A device of the running stream is gone (unplugged, its driver reset). The stream is
    /// dead: close it and open another.
    DeviceLost(String),
    /// Something else changed under the stream (another app set the device's rate, an
    /// ASIO reset request): close and reopen it with the same configuration.
    RestartNeeded(String),
    /// The stream's callback panicked. It is not called again and the device plays
    /// silence: close the stream.
    CallbackFailed,
}

/// Where an API delivers [`DeviceEvent`]s. Called from the API's threads.
pub type EventSink = Arc<dyn Fn(DeviceEvent) + Send + Sync>;

/// Keeps a hot-plug listener registered until dropped.
pub trait Watch: Send {}

/// What a failed [`AudioBackend::open`] returns: the error and the callback, untouched.
pub type OpenError = (AudioError, Box<dyn DuplexCallback>);

/// One audio API.
pub trait AudioBackend: Send {
    /// The API this backend drives.
    fn api(&self) -> AudioApi;

    /// Every device, inputs and outputs. Slow on some APIs (it may probe each one).
    ///
    /// # Errors
    ///
    /// [`AudioError::Os`] when the API's device enumeration fails, or
    /// [`AudioError::Unavailable`] when its server or driver host has gone away.
    fn devices(&self) -> AudioResult<Vec<DeviceInfo>>;

    /// Opens a stream and starts it. `events` hears about the stream's devices.
    ///
    /// # Errors
    ///
    /// Returns the error with `callback`, untouched:
    ///
    /// - [`AudioError::Unsupported`] for a rate outside [`SAMPLE_RATES`], or a rate, period,
    ///   channel count or sample format the device refuses;
    /// - [`AudioError::NoSuchDevice`] when no device has a configured ID;
    /// - [`AudioError::Busy`] when another application holds the device;
    /// - [`AudioError::PermissionDenied`] when input needs a microphone permission the user
    ///   denied;
    /// - [`AudioError::Os`] when an OS call or the audio thread's start fails.
    fn open(
        &self,
        config: &StreamConfig,
        callback: Box<dyn DuplexCallback>,
        events: EventSink,
    ) -> Result<Box<dyn Stream>, OpenError>;

    /// Listens for devices coming and going, and the default device changing, until the
    /// returned value drops. `None` when the API has no notifications (the settings page
    /// then rescans when it opens).
    ///
    /// # Errors
    ///
    /// [`AudioError::Os`] when the API refuses the listener's registration or the watch
    /// thread doesn't start.
    fn watch(&self, events: EventSink) -> AudioResult<Option<Box<dyn Watch>>>;
}

/// The backend for `api`, or why there is none in this build or on this system. Its
/// streams call their callbacks behind a panic guard ([`DeviceEvent::CallbackFailed`]).
///
/// # Errors
///
/// [`AudioError::Unavailable`] when `api` isn't compiled into this build or its server isn't
/// running (JACK, PipeWire) or present (ALSA); [`AudioError::Os`] when COM can't be set up
/// on the calling thread (WASAPI).
pub fn backend(api: AudioApi) -> AudioResult<Box<dyn AudioBackend>> {
    let unavailable = |reason: &str| AudioError::Unavailable {
        api,
        reason: reason.to_string(),
    };
    let backend: Box<dyn AudioBackend> = match api {
        AudioApi::Null => Box::new(null::NullBackend),
        #[cfg(target_os = "macos")]
        AudioApi::CoreAudio => Box::new(coreaudio::CoreAudioBackend),
        #[cfg(windows)]
        AudioApi::Wasapi => wasapi::backend()?,
        #[cfg(all(windows, feature = "asio"))]
        AudioApi::Asio => asio::backend()?,
        #[cfg(all(windows, not(feature = "asio")))]
        AudioApi::Asio => {
            return Err(unavailable(
                "this build has no ASIO support (the `asio` feature is off)",
            ));
        }
        #[cfg(target_os = "linux")]
        AudioApi::Jack | AudioApi::PipeWire | AudioApi::Alsa => linux::backend(api)?,
        #[allow(
            unreachable_patterns,
            reason = "reachable wherever an API above is compiled out"
        )]
        _ => return Err(unavailable("not on this platform")),
    };
    Ok(Box::new(guarded::GuardedBackend(backend)))
}

/// The callback a failed open or a closed stream hands back, as the type it was opened
/// with. `None` when it is another type.
pub fn downcast_callback<C: DuplexCallback>(callback: Box<dyn DuplexCallback>) -> Option<Box<C>> {
    let callback: Box<dyn Any> = callback;
    callback.downcast().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_ids_round_trip_and_ignore_case() {
        for api in AudioApi::ALL {
            assert_eq!(AudioApi::from_id(api.id()), Some(api));
        }
        assert_eq!(AudioApi::from_id(" CoreAudio "), Some(AudioApi::CoreAudio));
        assert_eq!(AudioApi::from_id("directsound"), None);
    }

    #[test]
    fn the_platform_default_comes_first_and_null_last() {
        let apis = AudioApi::available();
        assert_eq!(apis.last(), Some(&AudioApi::Null));
        #[cfg(target_os = "macos")]
        assert_eq!(apis[0], AudioApi::CoreAudio);
        #[cfg(windows)]
        assert_eq!(apis[0], AudioApi::Wasapi);
    }

    #[test]
    fn rates_and_periods_snap_to_what_the_device_takes() {
        let device = DeviceInfo {
            api: AudioApi::Null,
            id: "d".into(),
            name: "D".into(),
            input_channels: 0,
            output_channels: 2,
            input_channel_names: Vec::new(),
            output_channel_names: Vec::new(),
            sample_rates: vec![44_100, 48_000, 96_000],
            current_sample_rate: 48_000,
            min_period: 32,
            max_period: 2048,
            is_default_input: false,
            is_default_output: true,
        };
        assert_eq!(device.closest_sample_rate(47_000), 48_000);
        assert_eq!(device.closest_sample_rate(200_000), 96_000);
        assert_eq!(device.clamp_period(16), 32);
        assert_eq!(device.clamp_period(4096), 2048);
        assert_eq!(device.clamp_period(256), 256);
    }

    #[test]
    fn a_callback_comes_back_as_its_own_type() {
        struct Counter(u32);
        impl DuplexCallback for Counter {
            fn prepare(&mut self, _info: &StreamInfo) {}
            fn process(&mut self, _block: DuplexBlock<'_>) {
                self.0 += 1;
            }
        }
        let boxed: Box<dyn DuplexCallback> = Box::new(Counter(7));
        assert_eq!(downcast_callback::<Counter>(boxed).map(|c| c.0), Some(7));
    }
}
