//! The ASIO driver interface as Nova calls it: the driver's COM-style vtable, the structures
//! passed through it, and the values of its constants.
//!
//! Written for Nova from the interface's public behaviour (what drivers export and hosts
//! call), not from Steinberg's SDK files; nothing here is copied from them. Names are
//! Nova's. Only 64-bit Windows is supported: there every method uses the one C calling
//! convention, where 32-bit drivers use `thiscall`. The layout is pinned by the const
//! assertions at the bottom, against the sizes 64-bit drivers are built with.

use std::ffi::{c_char, c_void};

#[cfg(not(target_pointer_width = "64"))]
compile_error!("Nova's ASIO host is for 64-bit Windows only (32-bit drivers use thiscall)");

/// ASIO's boolean: nonzero is true.
pub(super) type Bool = i32;
/// A method's status: [`OK`], [`SUCCESS`] or a negative error.
pub(super) type Status = i32;

pub(super) const OK: Status = 0;
/// What `future` returns for a selector it handled.
pub(super) const SUCCESS: Status = 0x3F48_47A0;
pub(super) const NOT_PRESENT: Status = -1000;
pub(super) const HW_MALFUNCTION: Status = -999;
pub(super) const INVALID_PARAMETER: Status = -998;
pub(super) const INVALID_MODE: Status = -997;
pub(super) const SP_NOT_ADVANCING: Status = -996;
pub(super) const NO_CLOCK: Status = -995;
pub(super) const NO_MEMORY: Status = -994;

/// The status as words, for errors.
pub(super) fn status_name(status: Status) -> &'static str {
    match status {
        OK | SUCCESS => "ok",
        NOT_PRESENT => "hardware not present",
        HW_MALFUNCTION => "hardware malfunction",
        INVALID_PARAMETER => "invalid parameter",
        INVALID_MODE => "invalid mode",
        SP_NOT_ADVANCING => "sample position not advancing",
        NO_CLOCK => "no clock",
        NO_MEMORY => "out of memory",
        _ => "unknown error",
    }
}

/// Sample types (`type` in [`ChannelInfo`]), the little-endian ones Nova converts.
pub(super) mod sample_type {
    pub(in super::super) const INT16_LSB: i32 = 16;
    pub(in super::super) const INT24_LSB: i32 = 17;
    pub(in super::super) const INT32_LSB: i32 = 18;
    pub(in super::super) const FLOAT32_LSB: i32 = 19;
    pub(in super::super) const FLOAT64_LSB: i32 = 20;
    /// 32-bit containers with the sample in the low 16, 18, 20 or 24 bits.
    pub(in super::super) const INT32_LSB16: i32 = 24;
    pub(in super::super) const INT32_LSB18: i32 = 25;
    pub(in super::super) const INT32_LSB20: i32 = 26;
    pub(in super::super) const INT32_LSB24: i32 = 27;
}

/// `asioMessage` selectors.
pub(super) mod message {
    /// Is the selector in `value` supported?
    pub(in super::super) const SELECTOR_SUPPORTED: i32 = 1;
    /// The host's ASIO version.
    pub(in super::super) const ENGINE_VERSION: i32 = 2;
    /// The driver needs the host to dispose of and recreate its buffers (stop, close,
    /// reopen).
    pub(in super::super) const RESET_REQUEST: i32 = 3;
    /// The driver's buffer size changed, `value` frames.
    pub(in super::super) const BUFFER_SIZE_CHANGE: i32 = 4;
    /// The driver lost samples and resynchronised.
    pub(in super::super) const RESYNC_REQUEST: i32 = 5;
    /// The driver's latencies changed.
    pub(in super::super) const LATENCIES_CHANGED: i32 = 6;
    /// Does the host take `bufferSwitchTimeInfo`?
    pub(in super::super) const SUPPORTS_TIME_INFO: i32 = 7;
    /// The driver's processing overloaded (ASIO 2.3).
    pub(in super::super) const OVERLOAD: i32 = 15;
}

