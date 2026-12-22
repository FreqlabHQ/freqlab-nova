//! The hand-written part of `libasound`'s PCM ABI, and the handles that close and free
//! what it opens and allocates.

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::ptr::NonNull;

use super::stream::Direction;
use crate::{AudioError, AudioResult};
use nova_format_runtime::system_library;

/// `snd_pcm_t`.
#[repr(C)]
pub(super) struct RawPcm {
    _opaque: [u8; 0],
}

/// `snd_pcm_hw_params_t` and `snd_pcm_sw_params_t`.
#[repr(C)]
pub(super) struct RawParams {
    _opaque: [u8; 0],
}

system_library! {
    /// `libasound`'s PCM and name-hint functions, as `alsa/pcm.h` and `alsa/control.h`
    /// declare them. `snd_pcm_uframes_t` is `unsigned long`, `snd_pcm_sframes_t` `long`.
    pub(super) struct Asound = "libasound.so.2" {
        snd_pcm_open: unsafe extern "C" fn(*mut *mut RawPcm, *const c_char, c_int, c_int) -> c_int,
        snd_pcm_close: unsafe extern "C" fn(*mut RawPcm) -> c_int,
        snd_pcm_nonblock: unsafe extern "C" fn(*mut RawPcm, c_int) -> c_int,
        snd_pcm_hw_params_malloc: unsafe extern "C" fn(*mut *mut RawParams) -> c_int,
        snd_pcm_hw_params_free: unsafe extern "C" fn(*mut RawParams),
        snd_pcm_hw_params_any: unsafe extern "C" fn(*mut RawPcm, *mut RawParams) -> c_int,
        snd_pcm_hw_params_set_access: unsafe extern "C" fn(*mut RawPcm, *mut RawParams, c_int) -> c_int,
        snd_pcm_hw_params_test_format: unsafe extern "C" fn(*mut RawPcm, *mut RawParams, c_int) -> c_int,
        snd_pcm_hw_params_set_format: unsafe extern "C" fn(*mut RawPcm, *mut RawParams, c_int) -> c_int,
        snd_pcm_hw_params_get_channels_min: unsafe extern "C" fn(*const RawParams, *mut c_uint) -> c_int,
        snd_pcm_hw_params_get_channels_max: unsafe extern "C" fn(*const RawParams, *mut c_uint) -> c_int,
        snd_pcm_hw_params_set_channels: unsafe extern "C" fn(*mut RawPcm, *mut RawParams, c_uint) -> c_int,
        snd_pcm_hw_params_test_rate: unsafe extern "C" fn(*mut RawPcm, *mut RawParams, c_uint, c_int) -> c_int,
        snd_pcm_hw_params_set_rate_near: unsafe extern "C" fn(*mut RawPcm, *mut RawParams, *mut c_uint, *mut c_int) -> c_int,
        snd_pcm_hw_params_get_period_size_min: unsafe extern "C" fn(*const RawParams, *mut c_ulong, *mut c_int) -> c_int,
        snd_pcm_hw_params_get_period_size_max: unsafe extern "C" fn(*const RawParams, *mut c_ulong, *mut c_int) -> c_int,
        snd_pcm_hw_params_set_period_size_near: unsafe extern "C" fn(*mut RawPcm, *mut RawParams, *mut c_ulong, *mut c_int) -> c_int,
        snd_pcm_hw_params_set_periods_near: unsafe extern "C" fn(*mut RawPcm, *mut RawParams, *mut c_uint, *mut c_int) -> c_int,
        snd_pcm_hw_params_get_period_size: unsafe extern "C" fn(*const RawParams, *mut c_ulong, *mut c_int) -> c_int,
        snd_pcm_hw_params_get_buffer_size: unsafe extern "C" fn(*const RawParams, *mut c_ulong) -> c_int,
        snd_pcm_hw_params: unsafe extern "C" fn(*mut RawPcm, *mut RawParams) -> c_int,
        snd_pcm_sw_params_malloc: unsafe extern "C" fn(*mut *mut RawParams) -> c_int,
        snd_pcm_sw_params_free: unsafe extern "C" fn(*mut RawParams),
        snd_pcm_sw_params_current: unsafe extern "C" fn(*mut RawPcm, *mut RawParams) -> c_int,
        snd_pcm_sw_params_set_start_threshold: unsafe extern "C" fn(*mut RawPcm, *mut RawParams, c_ulong) -> c_int,
        snd_pcm_sw_params_set_avail_min: unsafe extern "C" fn(*mut RawPcm, *mut RawParams, c_ulong) -> c_int,
        snd_pcm_sw_params: unsafe extern "C" fn(*mut RawPcm, *mut RawParams) -> c_int,
        snd_pcm_prepare: unsafe extern "C" fn(*mut RawPcm) -> c_int,
        snd_pcm_start: unsafe extern "C" fn(*mut RawPcm) -> c_int,
        snd_pcm_drop: unsafe extern "C" fn(*mut RawPcm) -> c_int,
        snd_pcm_link: unsafe extern "C" fn(*mut RawPcm, *mut RawPcm) -> c_int,
        snd_pcm_unlink: unsafe extern "C" fn(*mut RawPcm) -> c_int,
        snd_pcm_readi: unsafe extern "C" fn(*mut RawPcm, *mut c_void, c_ulong) -> c_long,
        snd_pcm_writei: unsafe extern "C" fn(*mut RawPcm, *const c_void, c_ulong) -> c_long,
        snd_pcm_recover: unsafe extern "C" fn(*mut RawPcm, c_int, c_int) -> c_int,
        snd_pcm_wait: unsafe extern "C" fn(*mut RawPcm, c_int) -> c_int,
        snd_device_name_hint: unsafe extern "C" fn(c_int, *const c_char, *mut *mut *mut c_void) -> c_int,
        snd_device_name_get_hint: unsafe extern "C" fn(*const c_void, *const c_char) -> *mut c_char,
        snd_device_name_free_hint: unsafe extern "C" fn(*mut *mut c_void) -> c_int,
        snd_strerror: unsafe extern "C" fn(c_int) -> *const c_char,
    }
}

