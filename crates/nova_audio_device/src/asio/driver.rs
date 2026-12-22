//! A loaded ASIO driver: created from its CLSID and called through its vtable, on the host
//! thread ([`super::host`]).

use std::ffi::{c_char, c_void};
use std::ptr::NonNull;

use windows_sys::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};

use super::registry::Guid;
use super::sys::{self, BufferInfo, Callbacks, ChannelInfo, Status};
use crate::convert::SampleFormat;
use crate::{AudioApi, AudioError, AudioResult};

/// A driver object, released on drop. Not `Send`: it belongs to the host thread.
pub(super) struct Driver {
    this: NonNull<sys::Driver>,
}

/// The buffer sizes a driver takes, in frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BufferSizes {
    pub(super) minimum: i32,
    pub(super) maximum: i32,
    pub(super) preferred: i32,
    /// The step between sizes: -1 for powers of two, 0 when only `preferred` goes.
    pub(super) granularity: i32,
}

impl BufferSizes {
    /// The size nearest at or above `requested` the driver takes (`preferred` for 0).
    pub(super) fn choose(&self, requested: u32) -> i32 {
        let (minimum, maximum) = (self.minimum.max(1), self.maximum.max(self.minimum.max(1)));
        let Ok(requested) = i32::try_from(requested) else {
            return maximum;
        };
        if requested == 0 || self.granularity == 0 {
            return self.preferred.clamp(minimum, maximum);
        }
        let wanted = requested.clamp(minimum, maximum);
        if self.granularity < 0 {
            let mut size = minimum;
            while size < wanted && size <= maximum / 2 {
                size *= 2;
            }
            return size;
        }
        let steps = (wanted - minimum + self.granularity - 1) / self.granularity;
        let size = minimum + steps * self.granularity;
        if size > maximum {
            minimum + (maximum - minimum) / self.granularity * self.granularity
        } else {
            size
        }
    }
}

impl Driver {
    /// Creates the driver registered as `clsid` and initialises it.
    pub(super) fn load(clsid: Guid, name: &str) -> AudioResult<Driver> {
        let clsid = clsid.to_sys();
        let mut object: *mut c_void = std::ptr::null_mut();
        // SAFETY: an in-process class, asked for its own CLSID as the interface ID (ASIO's
        // convention: the driver object is the interface), into a valid out pointer.
        let result = unsafe {
            CoCreateInstance(
                &clsid,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &clsid,
                &mut object,
            )
        };
        let this = NonNull::new(object.cast::<sys::Driver>())
            .filter(|_| result >= 0)
            .ok_or_else(|| AudioError::Unavailable {
                api: AudioApi::Asio,
                reason: format!("the ASIO driver {name} could not be loaded (0x{result:08X})"),
            })?;
        let driver = Driver { this };
        // No window: drivers that want one for dialogs fall back to the desktop.
        // SAFETY: a live driver object; `init` takes an optional window handle.
        if unsafe { (driver.vtable().init)(driver.as_ptr(), std::ptr::null_mut()) } == 0 {
            let mut message = [0 as c_char; 124];
            // SAFETY: a buffer of the 124 bytes the interface allows.
            unsafe { (driver.vtable().error_message)(driver.as_ptr(), message.as_mut_ptr()) };
            return Err(AudioError::Unavailable {
                api: AudioApi::Asio,
                reason: format!(
                    "the ASIO driver {name} did not start: {}",
                    c_string(&message)
                ),
            });
        }
        Ok(driver)
    }

    /// The raw object: the `this` of every call, and what the buffer switch's
    /// `outputReady` call goes through.
    pub(super) fn as_ptr(&self) -> *mut sys::Driver {
        self.this.as_ptr()
    }

    fn vtable(&self) -> &sys::Vtable {
        // SAFETY: a live driver object's vtable, static for its lifetime.
        unsafe { &*self.this.as_ref().vtable }
    }

    pub(super) fn channels(&self) -> Result<(u32, u32), Status> {
        let (mut inputs, mut outputs) = (0, 0);
        // SAFETY: a live driver and two out pointers.
        check(unsafe { (self.vtable().channels)(self.as_ptr(), &mut inputs, &mut outputs) })?;
        Ok((inputs.max(0) as u32, outputs.max(0) as u32))
    }

