//! One side of a stream: an endpoint with its initialised client, the format it runs in,
//! and the render or capture calls the audio thread makes on it.
//!
//! Exclusive mode opens the device at the stream's rate in its own format (no converter),
//! event-driven, with a period of the request or the device's minimum, whichever is longer,
//! aligned to what the driver takes; every event fills or drains one whole buffer. When the
//! device is busy, refuses exclusive use or takes no format Nova converts at that rate, the
//! side falls back to shared mode. Shared mode uses IAudioClient3's small periods when the
//! stream runs at the mix rate and asks for less than the engine's period, and otherwise
//! asks for float at the stream's rate and lets the engine convert.

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_SHAREMODE_EXCLUSIVE,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    IAudioCaptureClient, IAudioClient, IAudioClient3, IAudioRenderClient, IMMDevice,
    IMMDeviceEnumerator,
};
use windows_core::{HRESULT, Interface};

use super::endpoint::{self, Direction, MixFormat};
use crate::convert::SampleFormat;
use crate::win::{Event, os_error};
use crate::{AudioError, AudioResult, ShareMode};

/// What to open one side with.
pub(super) struct Request<'a> {
    /// The endpoint ID, or `None` for the system's default.
    pub(super) id: Option<&'a str>,
    pub(super) direction: Direction,
    pub(super) channels: u32,
    /// The stream's rate; 0 takes the endpoint's mix rate.
    pub(super) rate: u32,
    pub(super) period: u32,
    pub(super) mode: ShareMode,
    /// Signal an event each period. Exclusive sides always do (their buffer is one period).
    pub(super) event: bool,
}

pub(super) struct Side {
    pub(super) id: String,
    pub(super) device: IMMDevice,
    client: IAudioClient,
    io: Io,
    format: SampleFormat,
    /// Channels in each of the endpoint's frames.
    frame_channels: usize,
    /// The channels the stream uses, the frame's first.
    pub(super) channels: usize,
    pub(super) rate: u32,
    pub(super) buffer_frames: u32,
    /// Frames per event: the exclusive buffer, or the shared engine's period.
    pub(super) period: u32,
    pub(super) mode: ShareMode,
    pub(super) event: Option<Event>,
    /// The stream latency WASAPI reports, in frames.
    pub(super) latency: u32,
}

enum Io {
    Render(IAudioRenderClient),
    Capture(IAudioCaptureClient),
}

/// An initialised client and how it runs.
struct Setup {
    client: IAudioClient,
    format: SampleFormat,
    period: u32,
    mode: ShareMode,
    event: bool,
}

/// One captured packet, valid until [`Side::release_packet`].
pub(super) struct Packet<'a> {
    /// The interleaved frames, or `None` when the packet is silence.
    pub(super) data: Option<&'a [u8]>,
    pub(super) frames: u32,
    /// The device dropped frames before this packet (an overrun).
    pub(super) discontinuity: bool,
    /// When the packet's first frame was captured, on [`crate::host_time_ns`]'s clock (0 when
    /// the driver doesn't say).
    pub(super) time_ns: u64,
}

impl Side {
    pub(super) fn open(
        enumerator: &IMMDeviceEnumerator,
        request: &Request<'_>,
    ) -> AudioResult<Side> {
        let device = endpoint::find(enumerator, request.id, request.direction)?;
        let id = endpoint::id_of(&device)?;
        let client = endpoint::activate(&device)?;
        let mix = MixFormat::of(&client)?;
        let rate = request.rate;

        let mut busy = false;
        let setup = match request.mode {
            ShareMode::Exclusive => {
                match open_exclusive(&device, client, &mix, rate, request.period) {
                    Ok(setup) => Some(setup),
                    Err((reason, code)) => {
                        busy = code == Some(AUDCLNT_E_DEVICE_IN_USE);
                        log::info!(
                            "{id}: exclusive mode at {rate} Hz refused ({reason}); using shared mode"
                        );
                        None
                    }
                }
            }
            ShareMode::Shared => None,
        };
        let setup = match setup {
            Some(setup) => setup,
            None => open_shared(&device, &mix, rate, request.period, request.event).map_err(
                |error| match error {
                    AudioError::Os { code, .. }
                        if busy || code == i64::from(AUDCLNT_E_DEVICE_IN_USE.0) =>
                    {
                        AudioError::Busy(id.clone())
                    }
                    error => error,
                },
            )?,
        };

        let client = setup.client;
        // SAFETY: COM calls on the client just initialised.
        let (buffer_frames, latency) = unsafe {
            let buffer_frames = client
                .GetBufferSize()
                .map_err(|error| os_error("reading the endpoint's buffer size", &error))?;
            let latency = client
                .GetStreamLatency()
                .map_or(0, |latency| endpoint::frames_of(latency, rate));
            (buffer_frames, latency)
        };
        let event = if setup.event {
            let event = Event::new()?;
            // SAFETY: an event handle the side owns for as long as the client.
            unsafe { client.SetEventHandle(event.handle()) }
                .map_err(|error| os_error("setting the endpoint's event", &error))?;
            Some(event)
        } else {
            None
        };
        // SAFETY: COM calls on the initialised client.
        let io = unsafe {
            match request.direction {
                Direction::Output => client.GetService::<IAudioRenderClient>().map(Io::Render),
                Direction::Input => client.GetService::<IAudioCaptureClient>().map(Io::Capture),
            }
        }
        .map_err(|error| os_error("opening the endpoint's stream", &error))?;

        let frame_channels = usize::from(mix.channels());
        Ok(Side {
            id,
            device,
            client,
            io,
            format: setup.format,
            frame_channels,
            channels: (request.channels as usize).min(frame_channels),
            rate,
            buffer_frames,
            period: setup.period.min(buffer_frames).max(1),
            mode: setup.mode,
            event,
            latency,
        })
    }