// `snd_pcm_stream_t`.
const STREAM_PLAYBACK: c_int = 0;
const STREAM_CAPTURE: c_int = 1;
/// `SND_PCM_NONBLOCK`.
const OPEN_NONBLOCK: c_int = 1;
/// `SND_PCM_ACCESS_RW_INTERLEAVED`.
pub(super) const ACCESS_RW_INTERLEAVED: c_int = 3;
// `snd_pcm_format_t`, the little-endian forms.
pub(super) const FORMAT_S16_LE: c_int = 2;
pub(super) const FORMAT_S24_LE: c_int = 6;
pub(super) const FORMAT_S32_LE: c_int = 10;
pub(super) const FORMAT_FLOAT_LE: c_int = 14;
pub(super) const FORMAT_S24_3LE: c_int = 32;

fn strerror(alsa: &Asound, code: c_int) -> String {
    // SAFETY: `snd_strerror` returns a NUL-terminated static string for any code.
    unsafe { CStr::from_ptr((alsa.snd_strerror)(code)) }
        .to_string_lossy()
        .into_owned()
}

/// What a failed open of `name` means.
fn open_error(alsa: &Asound, name: &str, code: c_int) -> AudioError {
    match -code {
        libc::EBUSY => AudioError::Busy(name.to_owned()),
        libc::ENOENT | libc::ENODEV | libc::ENXIO => AudioError::NoSuchDevice(name.to_owned()),
        _ => AudioError::Os {
            context: format!("opening {name} ({})", strerror(alsa, code)),
            code: code.into(),
        },
    }
}

/// An open PCM, closed on drop.
pub(super) struct Pcm {
    alsa: &'static Asound,
    raw: NonNull<RawPcm>,
}

// SAFETY: libasound ties a PCM handle to no thread; `Pcm` is not `Sync`, so it is used
// by one thread at a time.
unsafe impl Send for Pcm {}