    pub(super) fn buffer_sizes(&self) -> Result<BufferSizes, Status> {
        let mut sizes = BufferSizes {
            minimum: 0,
            maximum: 0,
            preferred: 0,
            granularity: 0,
        };
        // SAFETY: a live driver and four out pointers.
        check(unsafe {
            (self.vtable().buffer_size)(
                self.as_ptr(),
                &mut sizes.minimum,
                &mut sizes.maximum,
                &mut sizes.preferred,
                &mut sizes.granularity,
            )
        })?;
        Ok(sizes)
    }

    pub(super) fn can_sample_rate(&self, rate: u32) -> bool {
        // SAFETY: a live driver.
        let status = unsafe { (self.vtable().can_sample_rate)(self.as_ptr(), f64::from(rate)) };
        status == sys::OK
    }

    pub(super) fn sample_rate(&self) -> Result<u32, Status> {
        let mut rate = 0.0;
        // SAFETY: a live driver and an out pointer.
        check(unsafe { (self.vtable().sample_rate)(self.as_ptr(), &mut rate) })?;
        Ok(rate.round() as u32)
    }

    pub(super) fn set_sample_rate(&self, rate: u32) -> Result<(), Status> {
        // SAFETY: a live driver.
        check(unsafe { (self.vtable().set_sample_rate)(self.as_ptr(), f64::from(rate)) })
    }

    /// Channel `channel` of one side: its name and sample type.
    pub(super) fn channel_info(&self, channel: u32, input: bool) -> Result<ChannelInfo, Status> {
        let mut info = ChannelInfo {
            channel: channel as i32,
            is_input: i32::from(input),
            is_active: 0,
            group: 0,
            sample_type: 0,
            name: [0; 32],
        };
        // SAFETY: a live driver and a ChannelInfo with its inputs set.
        check(unsafe { (self.vtable().channel_info)(self.as_ptr(), &mut info) })?;
        Ok(info)
    }

    /// Input and output latency in frames, after `create_buffers`.
    pub(super) fn latencies(&self) -> (u32, u32) {
        let (mut input, mut output) = (0, 0);
        // SAFETY: a live driver and two out pointers.
        match unsafe { (self.vtable().latencies)(self.as_ptr(), &mut input, &mut output) } {
            sys::OK => (input.max(0) as u32, output.max(0) as u32),
            _ => (0, 0),
        }
    }

    /// Asks for a pair of buffers per entry of `infos`, `frames` long, and installs the
    /// callbacks.
    pub(super) fn create_buffers(
        &self,
        infos: &mut [BufferInfo],
        frames: i32,
        callbacks: &'static Callbacks,
    ) -> Result<(), Status> {
        // SAFETY: a live driver; `infos` is valid for its length and the driver fills the
        // buffer pointers; the callbacks are static.
        check(unsafe {
            (self.vtable().create_buffers)(
                self.as_ptr(),
                infos.as_mut_ptr(),
                infos.len() as i32,
                frames,
                callbacks,
            )
        })
    }

    pub(super) fn dispose_buffers(&self) {
        // SAFETY: a live driver; harmless without buffers.
        let status = unsafe { (self.vtable().dispose_buffers)(self.as_ptr()) };
        if status != sys::OK {
            log::warn!(
                "disposing of the ASIO buffers failed: {}",
                sys::status_name(status)
            );
        }
    }

    pub(super) fn start(&self) -> Result<(), Status> {
        // SAFETY: a live driver with buffers.
        check(unsafe { (self.vtable().start)(self.as_ptr()) })
    }

    pub(super) fn stop(&self) {
        // SAFETY: a live driver; once `stop` returns the driver makes no more buffer switches.
        let status = unsafe { (self.vtable().stop)(self.as_ptr()) };
        if status != sys::OK {
            log::warn!(
                "stopping the ASIO driver failed: {}",
                sys::status_name(status)
            );
        }
    }

