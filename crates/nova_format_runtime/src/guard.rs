//! The panic guard for foreign entry points.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Runs the body of a foreign entry point, answering `fallback` if it panics.
///
/// A panic must never leave Rust: unwinding into a host's or driver's frames is undefined
/// behaviour, and out of an `extern "C"` or `extern "system"` function it aborts the
/// process. `what` names the entry point in the log ("vst3 IAudioProcessor::process").
///
/// The panic is logged through the real-time logger when one is draining, so the guard
/// adds no lock of its own on an audio thread.
pub fn guard<R>(what: &str, fallback: R, call: impl FnOnce() -> R) -> R {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(result) => result,
        Err(payload) => {
            log_panic(what, payload.as_ref());
            fallback
        }
    }
}

/// The message a panic carried, when it is text (as `panic!` and failed `expect`s are).
pub fn panic_message(payload: &(dyn Any + Send)) -> Option<&str> {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
}

pub(crate) fn log_panic(what: &str, payload: &(dyn Any + Send)) {
    let message = panic_message(payload).unwrap_or("no message");
    if nova_log::rt_log_enabled(log::Level::Error, module_path!()) {
        nova_log::rterror!("{what}: panicked: {message}");
    } else {
        log::error!("{what}: panicked: {message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_becomes_the_fallback() {
        assert_eq!(guard("test", -1, || panic!("boom")), -1);
    }

    #[test]
    fn a_body_that_returns_is_passed_through() {
        assert_eq!(guard("test", -1, || 7), 7);
    }

    #[test]
    fn text_payloads_are_read_whether_static_or_formatted() {
        let fixed = catch_unwind(|| panic!("fixed")).unwrap_err();
        assert_eq!(panic_message(fixed.as_ref()), Some("fixed"));
        let formatted = catch_unwind(|| panic!("value {}", 3)).unwrap_err();
        assert_eq!(panic_message(formatted.as_ref()), Some("value 3"));
        let other = catch_unwind(|| std::panic::panic_any(5_u8)).unwrap_err();
        assert_eq!(panic_message(other.as_ref()), None);
    }
}