/// `AsioTimeInfo::flags`.
pub(super) const SAMPLE_RATE_CHANGED: u32 = 1 << 4;

/// The version Nova answers `ENGINE_VERSION` with: the second, with time info.
pub(super) const HOST_VERSION: i32 = 2;

/// Two 32-bit halves of a 64-bit count (sample positions, nanosecond times).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Wide {
    pub(super) high: u32,
    pub(super) low: u32,
}

#[repr(C)]
pub(super) struct ChannelInfo {
    /// In: the channel's index on its side.
    pub(super) channel: i32,
    /// In: input (true) or output.
    pub(super) is_input: Bool,
    pub(super) is_active: Bool,
    pub(super) group: i32,
    pub(super) sample_type: i32,
    pub(super) name: [c_char; 32],
}

/// One channel's pair of buffers; the driver fills `buffers` in `create_buffers`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(super) struct BufferInfo {
    pub(super) is_input: Bool,
    pub(super) channel: i32,
    pub(super) buffers: [*mut c_void; 2],
}

/// Whether the driver set both halves of every buffer. A driver's `create_buffers` can
/// report success and leave one null, which the status alone doesn't show.
pub(super) fn every_half_is_set(infos: &[BufferInfo]) -> bool {
    infos
        .iter()
        .all(|info| info.buffers.iter().all(|half| !half.is_null()))
}

/// The host's callbacks, in the driver's (C) calling convention.
#[repr(C)]
pub(super) struct Callbacks {
    pub(super) buffer_switch: unsafe extern "C" fn(index: i32, direct: Bool),
    pub(super) sample_rate_changed: unsafe extern "C" fn(rate: f64),
    pub(super) message:
        unsafe extern "C" fn(selector: i32, value: i32, message: *mut c_void, opt: *mut f64) -> i32,
    pub(super) buffer_switch_time_info:
        unsafe extern "C" fn(time: *mut Time, index: i32, direct: Bool) -> *mut Time,
}

#[repr(C)]
pub(super) struct TimeInfo {
    pub(super) speed: f64,
    pub(super) system_time: Wide,
    pub(super) sample_position: Wide,
    pub(super) sample_rate: f64,
    pub(super) flags: u32,
    pub(super) reserved: [c_char; 12],
}

#[repr(C)]
pub(super) struct TimeCode {
    pub(super) speed: f64,
    pub(super) samples: Wide,
    pub(super) flags: u32,
    pub(super) future: [c_char; 64],
}

#[repr(C)]
pub(super) struct Time {
    pub(super) reserved: [i32; 4],
    pub(super) info: TimeInfo,
    pub(super) code: TimeCode,
}

#[repr(C)]
pub(super) struct ClockSource {
    pub(super) index: i32,
    pub(super) channel: i32,
    pub(super) group: i32,
    pub(super) is_current: Bool,
    pub(super) name: [c_char; 32],
}

/// A driver object: a pointer to its vtable, as COM lays out every object.
#[repr(C)]
pub(super) struct Driver {
    pub(super) vtable: *const Vtable,
}

type This = *mut Driver;