    /// Whether the driver takes `outputReady` (asked once, after `create_buffers`).
    pub(super) fn supports_output_ready(&self) -> bool {
        // SAFETY: a live driver with buffers.
        let status = unsafe { (self.vtable().output_ready)(self.as_ptr()) };
        status == sys::OK
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        // SAFETY: releases the reference CoCreateInstance gave, once.
        unsafe { (self.vtable().release)(self.as_ptr()) };
    }
}

/// Calls `output_ready` on a raw driver: the buffer switch's one call into the driver.
///
/// # Safety
/// `driver` must be a live driver with buffers.
pub(super) unsafe fn output_ready(driver: *mut sys::Driver) {
    // SAFETY: the caller's.
    unsafe { ((*(*driver).vtable).output_ready)(driver) };
}

fn check(status: Status) -> Result<(), Status> {
    match status {
        sys::OK | sys::SUCCESS => Ok(()),
        status => Err(status),
    }
}

/// A driver's failure as an [`AudioError`].
pub(super) fn error(context: &str, status: Status) -> AudioError {
    AudioError::Os {
        context: format!("{context} ({})", sys::status_name(status)),
        code: i64::from(status),
    }
}

/// The sample format Nova converts for an ASIO sample type, little-endian ones only.
pub(super) fn sample_format(sample_type: i32) -> Option<SampleFormat> {
    use sys::sample_type::*;
    Some(match sample_type {
        INT16_LSB => SampleFormat::I16,
        INT24_LSB => SampleFormat::I24,
        INT32_LSB => SampleFormat::I32,
        FLOAT32_LSB => SampleFormat::F32,
        FLOAT64_LSB => SampleFormat::F64,
        INT32_LSB16 => SampleFormat::I32Low(16),
        INT32_LSB18 => SampleFormat::I32Low(18),
        INT32_LSB20 => SampleFormat::I32Low(20),
        INT32_LSB24 => SampleFormat::I32Low(24),
        _ => return None,
    })
}

/// A fixed-size C string from a driver (8-bit, in the system's code page; non-ASCII bytes
/// come out as replacement characters).
pub(super) fn c_string(text: &[c_char]) -> String {
    let bytes: Vec<u8> = text
        .iter()
        .map(|&c| c as u8)
        .take_while(|&b| b != 0)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes(minimum: i32, maximum: i32, preferred: i32, granularity: i32) -> BufferSizes {
        BufferSizes {
            minimum,
            maximum,
            preferred,
            granularity,
        }
    }

    #[test]
    fn buffer_sizes_round_up_to_what_the_driver_takes() {
        let stepped = sizes(64, 2048, 256, 32);
        assert_eq!(stepped.choose(0), 256);
        assert_eq!(stepped.choose(100), 128);
        assert_eq!(stepped.choose(16), 64);
        assert_eq!(stepped.choose(9000), 2048);
        let odd = sizes(48, 1000, 480, 96);
        assert_eq!(odd.choose(1000), 912);

        let powers = sizes(32, 1024, 256, -1);
        assert_eq!(powers.choose(100), 128);
        assert_eq!(powers.choose(128), 128);
        assert_eq!(powers.choose(5000), 1024);

        let fixed = sizes(512, 512, 512, 0);
        assert_eq!(fixed.choose(64), 512);
    }

    #[test]
    fn little_endian_sample_types_convert_and_others_do_not() {
        assert_eq!(
            sample_format(sys::sample_type::INT24_LSB),
            Some(SampleFormat::I24)
        );
        assert_eq!(
            sample_format(sys::sample_type::INT32_LSB24),
            Some(SampleFormat::I32Low(24))
        );
        assert_eq!(
            sample_format(sys::sample_type::FLOAT64_LSB),
            Some(SampleFormat::F64)
        );
        // Big-endian Int32 and DSD.
        assert_eq!(sample_format(2), None);
        assert_eq!(sample_format(32), None);
    }

    #[test]
    fn driver_strings_stop_at_their_terminator() {
        let mut name = [0 as c_char; 32];
        for (slot, byte) in name.iter_mut().zip(b"In 1\0junk") {
            *slot = *byte as c_char;
        }
        assert_eq!(c_string(&name), "In 1");
        assert_eq!(c_string(&[b'A' as c_char; 4]), "AAAA");
    }
}
