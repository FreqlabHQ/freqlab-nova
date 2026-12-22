//! The hand-written part of `libasound`'s sequencer ABI: the functions used, the event
//! struct with its layout checked at compile time, and the constants.

use std::ffi::{c_char, c_int, c_short, c_uint};

use nova_format_runtime::system_library;

/// `snd_seq_t`, `snd_seq_client_info_t`, `snd_seq_port_info_t`.
#[repr(C)]
pub(super) struct Opaque {
    _opaque: [u8; 0],
}

/// `snd_seq_addr_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(super) struct Addr {
    pub(super) client: u8,
    pub(super) port: u8,
}

/// `snd_seq_event_t`: 28 bytes, aligned to 4. `data` is the union; its `ext` member is
/// packed, so its pointer is read unaligned.
#[repr(C, align(4))]
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Event {
    pub(super) kind: u8,
    pub(super) flags: u8,
    pub(super) tag: u8,
    pub(super) queue: u8,
    pub(super) time: [u8; 8],
    pub(super) source: Addr,
    pub(super) dest: Addr,
    pub(super) data: [u8; 12],
}

const _: () = {
    assert!(size_of::<Event>() == 28);
    assert!(align_of::<Event>() == 4);
    assert!(std::mem::offset_of!(Event, time) == 4);
    assert!(std::mem::offset_of!(Event, source) == 12);
    assert!(std::mem::offset_of!(Event, dest) == 14);
    assert!(std::mem::offset_of!(Event, data) == 16);
};

system_library! {
    /// `libasound`'s sequencer functions, as `alsa/seq.h` declares them.
    pub(super) struct Asound = "libasound.so.2" {
        snd_seq_open: unsafe extern "C" fn(*mut *mut Opaque, *const c_char, c_int, c_int) -> c_int,
        snd_seq_close: unsafe extern "C" fn(*mut Opaque) -> c_int,
        snd_seq_set_client_name: unsafe extern "C" fn(*mut Opaque, *const c_char) -> c_int,
        snd_seq_client_id: unsafe extern "C" fn(*mut Opaque) -> c_int,
        snd_seq_create_simple_port: unsafe extern "C" fn(*mut Opaque, *const c_char, c_uint, c_uint) -> c_int,
        snd_seq_delete_simple_port: unsafe extern "C" fn(*mut Opaque, c_int) -> c_int,
        snd_seq_connect_from: unsafe extern "C" fn(*mut Opaque, c_int, c_int, c_int) -> c_int,
        snd_seq_connect_to: unsafe extern "C" fn(*mut Opaque, c_int, c_int, c_int) -> c_int,
        snd_seq_disconnect_from: unsafe extern "C" fn(*mut Opaque, c_int, c_int, c_int) -> c_int,
        snd_seq_disconnect_to: unsafe extern "C" fn(*mut Opaque, c_int, c_int, c_int) -> c_int,
        snd_seq_client_info_malloc: unsafe extern "C" fn(*mut *mut Opaque) -> c_int,
        snd_seq_client_info_free: unsafe extern "C" fn(*mut Opaque),
        snd_seq_client_info_set_client: unsafe extern "C" fn(*mut Opaque, c_int),
        snd_seq_client_info_get_client: unsafe extern "C" fn(*const Opaque) -> c_int,
        snd_seq_client_info_get_name: unsafe extern "C" fn(*mut Opaque) -> *const c_char,
        snd_seq_client_info_get_type: unsafe extern "C" fn(*const Opaque) -> c_int,
        snd_seq_query_next_client: unsafe extern "C" fn(*mut Opaque, *mut Opaque) -> c_int,
        snd_seq_port_info_malloc: unsafe extern "C" fn(*mut *mut Opaque) -> c_int,
        snd_seq_port_info_free: unsafe extern "C" fn(*mut Opaque),
        snd_seq_port_info_set_client: unsafe extern "C" fn(*mut Opaque, c_int),
        snd_seq_port_info_set_port: unsafe extern "C" fn(*mut Opaque, c_int),
        snd_seq_port_info_get_port: unsafe extern "C" fn(*const Opaque) -> c_int,
        snd_seq_port_info_get_name: unsafe extern "C" fn(*const Opaque) -> *const c_char,
        snd_seq_port_info_get_capability: unsafe extern "C" fn(*const Opaque) -> c_uint,
        snd_seq_query_next_port: unsafe extern "C" fn(*mut Opaque, *mut Opaque) -> c_int,
        snd_seq_poll_descriptors_count: unsafe extern "C" fn(*mut Opaque, c_short) -> c_int,
        snd_seq_poll_descriptors: unsafe extern "C" fn(*mut Opaque, *mut libc::pollfd, c_uint, c_short) -> c_int,
        snd_seq_event_input: unsafe extern "C" fn(*mut Opaque, *mut *mut Event) -> c_int,
        snd_seq_event_output_direct: unsafe extern "C" fn(*mut Opaque, *mut Event) -> c_int,
    }
}

