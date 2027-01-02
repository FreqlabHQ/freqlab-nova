//! Logging for Nova plugins.
//!
//! Regular records go through the `log` facade to a writer thread, which owns the log
//! file. Audio threads use the `rt*` macros: they write into a fixed-size buffer without
//! waiting, allocating or locking, and the writer thread drains it.
//!
//! Real-time records keep their own order (`seq`) and regular records theirs; the two
//! paths are separate, so the order between them isn't kept.
//!
//! A plugin's file log is written to the file only. A standalone app's is also copied to
//! stderr. A thread's warnings and errors can also go to a host's log while the host calls
//! the plugin ([`forward_warnings`]).

#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod dotenv;
mod file_logger;
mod forward;
mod rt;

pub use file_logger::{
    LogConfig, LogOutput, PluginLogInstanceGuard, PluginLogRuntime, RecentLogFilesOptions,
    StandaloneLogRuntime, collect_recent_log_files, configure_plugin, configure_standalone,
    current_log_dir, current_log_file, flush_pending_logs_blocking,
};
pub use forward::{Forward, ForwardScope, forward, forward_warnings};
pub use rt::rt_log_enabled;
/// Writes one real-time record: the `rt*` macros' way into the buffer, which other crates'
/// logging macros forward to.
#[doc(hidden)]
pub use rt::write_rt_log as __write_rt_log;

/// The level type the `rt*` macros name, so a crate that uses them needs no `log`
/// dependency of its own.
#[doc(hidden)]
pub use log::Level as __Level;

/// The shared body of the `rt*` macros: checks the level filter, then writes the record
/// into the real-time buffer without allocating.
#[doc(hidden)]
#[macro_export]
macro_rules! __rt_log {
    ($level:expr, target: $target:expr, $($arg:tt)+) => {{
        if $crate::rt_log_enabled($level, $target) {
            $crate::__write_rt_log($level, $target, format_args!($($arg)+));
        }
    }};
    ($level:expr, $($arg:tt)+) => {{
        if $crate::rt_log_enabled($level, module_path!()) {
            $crate::__write_rt_log($level, module_path!(), format_args!($($arg)+));
        }
    }};
}

/// `log::trace!` for the audio thread.
#[macro_export]
macro_rules! rttrace {
    ($($arg:tt)+) => { $crate::__rt_log!($crate::__Level::Trace, $($arg)+) };
}

/// `log::debug!` for the audio thread.
#[macro_export]
macro_rules! rtdebug {
    ($($arg:tt)+) => { $crate::__rt_log!($crate::__Level::Debug, $($arg)+) };
}

/// `log::info!` for the audio thread.
#[macro_export]
macro_rules! rtinfo {
    ($($arg:tt)+) => { $crate::__rt_log!($crate::__Level::Info, $($arg)+) };
}

/// `log::warn!` for the audio thread.
#[macro_export]
macro_rules! rtwarn {
    ($($arg:tt)+) => { $crate::__rt_log!($crate::__Level::Warn, $($arg)+) };
}

/// `log::error!` for the audio thread.
#[macro_export]
macro_rules! rterror {
    ($($arg:tt)+) => { $crate::__rt_log!($crate::__Level::Error, $($arg)+) };
}

#[cfg(test)]
mod tests {
    /// Stands in for a caller with no `log` crate in scope: the macros must reach the
    /// level through `$crate`, not through whatever `log` names where they expand.
    mod log {}

    #[test]
    fn every_rt_macro_takes_a_message_with_or_without_a_target() {
        // Whether a record is kept depends on the installed logger; this checks that each
        // macro and form expands and runs. The lock keeps these records out of tests that
        // count what the real-time buffer holds.
        let _drain = crate::rt::TEST_DRAIN_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let value = 3;
        crate::rttrace!("trace {value}");
        crate::rttrace!(target: "nova_log::test", "trace {value}");
        crate::rtdebug!("debug {value}");
        crate::rtdebug!(target: "nova_log::test", "debug {value}");
        crate::rtinfo!("info {value}");
        crate::rtinfo!(target: "nova_log::test", "info {value}");
        crate::rtwarn!("warn {value}");
        crate::rtwarn!(target: "nova_log::test", "warn {value}");
        crate::rterror!("error {value}");
        crate::rterror!(target: "nova_log::test", "error {value}");
    }
}
