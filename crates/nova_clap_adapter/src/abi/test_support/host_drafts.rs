//! The recording host's side of the log and of draft extensions.

use std::ffi::{CStr, c_char};
use std::sync::atomic::Ordering;

use clap_sys::ext::log::{clap_host_log, clap_log_severity};
use clap_sys::host::clap_host;

use super::recorder;
use crate::clap_draft::{
    CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_GAIN_RESPONSE, ClapHostMiniCurveDisplay,
    ClapMiniCurveDisplayCurveHints,
};

/// The axes the host asks for gain-response curves; it has none for other kinds.
pub(in crate::abi) const GAIN_RESPONSE_AXES: ClapMiniCurveDisplayCurveHints =
    ClapMiniCurveDisplayCurveHints {
        x_min: 100.0,
        x_max: 10_000.0,
        y_min: -12.0,
        y_max: 12.0,
    };

pub(super) static HOST_CURVE_DISPLAY: ClapHostMiniCurveDisplay = ClapHostMiniCurveDisplay {
    get_hints: Some(host_curve_hints),
    set_dynamic: Some(host_curve_set_dynamic),
    changed: None,
};

unsafe extern "C" fn host_curve_hints(
    _host: *const clap_host,
    kind: u32,
    hints: *mut ClapMiniCurveDisplayCurveHints,
) -> bool {
    if kind != CLAP_MINI_CURVE_DISPLAY_CURVE_KIND_GAIN_RESPONSE {
        return false;
    }
    // SAFETY: the adapter's hints, writable for the call.
    unsafe { hints.write(GAIN_RESPONSE_AXES) };
    true
}

unsafe extern "C" fn host_curve_set_dynamic(host: *const clap_host, is_dynamic: bool) {
    if is_dynamic {
        // SAFETY: the adapter passes back the host it was created with.
        unsafe { recorder(host) }
            .curves_set_dynamic
            .fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) static HOST_LOG: clap_host_log = clap_host_log {
    log: Some(host_log),
};

unsafe extern "C" fn host_log(
    host: *const clap_host,
    severity: clap_log_severity,
    message: *const c_char,
) {
    // SAFETY: the adapter passes back its host and a NUL-terminated message.
    unsafe {
        let message = CStr::from_ptr(message).to_string_lossy().into_owned();
        recorder(host).log.lock().push((severity, message));
    }
}
