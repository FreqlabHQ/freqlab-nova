//! The host's log extension (`clap_host_log`): a plugin's lines go to the `log` crate.
//!
//! From the main thread and the plugin's own threads a line is logged at once. From the
//! audio thread it is copied into a fixed queue instead, and
//! [`ClapInstance::poll`](crate::ClapInstance::poll) logs it on the main thread: what a
//! logger does with a record (format it, take a lock, write a file) is the application's
//! choice and nothing to run inside `process`. A line longer than [`AUDIO_LINE_BYTES`] is
//! cut there; lines that find the queue full are counted and the count is logged.

use std::cell::Cell;
use std::ffi::{CStr, c_char};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use clap_sys::ext::log::{
    CLAP_LOG_DEBUG, CLAP_LOG_ERROR, CLAP_LOG_FATAL, CLAP_LOG_HOST_MISBEHAVING, CLAP_LOG_INFO,
    CLAP_LOG_PLUGIN_MISBEHAVING, CLAP_LOG_WARNING, clap_host_log, clap_log_severity,
};
use clap_sys::host::clap_host;
use nova_sync::FrameRing;

use crate::host::{IN_AUDIO, shared};

const TARGET: &str = "nova_plugin_host::plugin";

/// Lines the audio thread can leave between two polls.
const AUDIO_LINES: usize = 32;
/// The most bytes kept of a line logged on the audio thread.
const AUDIO_LINE_BYTES: usize = 240;

pub(crate) static LOG: clap_host_log = clap_host_log { log: Some(log) };

fn level_of(severity: clap_log_severity) -> log::Level {
    match severity {
        CLAP_LOG_DEBUG => log::Level::Debug,
        CLAP_LOG_INFO => log::Level::Info,
        CLAP_LOG_WARNING | CLAP_LOG_HOST_MISBEHAVING | CLAP_LOG_PLUGIN_MISBEHAVING => {
            log::Level::Warn
        }
        CLAP_LOG_ERROR | CLAP_LOG_FATAL => log::Level::Error,
        _ => log::Level::Info,
    }
}

/// What a line says about who is at fault, after its text.
fn blame_of(severity: clap_log_severity) -> &'static str {
    match severity {
        CLAP_LOG_HOST_MISBEHAVING => " (host misbehaving)",
        CLAP_LOG_PLUGIN_MISBEHAVING => " (plugin misbehaving)",
        _ => "",
    }
}

unsafe extern "C" fn log(
    host: *const clap_host,
    severity: clap_log_severity,
    message: *const c_char,
) {
    let level = level_of(severity);
    // Checked first: with the level off, a line costs the plugin nothing.
    if level > log::max_level() || message.is_null() {
        return;
    }
    // SAFETY: a NUL-terminated message, valid for the call.
    let text = unsafe { CStr::from_ptr(message) };
    if IN_AUDIO.with(Cell::get) {
        if let Some(shared) = shared(host) {
            shared.audio_log.defer(severity, text.to_bytes());
        }
    } else {
        emit(severity, &text.to_string_lossy());
    }
}

fn emit(severity: clap_log_severity, text: &str) {
    log::log!(target: TARGET, level_of(severity), "{text}{}", blame_of(severity));
}

/// The lines a plugin logged on the audio thread, waiting for the main thread.
pub(crate) struct AudioLog {
    lines: FrameRing<clap_log_severity>,
    /// Held while a line goes in: thread-pool tasks log from several threads at once, and
    /// the queue takes one writer.
    writing: AtomicBool,
    dropped: AtomicU32,
}

impl AudioLog {
    /// Allocates the queue, once.
    pub(crate) fn new() -> Self {
        Self {
            lines: FrameRing::new(AUDIO_LINES, AUDIO_LINES * AUDIO_LINE_BYTES),
            writing: AtomicBool::new(false),
            dropped: AtomicU32::new(0),
        }
    }