/// IUnknown, then the driver's methods, in order.
#[repr(C)]
pub(super) struct Vtable {
    pub(super) query_interface:
        unsafe extern "system" fn(This, *const c_void, *mut *mut c_void) -> i32,
    pub(super) add_ref: unsafe extern "system" fn(This) -> u32,
    pub(super) release: unsafe extern "system" fn(This) -> u32,
    /// Opens the driver; `system_handle` is the host's window (or null). True on success.
    pub(super) init: unsafe extern "system" fn(This, system_handle: *mut c_void) -> Bool,
    /// Writes the driver's name (up to 32 bytes with the terminator).
    pub(super) driver_name: unsafe extern "system" fn(This, name: *mut c_char),
    pub(super) driver_version: unsafe extern "system" fn(This) -> i32,
    /// Writes why `init` failed (up to 124 bytes with the terminator).
    pub(super) error_message: unsafe extern "system" fn(This, text: *mut c_char),
    pub(super) start: unsafe extern "system" fn(This) -> Status,
    pub(super) stop: unsafe extern "system" fn(This) -> Status,
    pub(super) channels:
        unsafe extern "system" fn(This, inputs: *mut i32, outputs: *mut i32) -> Status,
    pub(super) latencies:
        unsafe extern "system" fn(This, input: *mut i32, output: *mut i32) -> Status,
    pub(super) buffer_size: unsafe extern "system" fn(
        This,
        minimum: *mut i32,
        maximum: *mut i32,
        preferred: *mut i32,
        granularity: *mut i32,
    ) -> Status,
    pub(super) can_sample_rate: unsafe extern "system" fn(This, rate: f64) -> Status,
    pub(super) sample_rate: unsafe extern "system" fn(This, rate: *mut f64) -> Status,
    pub(super) set_sample_rate: unsafe extern "system" fn(This, rate: f64) -> Status,
    pub(super) clock_sources:
        unsafe extern "system" fn(This, sources: *mut ClockSource, count: *mut i32) -> Status,
    pub(super) set_clock_source: unsafe extern "system" fn(This, index: i32) -> Status,
    pub(super) sample_position:
        unsafe extern "system" fn(This, position: *mut Wide, time: *mut Wide) -> Status,
    pub(super) channel_info: unsafe extern "system" fn(This, info: *mut ChannelInfo) -> Status,
    pub(super) create_buffers: unsafe extern "system" fn(
        This,
        infos: *mut BufferInfo,
        channels: i32,
        frames: i32,
        callbacks: *const Callbacks,
    ) -> Status,
    pub(super) dispose_buffers: unsafe extern "system" fn(This) -> Status,
    pub(super) control_panel: unsafe extern "system" fn(This) -> Status,
    pub(super) future: unsafe extern "system" fn(This, selector: i32, opt: *mut c_void) -> Status,
    /// Tells the driver the output buffers are written, so it can send them early.
    pub(super) output_ready: unsafe extern "system" fn(This) -> Status,
}

// The 64-bit layouts drivers are compiled with.
const _: () = {
    use std::mem::{align_of, size_of};
    assert!(size_of::<Wide>() == 8);
    assert!(size_of::<ChannelInfo>() == 52);
    assert!(size_of::<BufferInfo>() == 24);
    assert!(size_of::<Callbacks>() == 4 * 8);
    assert!(size_of::<TimeInfo>() == 48);
    assert!(size_of::<TimeCode>() == 88);
    assert!(size_of::<Time>() == 152);
    assert!(std::mem::offset_of!(Time, info) == 16);
    assert!(std::mem::offset_of!(Time, code) == 64);
    assert!(size_of::<ClockSource>() == 48);
    // IUnknown's 3 methods and the driver's 21.
    assert!(size_of::<Vtable>() == 24 * 8);
    assert!(std::mem::offset_of!(Vtable, init) == 3 * 8);
    assert!(std::mem::offset_of!(Vtable, output_ready) == 23 * 8);
    assert!(align_of::<Time>() == 8);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffers_with_a_null_half_are_not_usable() {
        let mut samples = [0i32; 4];
        let half = samples.as_mut_ptr().cast::<c_void>();
        let set = BufferInfo {
            is_input: 0,
            channel: 0,
            buffers: [half, half],
        };
        let first_only = BufferInfo {
            buffers: [half, std::ptr::null_mut()],
            ..set
        };
        let second_only = BufferInfo {
            buffers: [std::ptr::null_mut(), half],
            ..set
        };
        assert!(every_half_is_set(&[set, set]));
        assert!(!every_half_is_set(&[set, first_only]));
        assert!(!every_half_is_set(&[second_only, set]));
    }
}