    /// Starts the client; an output first queues a buffer of silence, so the engine's first
    /// period isn't a glitch.
    pub(super) fn start(&self) -> AudioResult<()> {
        if let Io::Render(render) = &self.io {
            // SAFETY: COM calls on the initialised client; the buffer is released at once,
            // flagged silent, without being touched.
            unsafe {
                let padding = self.client.GetCurrentPadding().unwrap_or(0);
                let frames = self.buffer_frames.saturating_sub(padding);
                if frames > 0 && render.GetBuffer(frames).is_ok() {
                    render
                        .ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)
                        .map_err(|error| os_error("queueing silence", &error))?;
                }
            }
        }
        // SAFETY: a COM call on the initialised client.
        unsafe { self.client.Start() }.map_err(|error| os_error("starting the endpoint", &error))
    }

    pub(super) fn stop(&self) {
        // SAFETY: a COM call on the initialised client; stopping a stopped one is harmless.
        if let Err(error) = unsafe { self.client.Stop() } {
            log::warn!("{}: stopping the endpoint failed: {error}", self.id);
        }
    }

    /// Frames queued and not played yet (shared outputs).
    pub(super) fn padding(&self) -> Result<u32, HRESULT> {
        // SAFETY: a COM call on the running client.
        unsafe { self.client.GetCurrentPadding() }.map_err(|error| error.code())
    }

    /// Writes `frames` frames of `channels` to the output's buffer.
    pub(super) fn render(&self, channels: &[Vec<f32>], frames: u32) -> Result<(), HRESULT> {
        let Io::Render(render) = &self.io else {
            return Ok(());
        };
        // SAFETY: GetBuffer gives `frames` whole frames of the side's format, written here
        // and released before anything else touches the client.
        unsafe {
            let data = render.GetBuffer(frames).map_err(|error| error.code())?;
            let bytes = std::slice::from_raw_parts_mut(data, frames as usize * self.frame_bytes());
            crate::convert::write_interleaved(
                self.format,
                channels,
                frames as usize,
                bytes,
                self.frame_channels,
            );
            render
                .ReleaseBuffer(frames, 0)
                .map_err(|error| error.code())
        }
    }

    /// The next captured packet, or `None` when there is none yet. Release it with
    /// [`Side::release_packet`] before the next.
    pub(super) fn next_packet(&self) -> Result<Option<Packet<'_>>, HRESULT> {
        let Io::Capture(capture) = &self.io else {
            return Ok(None);
        };
        let (mut data, mut frames, mut flags, mut qpc) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
        // SAFETY: COM calls on the running capture client with valid out pointers; the data
        // stays valid until ReleaseBuffer, which `release_packet` calls before the next.
        unsafe {
            if capture.GetNextPacketSize().map_err(|error| error.code())? == 0 {
                return Ok(None);
            }
            capture
                .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))
                .map_err(|error| error.code())?;
        }
        let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
        Ok(Some(Packet {
            data: (!silent && !data.is_null()).then(|| {
                // SAFETY: GetBuffer's `frames` frames of the side's format at `data`.
                unsafe { std::slice::from_raw_parts(data, frames as usize * self.frame_bytes()) }
            }),
            frames,
            discontinuity: flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0,
            // QPC positions are in 100 ns units.
            time_ns: qpc.saturating_mul(100),
        }))
    }

    pub(super) fn release_packet(&self, frames: u32) -> Result<(), HRESULT> {
        let Io::Capture(capture) = &self.io else {
            return Ok(());
        };
        // SAFETY: releases the packet `next_packet` got, once.
        unsafe { capture.ReleaseBuffer(frames) }.map_err(|error| error.code())
    }

    /// Channel `channel` of `packet`'s frames from `first_frame`, into `target`.
    pub(super) fn read(
        &self,
        packet: &[u8],
        channel: usize,
        first_frame: usize,
        target: &mut [f32],
    ) {
        let start = first_frame * self.frame_bytes();
        crate::convert::read_interleaved(
            self.format,
            &packet[start..],
            self.frame_channels,
            channel,
            target,
        );
    }

    fn frame_bytes(&self) -> usize {
        self.format.bytes() * self.frame_channels
    }
}

