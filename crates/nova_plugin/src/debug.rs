//! Logging and debug assertions for plugin code.
//!
//! [`nova_log!`](crate::nova_log), [`nova_warn!`](crate::nova_warn),
//! [`nova_error!`](crate::nova_error) and [`nova_trace!`](crate::nova_trace) write to the
//! plugin's log file from any thread, the audio thread included: a record goes into a
//! fixed-size lock-free buffer that the log writer drains, so nothing allocates, locks or
//! touches the file system at the call. A message is cut at 256 bytes; the buffer keeps the
//! newest 4096 records between drains. For longer messages off the audio thread, use the
//! `log` crate, re-exported as [`nova_plugin::log`](crate::log) (`log::info!` and friends
//! go to the same file).
//!
//! The file is `nova_log`'s: `NOVA_LOG_DIR` picks the folder, `RUST_LOG` the level (debug
//! builds log `debug` and up, release builds `info` and up).
//!
//! [`nova_debug_assert!`](crate::nova_debug_assert) and its `_eq`, `_ne` and `_failure`
//! forms check a condition in debug builds only and, unlike `debug_assert!`, never panic:
//! a failure is logged with its file and line and counted, and the plugin keeps running in
//! the DAW. Tests read the count with
//! [`testing::debug_assert_failures`](crate::testing::debug_assert_failures).

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

static DEBUG_ASSERT_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Whether a record at `level` from `target` would be written. The macros ask before they
/// format, so a filtered-out message costs two atomic reads and evaluates no argument.
#[doc(hidden)]
#[inline]
pub fn enabled(level: log::Level, target: &'static str) -> bool {
    nova_log::rt_log_enabled(level, target)
}

/// Writes one record through the real-time log buffer.
#[doc(hidden)]
#[inline]
pub fn write(level: log::Level, target: &'static str, args: fmt::Arguments<'_>) {
    nova_log::__write_rt_log(level, target, args);
}

/// Counts a failed debug assertion and logs it. Real-time safe.
#[doc(hidden)]
#[cold]
pub fn debug_assert_failed(
    target: &'static str,
    file: &'static str,
    line: u32,
    args: fmt::Arguments<'_>,
) {
    DEBUG_ASSERT_FAILURES.fetch_add(1, Ordering::Relaxed);
    if enabled(log::Level::Error, target) {
        write(
            log::Level::Error,
            target,
            format_args!("debug assertion failed at {file}:{line}: {args}"),
        );
    }
}

/// Failed [`nova_debug_assert!`](crate::nova_debug_assert)s in this process so far.
pub(crate) fn debug_assert_failures() -> u64 {
    DEBUG_ASSERT_FAILURES.load(Ordering::Relaxed)
}

/// Logs at `info` level from any thread, the audio thread included:
/// `nova_log!("loaded {} samples", count)`.
#[macro_export]
macro_rules! nova_log {
    ($($arg:tt)+) => {
        $crate::__nova_log_at!($crate::log::Level::Info, $($arg)+)
    };
}

/// Logs at `warn` level; real-time safe like [`nova_log!`](crate::nova_log).
#[macro_export]
macro_rules! nova_warn {
    ($($arg:tt)+) => {
        $crate::__nova_log_at!($crate::log::Level::Warn, $($arg)+)
    };
}

/// Logs at `error` level; real-time safe like [`nova_log!`](crate::nova_log).
#[macro_export]
macro_rules! nova_error {
    ($($arg:tt)+) => {
        $crate::__nova_log_at!($crate::log::Level::Error, $($arg)+)
    };
}

