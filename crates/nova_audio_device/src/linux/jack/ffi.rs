//! The hand-written part of `libjack`'s ABI: the functions used, the callback types and
//! the constants, as `jack/jack.h` and `jack/types.h` declare them.

use std::ffi::{CStr, c_char, c_int, c_ulong, c_void};

use nova_format_runtime::system_library;

/// `jack_client_t`.
#[repr(C)]
pub(super) struct RawClient {
    _opaque: [u8; 0],
}

/// `jack_port_t`.
#[repr(C)]
pub(super) struct RawPort {
    _opaque: [u8; 0],
}

/// `jack_latency_range_t`.
#[repr(C)]
#[derive(Default)]
pub(super) struct LatencyRange {
    min: u32,
    pub(super) max: u32,
}

const _: () = assert!(size_of::<LatencyRange>() == 8);

type ProcessCallback = unsafe extern "C" fn(frames: u32, arg: *mut c_void) -> c_int;

type InfoShutdownCallback =
    unsafe extern "C" fn(code: c_int, reason: *const c_char, arg: *mut c_void);

type XrunCallback = unsafe extern "C" fn(arg: *mut c_void) -> c_int;

type FramesCallback = unsafe extern "C" fn(frames: u32, arg: *mut c_void) -> c_int;

type PortRegistrationCallback =
    unsafe extern "C" fn(port: u32, registered: c_int, arg: *mut c_void);

type ClientRegistrationCallback =
    unsafe extern "C" fn(name: *const c_char, registered: c_int, arg: *mut c_void);

type MessageFunction = unsafe extern "C" fn(message: *const c_char);

system_library! {
    /// `libjack`'s functions, as `jack/jack.h` declares them.
    pub(super) struct Jack = "libjack.so.0" {
        jack_client_open: unsafe extern "C" fn(*const c_char, c_int, *mut c_int, ...) -> *mut RawClient,
        jack_client_close: unsafe extern "C" fn(*mut RawClient) -> c_int,
        jack_get_client_name: unsafe extern "C" fn(*mut RawClient) -> *const c_char,
        jack_activate: unsafe extern "C" fn(*mut RawClient) -> c_int,
        jack_deactivate: unsafe extern "C" fn(*mut RawClient) -> c_int,
        jack_set_process_callback: unsafe extern "C" fn(*mut RawClient, ProcessCallback, *mut c_void) -> c_int,
        jack_on_info_shutdown: unsafe extern "C" fn(*mut RawClient, InfoShutdownCallback, *mut c_void),
        jack_set_xrun_callback: unsafe extern "C" fn(*mut RawClient, XrunCallback, *mut c_void) -> c_int,
        jack_set_sample_rate_callback: unsafe extern "C" fn(*mut RawClient, FramesCallback, *mut c_void) -> c_int,
        jack_set_port_registration_callback: unsafe extern "C" fn(*mut RawClient, PortRegistrationCallback, *mut c_void) -> c_int,
        jack_set_client_registration_callback: unsafe extern "C" fn(*mut RawClient, ClientRegistrationCallback, *mut c_void) -> c_int,
        jack_get_sample_rate: unsafe extern "C" fn(*mut RawClient) -> u32,
        jack_get_buffer_size: unsafe extern "C" fn(*mut RawClient) -> u32,
        jack_get_ports: unsafe extern "C" fn(*mut RawClient, *const c_char, *const c_char, c_ulong) -> *mut *const c_char,
        jack_free: unsafe extern "C" fn(*mut c_void),
        jack_port_by_name: unsafe extern "C" fn(*mut RawClient, *const c_char) -> *mut RawPort,
        jack_port_name: unsafe extern "C" fn(*const RawPort) -> *const c_char,
        jack_port_short_name: unsafe extern "C" fn(*const RawPort) -> *const c_char,
        jack_port_register: unsafe extern "C" fn(*mut RawClient, *const c_char, *const c_char, c_ulong, c_ulong) -> *mut RawPort,
        jack_port_get_buffer: unsafe extern "C" fn(*mut RawPort, u32) -> *mut c_void,
        jack_connect: unsafe extern "C" fn(*mut RawClient, *const c_char, *const c_char) -> c_int,
        jack_port_get_latency_range: unsafe extern "C" fn(*mut RawPort, c_int, *mut LatencyRange),
        jack_set_error_function: unsafe extern "C" fn(MessageFunction),
        jack_set_info_function: unsafe extern "C" fn(MessageFunction),
    }
}

/// `JackNoStartServer`: never start a server for us.
pub(super) const NO_START_SERVER: c_int = 0x01;
pub(super) const PORT_IS_INPUT: c_ulong = 0x01;
pub(super) const PORT_IS_OUTPUT: c_ulong = 0x02;
pub(super) const PORT_IS_PHYSICAL: c_ulong = 0x04;
pub(super) const PORT_IS_TERMINAL: c_ulong = 0x10;
pub(super) const CAPTURE_LATENCY: c_int = 0;
pub(super) const PLAYBACK_LATENCY: c_int = 1;
/// `JACK_DEFAULT_AUDIO_TYPE`.
pub(super) const AUDIO_TYPE: &CStr = c"32 bit float mono audio";