    /// Audio thread: keeps the start of `text` for [`drain`](Self::drain). Never
    /// allocates, locks or waits: a line logged while another thread's goes in is
    /// dropped (and counted).
    fn defer(&self, severity: clap_log_severity, text: &[u8]) {
        let kept = &text[..text.len().min(AUDIO_LINE_BYTES)];
        if self.writing.swap(true, Ordering::Acquire) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if !self.lines.push(severity, kept) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        self.writing.store(false, Ordering::Release);
    }

    /// Main thread: logs what the audio thread left.
    pub(crate) fn drain(&self) {
        self.take(emit);
        let dropped = self.dropped.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            log::warn!(
                target: TARGET,
                "{dropped} more lines logged on the audio thread were dropped"
            );
        }
    }

    fn take(&self, mut line: impl FnMut(clap_log_severity, &str)) {
        if self.lines.is_empty() {
            return;
        }
        let mut bytes = Vec::with_capacity(AUDIO_LINE_BYTES);
        while let Some(frame) = self.lines.pop_into(&mut bytes) {
            // A cut may have fallen inside a character, which then reads as U+FFFD.
            line(frame.header, &String::from_utf8_lossy(&bytes));
            bytes.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HostShared;
    use crate::quirks::as_the_audio_thread;

    fn lines(log: &AudioLog) -> Vec<(clap_log_severity, String)> {
        let mut lines = Vec::new();
        log.take(|severity, text| lines.push((severity, text.to_owned())));
        lines
    }

    #[test]
    fn a_line_logged_on_the_audio_thread_waits_for_the_main_thread() {
        // The level filter is the process's; a test logger isn't needed for this.
        log::set_max_level(log::LevelFilter::Warn);
        let shared = HostShared::new();
        let host = clap_host {
            clap_version: clap_sys::version::CLAP_VERSION,
            host_data: (&raw const shared).cast_mut().cast(),
            name: std::ptr::null(),
            vendor: std::ptr::null(),
            url: std::ptr::null(),
            version: std::ptr::null(),
            get_extension: None,
            request_restart: None,
            request_process: None,
            request_callback: None,
        };
        as_the_audio_thread(|| {
            // SAFETY: a host whose data is `shared`, and NUL-terminated messages.
            unsafe {
                log(&host, CLAP_LOG_WARNING, c"clipping".as_ptr());
                log(&host, CLAP_LOG_PLUGIN_MISBEHAVING, c"late".as_ptr());
                // Below the level: not kept.
                log(&host, CLAP_LOG_DEBUG, c"detail".as_ptr());
                log(&host, CLAP_LOG_ERROR, std::ptr::null());
            }
        });
        assert_eq!(
            lines(&shared.audio_log),
            [
                (CLAP_LOG_WARNING, "clipping".to_owned()),
                (CLAP_LOG_PLUGIN_MISBEHAVING, "late".to_owned()),
            ]
        );
        assert!(lines(&shared.audio_log).is_empty(), "taken once");
        assert_eq!(
            blame_of(CLAP_LOG_PLUGIN_MISBEHAVING),
            " (plugin misbehaving)"
        );
        assert_eq!(level_of(CLAP_LOG_FATAL), log::Level::Error);
    }

    #[test]
    fn a_long_line_is_cut_and_a_full_queue_counts_what_it_drops() {
        let log = AudioLog::new();
        log.defer(CLAP_LOG_ERROR, &[b'x'; AUDIO_LINE_BYTES + 100]);
        assert_eq!(
            lines(&log),
            [(CLAP_LOG_ERROR, "x".repeat(AUDIO_LINE_BYTES))]
        );
        for _ in 0..AUDIO_LINES + 3 {
            log.defer(CLAP_LOG_WARNING, b"again");
        }
        assert_eq!(log.dropped.load(Ordering::Relaxed), 3);
        assert_eq!(lines(&log).len(), AUDIO_LINES);
        // Room again once taken.
        log.defer(CLAP_LOG_WARNING, b"after");
        assert_eq!(lines(&log), [(CLAP_LOG_WARNING, "after".to_owned())]);
    }
}