/// Logs at `trace` level in debug builds; release builds compile it out without evaluating
/// its arguments. Real-time safe like [`nova_log!`](crate::nova_log).
#[macro_export]
macro_rules! nova_trace {
    ($($arg:tt)+) => {
        if cfg!(debug_assertions) {
            $crate::__nova_log_at!($crate::log::Level::Trace, $($arg)+)
        }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __nova_log_at {
    ($level:expr, $($arg:tt)+) => {{
        if $crate::debug::enabled($level, module_path!()) {
            $crate::debug::write($level, module_path!(), format_args!($($arg)+));
        }
    }};
}

/// `dbg!` for plugins: logs each expression with its file, line and `Debug` value at
/// `debug` level and returns the value (a tuple for several). Real-time safe when the
/// value's `Debug` doesn't allocate. Release builds only evaluate the expressions.
#[macro_export]
macro_rules! nova_dbg {
    () => {
        if cfg!(debug_assertions) {
            $crate::__nova_log_at!($crate::log::Level::Debug, "[{}:{}]", file!(), line!())
        }
    };
    ($value:expr $(,)?) => {
        match $value {
            value => {
                if cfg!(debug_assertions) {
                    $crate::__nova_log_at!(
                        $crate::log::Level::Debug,
                        "[{}:{}] {} = {:?}",
                        file!(),
                        line!(),
                        stringify!($value),
                        &value
                    );
                }
                value
            }
        }
    };
    ($($value:expr),+ $(,)?) => {
        ($($crate::nova_dbg!($value)),+,)
    };
}

/// A debug assertion that logs instead of panicking: in debug builds a false condition is
/// logged with its file and line and counted
/// ([`testing::debug_assert_failures`](crate::testing::debug_assert_failures)), and the
/// plugin carries on. Release builds don't evaluate the condition. Real-time safe.
#[macro_export]
macro_rules! nova_debug_assert {
    ($condition:expr $(,)?) => {
        if cfg!(debug_assertions) && !($condition) {
            $crate::debug::debug_assert_failed(
                module_path!(),
                file!(),
                line!(),
                format_args!("{}", stringify!($condition)),
            );
        }
    };
    ($condition:expr, $($arg:tt)+) => {
        if cfg!(debug_assertions) && !($condition) {
            $crate::debug::debug_assert_failed(
                module_path!(),
                file!(),
                line!(),
                format_args!("{}: {}", stringify!($condition), format_args!($($arg)+)),
            );
        }
    };
}

/// [`nova_debug_assert!`](crate::nova_debug_assert) for a state that should be
/// unreachable: always a failure in debug builds, with an optional message.
#[macro_export]
macro_rules! nova_debug_assert_failure {
    () => {
        if cfg!(debug_assertions) {
            $crate::debug::debug_assert_failed(
                module_path!(),
                file!(),
                line!(),
                format_args!("reached"),
            );
        }
    };
    ($($arg:tt)+) => {
        if cfg!(debug_assertions) {
            $crate::debug::debug_assert_failed(
                module_path!(),
                file!(),
                line!(),
                format_args!($($arg)+),
            );
        }
    };
}

/// [`nova_debug_assert!`](crate::nova_debug_assert) that two values are equal; the log
/// line shows both (`Debug`).
#[macro_export]
macro_rules! nova_debug_assert_eq {
    ($left:expr, $right:expr $(,)?) => {
        if cfg!(debug_assertions) {
            match (&$left, &$right) {
                (left, right) => {
                    if *left != *right {
                        $crate::debug::debug_assert_failed(
                            module_path!(),
                            file!(),
                            line!(),
                            format_args!(
                                "{} == {} (left: {:?}, right: {:?})",
                                stringify!($left),
                                stringify!($right),
                                left,
                                right
                            ),
                        );
                    }
                }
            }
        }
    };
}

/// [`nova_debug_assert!`](crate::nova_debug_assert) that two values differ; the log line
/// shows the value (`Debug`).
#[macro_export]
macro_rules! nova_debug_assert_ne {
    ($left:expr, $right:expr $(,)?) => {
        if cfg!(debug_assertions) {
            match (&$left, &$right) {
                (left, right) => {
                    if *left == *right {
                        $crate::debug::debug_assert_failed(
                            module_path!(),
                            file!(),
                            line!(),
                            format_args!(
                                "{} != {} (both: {:?})",
                                stringify!($left),
                                stringify!($right),
                                left
                            ),
                        );
                    }
                }
            }
        }
    };
}