pub(super) const OPEN_DUPLEX: c_int = 3;
pub(super) const NONBLOCK: c_int = 1;
pub(super) const CLIENT_SYSTEM: c_int = 0;
pub(super) const PORT_SYSTEM_ANNOUNCE: c_int = 1;
pub(super) const KERNEL_CLIENT: c_int = 2;
pub(super) const CAP_READ: c_uint = 1 << 0;
pub(super) const CAP_WRITE: c_uint = 1 << 1;
pub(super) const CAP_SUBS_READ: c_uint = 1 << 5;
pub(super) const CAP_SUBS_WRITE: c_uint = 1 << 6;
pub(super) const CAP_NO_EXPORT: c_uint = 1 << 7;
pub(super) const TYPE_MIDI_GENERIC: c_uint = 1 << 1;
pub(super) const TYPE_APPLICATION: c_uint = 1 << 20;
pub(super) const QUEUE_DIRECT: u8 = 253;
pub(super) const ADDRESS_SUBSCRIBERS: u8 = 254;
pub(super) const ADDRESS_UNKNOWN: u8 = 253;
pub(super) const LENGTH_VARIABLE: u8 = 1 << 2;

/// Event types (`snd_seq_event_type`).
pub(super) mod kind {
    pub(in crate::alsa_seq) const NOTEON: u8 = 6;
    pub(in crate::alsa_seq) const NOTEOFF: u8 = 7;
    pub(in crate::alsa_seq) const KEYPRESS: u8 = 8;
    pub(in crate::alsa_seq) const CONTROLLER: u8 = 10;
    pub(in crate::alsa_seq) const PGMCHANGE: u8 = 11;
    pub(in crate::alsa_seq) const CHANPRESS: u8 = 12;
    pub(in crate::alsa_seq) const PITCHBEND: u8 = 13;
    pub(in crate::alsa_seq) const CONTROL14: u8 = 14;
    pub(in crate::alsa_seq) const NONREGPARAM: u8 = 15;
    pub(in crate::alsa_seq) const REGPARAM: u8 = 16;
    pub(in crate::alsa_seq) const SONGPOS: u8 = 20;
    pub(in crate::alsa_seq) const SONGSEL: u8 = 21;
    pub(in crate::alsa_seq) const QFRAME: u8 = 22;
    pub(in crate::alsa_seq) const START: u8 = 30;
    pub(in crate::alsa_seq) const CONTINUE: u8 = 31;
    pub(in crate::alsa_seq) const STOP: u8 = 32;
    pub(in crate::alsa_seq) const CLOCK: u8 = 36;
    pub(in crate::alsa_seq) const TUNE_REQUEST: u8 = 40;
    pub(in crate::alsa_seq) const RESET: u8 = 41;
    pub(in crate::alsa_seq) const SENSING: u8 = 42;
    pub(in crate::alsa_seq) const CLIENT_START: u8 = 60;
    pub(in crate::alsa_seq) const PORT_CHANGE: u8 = 65;
    pub(in crate::alsa_seq) const SYSEX: u8 = 130;
}