impl Pcm {
    /// Opens `name` without waiting: a `hw:` device another application holds answers
    /// [`AudioError::Busy`] at once, where a blocking open would wait for it to be free.
    /// The handle stays non-blocking, which is what a probe wants.
    pub(super) fn open(
        alsa: &'static Asound,
        name: &str,
        direction: Direction,
    ) -> AudioResult<Pcm> {
        let c_name = CString::new(name).map_err(|_| AudioError::NoSuchDevice(name.to_owned()))?;
        let mut raw = std::ptr::null_mut();
        let stream = match direction {
            Direction::Capture => STREAM_CAPTURE,
            Direction::Playback => STREAM_PLAYBACK,
        };
        // SAFETY: `raw` is a live out handle and `c_name` a NUL-terminated string, both
        // alive for the call.
        let result =
            unsafe { (alsa.snd_pcm_open)(&mut raw, c_name.as_ptr(), stream, OPEN_NONBLOCK) };
        match NonNull::new(raw) {
            Some(raw) if result >= 0 => Ok(Pcm { alsa, raw }),
            _ => Err(open_error(alsa, name, result)),
        }
    }

    /// [`Pcm::open`], then switched to blocking reads and writes for a stream's thread.
    pub(super) fn open_for_io(
        alsa: &'static Asound,
        name: &str,
        direction: Direction,
    ) -> AudioResult<Pcm> {
        let pcm = Self::open(alsa, name, direction)?;
        // SAFETY: `pcm` is the open PCM; 0 selects blocking mode.
        check(alsa, "switching the device to blocking mode", unsafe {
            (alsa.snd_pcm_nonblock)(pcm.ptr(), 0)
        })?;
        Ok(pcm)
    }

    pub(super) fn ptr(&self) -> *mut RawPcm {
        self.raw.as_ptr()
    }
}

impl Drop for Pcm {
    fn drop(&mut self) {
        // SAFETY: the PCM is open and this is its last use. Closing a linked PCM unlinks
        // it.
        unsafe { (self.alsa.snd_pcm_close)(self.ptr()) };
    }
}

/// Hardware or software parameters, freed on drop.
pub(super) struct Params {
    alsa: &'static Asound,
    raw: NonNull<RawParams>,
    software: bool,
}

impl Params {
    pub(super) fn hardware(pcm: &Pcm) -> AudioResult<Params> {
        let alsa = pcm.alsa;
        let mut raw = std::ptr::null_mut();
        // SAFETY: `raw` is a live out pointer; it stays null when allocation fails.
        unsafe { (alsa.snd_pcm_hw_params_malloc)(&mut raw) };
        let params = Params {
            alsa,
            raw: NonNull::new(raw).ok_or_else(|| AudioError::Os {
                context: "allocating ALSA parameters".into(),
                code: -i64::from(libc::ENOMEM),
            })?,
            software: false,
        };
        // SAFETY: `pcm` is open and `params` the hardware parameter set just allocated.
        check(alsa, "reading the device's parameters", unsafe {
            (alsa.snd_pcm_hw_params_any)(pcm.ptr(), params.ptr())
        })?;
        Ok(params)
    }

    /// The PCM's current software parameters.
    pub(super) fn software(pcm: &Pcm) -> AudioResult<Params> {
        let alsa = pcm.alsa;
        let mut raw = std::ptr::null_mut();
        // SAFETY: `raw` is a live out pointer; it stays null when allocation fails.
        unsafe { (alsa.snd_pcm_sw_params_malloc)(&mut raw) };
        let params = Params {
            alsa,
            raw: NonNull::new(raw).ok_or_else(|| AudioError::Os {
                context: "allocating ALSA parameters".into(),
                code: -i64::from(libc::ENOMEM),
            })?,
            software: true,
        };
        // SAFETY: `pcm` is open and `params` the software parameter set just allocated.
        check(alsa, "reading the software parameters", unsafe {
            (alsa.snd_pcm_sw_params_current)(pcm.ptr(), params.ptr())
        })?;
        Ok(params)
    }

    pub(super) fn ptr(&self) -> *mut RawParams {
        self.raw.as_ptr()
    }
}

impl Drop for Params {
    fn drop(&mut self) {
        // SAFETY: `raw` came from the malloc `software` names, and drop frees it once.
        unsafe {
            if self.software {
                (self.alsa.snd_pcm_sw_params_free)(self.ptr());
            } else {
                (self.alsa.snd_pcm_hw_params_free)(self.ptr());
            }
        }
    }
}

pub(super) fn check(alsa: &Asound, context: &str, result: c_int) -> AudioResult<c_int> {
    if result < 0 {
        return Err(AudioError::Os {
            context: format!("{context} ({})", strerror(alsa, result)),
            code: result.into(),
        });
    }
    Ok(result)
}