/// Exclusive mode at `rate`, or why not (and the status, when WASAPI gave one).
fn open_exclusive(
    device: &IMMDevice,
    client: IAudioClient,
    mix: &MixFormat,
    rate: u32,
    period: u32,
) -> Result<Setup, (String, Option<HRESULT>)> {
    let failed = |context: &str, error: windows_core::Error| {
        (format!("{context}: {error}"), Some(error.code()))
    };
    let Some((format, sample_format)) = endpoint::negotiate_exclusive(&client, rate, mix) else {
        return Err(("no format Nova converts".into(), None));
    };
    let (_, minimum) =
        endpoint::device_periods(&client, rate).map_err(|error| (error.to_string(), None))?;
    let duration = endpoint::duration_of(period.max(minimum), rate);
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
    // SAFETY: COM calls on a fresh client with a complete format; in exclusive event mode
    // the buffer duration and the period are equal.
    let client = unsafe {
        match client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            flags,
            duration,
            duration,
            &format.Format,
            None,
        ) {
            Ok(()) => client,
            Err(error) if error.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
                // The driver's alignment: GetBufferSize says the nearest size it takes, and
                // the failed client can't be initialised again, so a new one takes it.
                let aligned = client
                    .GetBufferSize()
                    .map_err(|error| failed("aligning", error))?;
                let client =
                    endpoint::activate(device).map_err(|error| (error.to_string(), None))?;
                let duration = endpoint::duration_of(aligned, rate);
                client
                    .Initialize(
                        AUDCLNT_SHAREMODE_EXCLUSIVE,
                        flags,
                        duration,
                        duration,
                        &format.Format,
                        None,
                    )
                    .map_err(|error| failed("initialising at the aligned period", error))?;
                client
            }
            Err(error) => return Err(failed("initialising", error)),
        }
    };
    // SAFETY: a COM call on the initialised client.
    let period = unsafe { client.GetBufferSize() }
        .map_err(|error| failed("reading the buffer size", error))?;
    Ok(Setup {
        client,
        format: sample_format,
        period,
        mode: ShareMode::Exclusive,
        event: true,
    })
}

/// Shared mode, on a fresh client.
fn open_shared(
    device: &IMMDevice,
    mix: &MixFormat,
    rate: u32,
    period: u32,
    event: bool,
) -> AudioResult<Setup> {
    let event_flag = if event {
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK
    } else {
        0
    };
    let client = endpoint::activate(device)?;
    let (engine_period, _) = endpoint::device_periods(&client, rate)?;

    // A period shorter than the engine's: IAudioClient3, in the mix format as it is.
    if event
        && rate == mix.rate()
        && period < engine_period
        && let Some(periods) = endpoint::shared_engine_periods(&client, mix)
    {
        let small = periods.align(period);
        if let (Ok(client3), Some(format)) = (client.cast::<IAudioClient3>(), mix.sample_format()) {
            // SAFETY: a COM call on a fresh client with the mix format it returned.
            match unsafe {
                client3.InitializeSharedAudioStream(event_flag, small, mix.as_ptr(), None)
            } {
                Ok(()) => {
                    return Ok(Setup {
                        client,
                        format,
                        period: small,
                        mode: ShareMode::Shared,
                        event,
                    });
                }
                Err(error) => {
                    log::info!("small shared period {small} refused ({error}); using the engine's")
                }
            }
        }
    }

    // Float at the stream's rate; the engine converts. An event-driven buffer takes the
    // engine's minimum (duration 0); a capture read from the output's events instead holds
    // a fifth of a second, far more than one output period.
    let client = endpoint::activate(device)?;
    let format = endpoint::shared_float_format(rate, mix);
    let duration = if event {
        0
    } else {
        endpoint::duration_of(rate / 5, rate)
    };
    let flags =
        event_flag | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    // SAFETY: a COM call on a fresh client with a complete format.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            duration,
            0,
            &format.Format,
            None,
        )
    }
    .map_err(|error| os_error(&format!("opening the endpoint at {rate} Hz"), &error))?;
    Ok(Setup {
        client,
        format: SampleFormat::F32,
        period: engine_period,
        mode: ShareMode::Shared,
        event,
    })
}
