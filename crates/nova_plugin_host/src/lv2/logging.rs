//! What a plugin logs (the LV2 log feature): its lines, queued without blocking or
//! allocating (a plugin may log from its audio thread), and written to the host's log
//! when the host polls the plugin.
//!
//! The feature's functions take C variable arguments, so they are C (`lv2/log_shim.c`):
//! they format each line and hand it to [`sink`] here.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Mutex;

use super::features::map;
use super::ffi::Feature;

pub(crate) const LOG: &str = "http://lv2plug.in/ns/ext/log#log";
const ERROR: &str = "http://lv2plug.in/ns/ext/log#Error";
const WARNING: &str = "http://lv2plug.in/ns/ext/log#Warning";
const TRACE: &str = "http://lv2plug.in/ns/ext/log#Trace";

/// Lines waiting for the host, and the longest line kept (the shim's).
const LINES: usize = 64;
const LINE: usize = 512;

type Sink = unsafe extern "C" fn(*mut c_void, u32, *const c_char);

/// The shim's `nova_lv2_log`: `LV2_Log_Log`, then the host's sink.
#[repr(C)]
struct Shim {
    handle: *mut c_void,
    printf: *const c_void,
    vprintf: *const c_void,
    sink: Option<Sink>,
    sink_handle: *mut c_void,
}

unsafe extern "C" {
    fn nova_lv2_log_init(log: *mut Shim, sink: Sink, sink_handle: *mut c_void);
}

/// One line: its type's URID, its length, its bytes.
type Line = (u32, usize, [u8; LINE]);

/// The lines queued, in room made once.
struct Queue {
    lines: Mutex<VecDeque<Line>>,
    /// Lines dropped because the queue was full or busy.
    dropped: std::sync::atomic::AtomicU32,
}

/// The log feature for one plugin, at addresses that stay put.
pub(crate) struct Log {
    queue: Box<Queue>,
    _shim: Box<Shim>,
    _uri: CString,
    feature: Box<Feature>,
    /// The URIDs of the types written as errors, warnings and traces (notes otherwise).
    kinds: (u32, u32, u32),
}

// SAFETY: the feature points at the boxes `Log` owns; the queue behind them is a mutex.
unsafe impl Send for Log {}
// SAFETY: as above.
unsafe impl Sync for Log {}

impl Log {
    pub(crate) fn new() -> Self {
        let queue = Box::new(Queue {
            lines: Mutex::new(VecDeque::with_capacity(LINES)),
            dropped: std::sync::atomic::AtomicU32::new(0),
        });
        let mut shim = Box::new(Shim {
            handle: std::ptr::null_mut(),
            printf: std::ptr::null(),
            vprintf: std::ptr::null(),
            sink: None,
            sink_handle: std::ptr::null_mut(),
        });
        let queue_pointer = (&*queue as *const Queue).cast_mut().cast::<c_void>();
        // SAFETY: the shim's struct, which it fills; the queue outlives it (both kept here).
        unsafe { nova_lv2_log_init(&mut *shim, sink, queue_pointer) };
        let uri = CString::new(LOG).unwrap_or_default();
        let feature = Box::new(Feature {
            uri: uri.as_ptr(),
            data: (&mut *shim as *mut Shim).cast(),
        });
        Self {
            queue,
            _shim: shim,
            _uri: uri,
            feature,
            kinds: (map(ERROR), map(WARNING), map(TRACE)),
        }
    }

    /// The feature, valid while `self` is.
    pub(crate) fn feature(&self) -> *const Feature {
        &*self.feature
    }

    /// Writes the queued lines to the host's log as `plugin`'s.
    pub(crate) fn flush(&self, plugin: &str) {
        let lines: Vec<Line> = {
            let mut queue = self
                .queue
                .lines
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            queue.drain(..).collect()
        };
        let (error, warning, trace) = self.kinds;
        for (kind, length, bytes) in lines {
            let text = String::from_utf8_lossy(&bytes[..length]);
            let text = text.trim_end();
            match kind {
                _ if kind == error => {
                    log::error!(target: "nova_plugin_host::lv2", "{plugin}: {text}")
                }
                _ if kind == warning => {
                    log::warn!(target: "nova_plugin_host::lv2", "{plugin}: {text}")
                }
                _ if kind == trace => {
                    log::trace!(target: "nova_plugin_host::lv2", "{plugin}: {text}")
                }
                _ => log::info!(target: "nova_plugin_host::lv2", "{plugin}: {text}"),
            }
        }
        let dropped = self
            .queue
            .dropped
            .swap(0, std::sync::atomic::Ordering::Relaxed);
        if dropped > 0 {
            log::warn!(target: "nova_plugin_host::lv2", "{plugin}: {dropped} more lines weren't kept");
        }
    }

    /// The shim's `LV2_Log_Log`, for the tests.
    #[cfg(test)]
    fn shim(&self) -> &Shim {
        &self._shim
    }
}

/// Queues a line the shim formatted. Neither blocks nor allocates: with the queue full
/// or busy, the line is counted and dropped.
unsafe extern "C" fn sink(handle: *mut c_void, kind: u32, text: *const c_char) {
    // SAFETY: the queue `Log` handed the shim, alive as long as the feature.
    let Some(queue) = (unsafe { handle.cast::<Queue>().as_ref() }) else {
        return;
    };
    if text.is_null() {
        return;
    }
    // SAFETY: the shim's NUL-terminated line, valid for the call.
    let text = unsafe { CStr::from_ptr(text) }.to_bytes();
    let kept = match queue.lines.try_lock() {
        Ok(mut lines) if lines.len() < LINES => {
            let mut bytes = [0; LINE];
            let length = text.len().min(LINE);
            bytes[..length].copy_from_slice(&text[..length]);
            lines.push_back((kind, length, bytes));
            true
        }
        _ => false,
    };
    if !kept {
        queue
            .dropped
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Printf = unsafe extern "C" fn(*mut c_void, u32, *const c_char, ...) -> i32;

    #[test]
    fn a_plugins_printf_is_formatted_and_queued_and_a_full_queue_drops() {
        let log = Log::new();
        let shim = log.shim();
        // SAFETY: the shim's printf, filled in by its init, of this type.
        let printf: Printf = unsafe { std::mem::transmute(shim.printf) };
        // SAFETY: the shim's printf, with its handle and a format matching its arguments.
        let written = unsafe {
            printf(
                shim.handle,
                map(ERROR),
                c"%s has %d voices".as_ptr(),
                c"Synth".as_ptr(),
                8,
            )
        };
        assert_eq!(written, 18);
        {
            let lines = log.queue.lines.lock().unwrap();
            let (kind, length, bytes) = lines[0];
            assert_eq!(kind, map(ERROR));
            assert_eq!(&bytes[..length], b"Synth has 8 voices");
        }
        for _ in 0..LINES {
            // SAFETY: as above.
            unsafe { printf(shim.handle, map(TRACE), c"again".as_ptr()) };
        }
        assert_eq!(log.queue.lines.lock().unwrap().len(), LINES);
        assert_eq!(
            log.queue.dropped.load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        log.flush("Synth");
        assert!(log.queue.lines.lock().unwrap().is_empty());
        assert_eq!(
            log.queue.dropped.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }
}
