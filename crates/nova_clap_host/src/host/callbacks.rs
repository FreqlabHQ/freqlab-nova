//! Host-side callbacks the plugin calls: notifications, extensions, state streams.

use super::*;

pub(super) fn host_data(host: *const clap_host) -> Option<&'static HostData> {
    // SAFETY: `host_data` points at the host's `HostData`, which outlives the plugin.
    unsafe {
        host.as_ref()
            .and_then(|host| (host.host_data as *const HostData).as_ref())
    }
}

pub(super) unsafe extern "C" fn host_tail_changed(host: *const clap_host) {
    if let Some(host_data) = host_data(host) {
        host_data
            .tail_changed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub(super) unsafe extern "C" fn host_latency_changed(host: *const clap_host) {
    if let Some(host_data) = host_data(host) {
        host_data
            .latency_changed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

static HOST_TAIL: clap_sys::ext::tail::clap_host_tail = clap_sys::ext::tail::clap_host_tail {
    changed: Some(host_tail_changed),
};
static HOST_LATENCY: clap_sys::ext::latency::clap_host_latency =
    clap_sys::ext::latency::clap_host_latency {
        changed: Some(host_latency_changed),
    };

static HOST_NOTE_PORTS: clap_sys::ext::note_ports::clap_host_note_ports =
    clap_sys::ext::note_ports::clap_host_note_ports {
        supported_dialects: Some(host_supported_dialects),
        rescan: Some(host_note_ports_rescan),
    };

unsafe extern "C" fn host_supported_dialects(host: *const clap_host) -> u32 {
    host_data(host).map_or(0, |host_data| {
        host_data
            .dialects
            .load(std::sync::atomic::Ordering::Relaxed)
    })
}

unsafe extern "C" fn host_note_ports_rescan(_: *const clap_host, _: u32) {}

/// Every rescan flag is supported, as a host that re-reads everything would.
static HOST_AUDIO_PORTS: clap_sys::ext::audio_ports::clap_host_audio_ports =
    clap_sys::ext::audio_ports::clap_host_audio_ports {
        is_rescan_flag_supported: Some(host_audio_ports_flag_supported),
        rescan: Some(host_audio_ports_rescan),
    };

unsafe extern "C" fn host_audio_ports_flag_supported(_: *const clap_host, _: u32) -> bool {
    true
}

unsafe extern "C" fn host_audio_ports_rescan(host: *const clap_host, flags: u32) {
    if let Some(host_data) = host_data(host) {
        use std::sync::atomic::Ordering::Relaxed;
        host_data.audio_ports_rescans.fetch_add(1, Relaxed);
        host_data.audio_ports_rescan_flags.fetch_or(flags, Relaxed);
    }
}

pub(super) unsafe extern "C" fn host_get_extension(
    host: *const clap_host,
    id: *const c_char,
) -> *const c_void {
    if id.is_null() {
        return ptr::null();
    }
    // SAFETY: the plugin passes a NUL-terminated extension ID.
    let id = unsafe { CStr::from_ptr(id) };
    if id == clap_sys::ext::tail::CLAP_EXT_TAIL {
        &HOST_TAIL as *const _ as *const c_void
    } else if id == c"clap-wrapper.host-information/0"
        && host_data(host).is_some_and(|host_data| !host_data.wrapper_flavor.is_empty())
    {
        &HOST_WRAPPER_INFORMATION as *const _ as *const c_void
    } else if id == clap_sys::ext::track_info::CLAP_EXT_TRACK_INFO
        && host_data(host).is_some_and(|host_data| {
            host_data
                .track
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some()
        })
    {
        &HOST_TRACK_INFO as *const _ as *const c_void
    } else if id == clap_sys::ext::draft::transport_control::CLAP_EXT_TRANSPORT_CONTROL {
        &HOST_TRANSPORT_CONTROL as *const _ as *const c_void
    } else if id == clap_sys::ext::latency::CLAP_EXT_LATENCY {
        &HOST_LATENCY as *const _ as *const c_void
    } else if id == clap_sys::ext::audio_ports::CLAP_EXT_AUDIO_PORTS {
        &HOST_AUDIO_PORTS as *const _ as *const c_void
    } else if id == clap_sys::ext::note_ports::CLAP_EXT_NOTE_PORTS
        && host_data(host).is_some_and(|host_data| {
            host_data
                .dialects
                .load(std::sync::atomic::Ordering::Relaxed)
                != 0
        })
    {
        &HOST_NOTE_PORTS as *const _ as *const c_void
    } else if id == clap_sys::ext::timer_support::CLAP_EXT_TIMER_SUPPORT {
        &main_loop::HOST_TIMER_SUPPORT as *const _ as *const c_void
    } else if id == clap_sys::ext::posix_fd_support::CLAP_EXT_POSIX_FD_SUPPORT {
        posix_fd_support()
    } else {
        ptr::null()
    }
}

#[cfg(unix)]
fn posix_fd_support() -> *const c_void {
    &main_loop::fds::HOST_POSIX_FD_SUPPORT as *const _ as *const c_void
}

#[cfg(not(unix))]
fn posix_fd_support() -> *const c_void {
    ptr::null()
}

pub(super) unsafe extern "C" fn host_request(host: *const clap_host) {
    if let Some(host_data) = host_data(host) {
        host_data
            .callback
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        host_data
            .callback_pending
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

/// clap-wrapper's `clap_wrapper_host_information_t`.
#[repr(C)]
struct WrapperHostInformation {
    get_wrapper_flavor: Option<unsafe extern "C" fn(*const clap_host) -> *const c_char>,
    get_underlying_host_name: Option<unsafe extern "C" fn(*const clap_host) -> *const c_char>,
}

unsafe extern "C" fn host_wrapper_flavor(host: *const clap_host) -> *const c_char {
    host_data(host).map_or(ptr::null(), |host_data| {
        host_data.wrapper_flavor.as_ptr() as *const c_char
    })
}

unsafe extern "C" fn host_underlying_name(_: *const clap_host) -> *const c_char {
    c"nova-test-host".as_ptr()
}

static HOST_WRAPPER_INFORMATION: WrapperHostInformation = WrapperHostInformation {
    get_wrapper_flavor: Some(host_wrapper_flavor),
    get_underlying_host_name: Some(host_underlying_name),
};
pub(super) unsafe extern "C" fn host_request_process(host: *const clap_host) {
    if let Some(host_data) = host_data(host) {
        host_data
            .process
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}
pub(super) unsafe extern "C" fn host_request_restart(host: *const clap_host) {
    if let Some(host_data) = host_data(host) {
        host_data
            .restart
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub(super) unsafe extern "C" fn ostream_write(
    stream: *const clap_ostream,
    buffer: *const c_void,
    size: u64,
) -> i64 {
    // SAFETY: `ctx` is the `Vec` `save_state` put in this stream for the call that is running.
    let bytes = unsafe { &mut *((*stream).ctx as *mut Vec<u8>) };
    // SAFETY: the plugin passes `size` readable bytes at `buffer`.
    bytes.extend_from_slice(unsafe {
        std::slice::from_raw_parts(buffer as *const u8, size as usize)
    });
    size as i64
}

pub(super) struct ReadCursor {
    pub(super) bytes: Vec<u8>,
    pub(super) position: usize,
}

pub(super) unsafe extern "C" fn istream_read(
    stream: *const clap_istream,
    buffer: *mut c_void,
    size: u64,
) -> i64 {
    // SAFETY: `ctx` is the cursor `load_state` put in this stream for the call that is running.
    let cursor = unsafe { &mut *((*stream).ctx as *mut ReadCursor) };
    let count = (size as usize).min(cursor.bytes.len() - cursor.position);
    // SAFETY: `count` is at most the plugin's `size` writable bytes and at most what is left of
    // the state.
    unsafe {
        ptr::copy_nonoverlapping(
            cursor.bytes[cursor.position..].as_ptr(),
            buffer as *mut u8,
            count,
        );
    }
    cursor.position += count;
    count as i64
}

fn record_transport(host: *const clap_host, request: String) {
    if let Some(host_data) = host_data(host) {
        host_data
            .transport
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request);
    }
}

fn beats(time: clap_sys::fixedpoint::clap_beattime) -> f64 {
    time as f64 / clap_sys::fixedpoint::CLAP_BEATTIME_FACTOR as f64
}

unsafe extern "C" fn transport_start(host: *const clap_host) {
    record_transport(host, "start".into());
}
unsafe extern "C" fn transport_stop(host: *const clap_host) {
    record_transport(host, "stop".into());
}
unsafe extern "C" fn transport_continue(host: *const clap_host) {
    record_transport(host, "continue".into());
}
unsafe extern "C" fn transport_pause(host: *const clap_host) {
    record_transport(host, "pause".into());
}
unsafe extern "C" fn transport_toggle_play(host: *const clap_host) {
    record_transport(host, "toggle-play".into());
}
unsafe extern "C" fn transport_jump(
    host: *const clap_host,
    position: clap_sys::fixedpoint::clap_beattime,
) {
    record_transport(host, format!("jump {}", beats(position)));
}
unsafe extern "C" fn transport_loop_region(
    host: *const clap_host,
    start: clap_sys::fixedpoint::clap_beattime,
    duration: clap_sys::fixedpoint::clap_beattime,
) {
    record_transport(host, format!("loop {} {}", beats(start), beats(duration)));
}
unsafe extern "C" fn transport_toggle_loop(host: *const clap_host) {
    record_transport(host, "toggle-loop".into());
}
unsafe extern "C" fn transport_enable_loop(host: *const clap_host, on: bool) {
    record_transport(host, format!("loop {}", if on { "on" } else { "off" }));
}
unsafe extern "C" fn transport_record(host: *const clap_host, on: bool) {
    record_transport(host, format!("record {}", if on { "on" } else { "off" }));
}
unsafe extern "C" fn transport_toggle_record(host: *const clap_host) {
    record_transport(host, "toggle-record".into());
}

static HOST_TRANSPORT_CONTROL:
    clap_sys::ext::draft::transport_control::clap_host_transport_control =
    clap_sys::ext::draft::transport_control::clap_host_transport_control {
        request_start: Some(transport_start),
        request_stop: Some(transport_stop),
        request_continue: Some(transport_continue),
        request_pause: Some(transport_pause),
        request_toggle_play: Some(transport_toggle_play),
        request_jump: Some(transport_jump),
        request_loop_region: Some(transport_loop_region),
        request_toggle_loop: Some(transport_toggle_loop),
        request_enable_loop: Some(transport_enable_loop),
        request_record: Some(transport_record),
        request_toggle_record: Some(transport_toggle_record),
    };

static HOST_TRACK_INFO: clap_sys::ext::track_info::clap_host_track_info =
    clap_sys::ext::track_info::clap_host_track_info {
        get: Some(host_track_info_get),
    };

unsafe extern "C" fn host_track_info_get(
    host: *const clap_host,
    info: *mut clap_sys::ext::track_info::clap_track_info,
) -> bool {
    use clap_sys::ext::track_info::{
        CLAP_TRACK_INFO_HAS_TRACK_COLOR, CLAP_TRACK_INFO_HAS_TRACK_NAME,
    };
    let Some(host_data) = host_data(host) else {
        return false;
    };
    let track = host_data
        .track
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: the plugin passes a writable `clap_track_info`, or null.
    let (Some((name, color)), Some(info)) = (track.as_ref(), unsafe { info.as_mut() }) else {
        return false;
    };
    info.flags = CLAP_TRACK_INFO_HAS_TRACK_NAME | CLAP_TRACK_INFO_HAS_TRACK_COLOR;
    info.name = [0; clap_sys::string_sizes::CLAP_NAME_SIZE];
    for (slot, byte) in info.name.iter_mut().zip(
        name.bytes()
            .take(clap_sys::string_sizes::CLAP_NAME_SIZE - 1),
    ) {
        *slot = byte as std::ffi::c_char;
    }
    info.color = clap_sys::color::clap_color {
        alpha: color[3],
        red: color[0],
        green: color[1],
        blue: color[2],
    };
    true
}
