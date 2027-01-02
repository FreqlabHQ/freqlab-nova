use std::ffi::c_char;
use std::ptr;

use clap_sys::process::{CLAP_PROCESS_ERROR, clap_process_status};
use clap_sys::stream::{clap_istream, clap_ostream};

/// Writes all of `bytes`, looping over partial writes.
///
/// # Safety
///
/// `stream` must be a valid `clap_ostream` for the duration of the call.
pub(super) unsafe fn write_stream(stream: *const clap_ostream, bytes: &[u8]) -> bool {
    // SAFETY: guaranteed by the caller.
    let Some(write) = (unsafe { (*stream).write }) else {
        log::warn!(
            "ffi.write_stream: stream has no write callback byte_len={}",
            bytes.len()
        );
        return false;
    };
    let mut offset = 0;
    while offset < bytes.len() {
        let offered = bytes.len() - offset;
        // SAFETY: the stream is valid (caller) and the slice outlives the call.
        let written = unsafe { write(stream, bytes[offset..].as_ptr().cast(), offered as u64) };
        // A count above what was offered is a host that miscounts: nothing says how much
        // of the state it kept.
        if written <= 0 || written as u64 > offered as u64 {
            log::warn!(
                "ffi.write_stream: write failed written={written} offset={offset} byte_len={}",
                bytes.len()
            );
            return false;
        }
        offset += written as usize;
    }
    true
}

/// Reads until end of stream; `None` on a read error or past `max_len` bytes.
///
/// # Safety
///
/// `stream` must be a valid `clap_istream` for the duration of the call.
pub(super) unsafe fn read_stream_to_end(
    stream: *const clap_istream,
    max_len: usize,
) -> Option<Vec<u8>> {
    // SAFETY: guaranteed by the caller.
    let Some(read) = (unsafe { (*stream).read }) else {
        log::warn!("ffi.read_stream_to_end: stream has no read callback max_len={max_len}");
        return None;
    };
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        // SAFETY: the stream is valid (caller); `chunk` has room for the requested size.
        let read_count = unsafe { read(stream, chunk.as_mut_ptr().cast(), chunk.len() as u64) };
        if read_count < 0 {
            log::warn!("ffi.read_stream_to_end: read failed read_count={read_count}");
            return None;
        }
        if read_count == 0 {
            return Some(bytes);
        }
        let read_count = read_count as usize;
        // More than was asked for: the host wrote past `chunk`, or miscounts.
        if read_count > chunk.len() {
            log::warn!(
                "ffi.read_stream_to_end: the stream reports {read_count} bytes for a read of {}",
                chunk.len()
            );
            return None;
        }
        if bytes.len().saturating_add(read_count) > max_len {
            log::warn!("ffi.read_stream_to_end: state too large max_len={max_len}");
            return None;
        }
        bytes.extend_from_slice(&chunk[..read_count]);
    }
}

/// Fills a fixed CLAP string field, NUL-terminated and cut at a character boundary: a
/// truncated name stays valid UTF-8 (hosts convert it, and the AU and VST3 wrappers drop
/// or garble a string that isn't).
pub(super) fn fill_c_char_array<const N: usize>(target: &mut [c_char; N], text: &str) {
    target.fill(0);
    let text = nova_format_runtime::utf8_prefix(text, N.saturating_sub(1));
    for (dst, src) in target.iter_mut().zip(text.bytes()) {
        *dst = src as c_char;
    }
}

/// Writes `text` NUL-terminated, cut at a character boundary to fit `capacity` bytes.
///
/// # Safety
///
/// `out_buffer` must be null or writable for `capacity` bytes.
pub(super) unsafe fn write_c_str_buffer(
    out_buffer: *mut c_char,
    capacity: u32,
    text: &str,
) -> bool {
    if out_buffer.is_null() || capacity == 0 {
        log::warn!(
            "ffi.write_c_str_buffer: invalid output buffer capacity={capacity} text_len={}",
            text.len()
        );
        return false;
    }

    let bytes = nova_format_runtime::utf8_prefix(text, capacity as usize - 1).as_bytes();
    let len = bytes.len();
    // SAFETY: `len < capacity`, and the buffer holds `capacity` bytes (caller).
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), out_buffer.cast::<u8>(), len);
        *out_buffer.add(len) = 0;
    }
    true
}

pub(super) fn four_char_code(bytes: [u8; 4]) -> [c_char; 5] {
    [
        bytes[0] as c_char,
        bytes[1] as c_char,
        bytes[2] as c_char,
        bytes[3] as c_char,
        0,
    ]
}

/// Runs a C ABI callback body, turning a panic into `fallback`: unwinding into the host's
/// frames is undefined behaviour, so the host gets a conservative CLAP failure value instead.
fn ffi_guard<R>(fallback: R, f: impl FnOnce() -> R) -> R {
    nova_format_runtime::guard("clap callback", fallback, f)
}

pub(super) fn ffi_bool(f: impl FnOnce() -> bool) -> bool {
    ffi_guard(false, f)
}

/// [`ffi_bool`] for the few questions whose safe answer after a panic is `fallback`
/// rather than false.
pub(super) fn ffi_bool_or(fallback: bool, f: impl FnOnce() -> bool) -> bool {
    ffi_guard(fallback, f)
}

pub(super) fn ffi_u32(f: impl FnOnce() -> u32) -> u32 {
    ffi_guard(0, f)
}

/// [`ffi_u32`] for a count whose safe answer after a panic is `fallback` rather than zero.
pub(super) fn ffi_u32_or(fallback: u32, f: impl FnOnce() -> u32) -> u32 {
    ffi_guard(fallback, f)
}

pub(super) fn ffi_f64(f: impl FnOnce() -> f64) -> f64 {
    ffi_guard(0.0, f)
}

pub(super) fn ffi_status(f: impl FnOnce() -> clap_process_status) -> clap_process_status {
    ffi_guard(CLAP_PROCESS_ERROR, f)
}

pub(super) fn ffi_ptr<T>(f: impl FnOnce() -> *const T) -> *const T {
    ffi_guard(ptr::null(), f)
}

pub(super) fn ffi_unit(f: impl FnOnce()) {
    ffi_guard((), f)
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;

    use super::*;

    /// A stream of `remaining` bytes of 7 that reports `claimed_extra` more per read than
    /// it wrote.
    struct Source {
        remaining: usize,
        claimed_extra: i64,
    }

    unsafe extern "C" fn read(stream: *const clap_istream, buffer: *mut c_void, size: u64) -> i64 {
        // SAFETY: `ctx` is the test's `Source`, used by this call alone.
        let source = unsafe { &mut *(*stream).ctx.cast::<Source>() };
        let count = source.remaining.min(size as usize);
        source.remaining -= count;
        // SAFETY: the caller's buffer holds `size` bytes, and `count` is no more.
        unsafe { buffer.cast::<u8>().write_bytes(7, count) };
        if count == 0 {
            0
        } else {
            count as i64 + source.claimed_extra
        }
    }

    fn read_all(mut source: Source, max_len: usize) -> Option<Vec<u8>> {
        let stream = clap_istream {
            ctx: (&raw mut source).cast(),
            read: Some(read),
        };
        // SAFETY: a complete stream whose callback only touches `source`.
        unsafe { read_stream_to_end(&raw const stream, max_len) }
    }

    #[test]
    fn a_stream_is_read_to_its_end_in_chunks() {
        let source = Source {
            remaining: 10_000,
            claimed_extra: 0,
        };
        assert_eq!(read_all(source, 10_000), Some(vec![7; 10_000]));
        let source = Source {
            remaining: 10_000,
            claimed_extra: 0,
        };
        assert_eq!(read_all(source, 9_999), None, "past the limit");
    }

    #[test]
    fn a_stream_that_reports_more_than_it_was_asked_for_is_refused() {
        let source = Source {
            remaining: 4096,
            claimed_extra: 1,
        };
        assert_eq!(read_all(source, 1 << 20), None);
    }

    /// A stream that takes at most `per_write` bytes a call and reports `claimed_extra`
    /// more than it took.
    struct Sink {
        taken: Vec<u8>,
        per_write: usize,
        claimed_extra: i64,
    }

    unsafe extern "C" fn write(
        stream: *const clap_ostream,
        buffer: *const c_void,
        size: u64,
    ) -> i64 {
        // SAFETY: `ctx` is the test's `Sink`, used by this call alone; the caller's buffer
        // holds `size` bytes.
        unsafe {
            let sink = &mut *(*stream).ctx.cast::<Sink>();
            let count = sink.per_write.min(size as usize);
            sink.taken
                .extend_from_slice(std::slice::from_raw_parts(buffer.cast::<u8>(), count));
            count as i64 + sink.claimed_extra
        }
    }

    fn write_all(sink: &mut Sink, bytes: &[u8]) -> bool {
        let stream = clap_ostream {
            ctx: ptr::from_mut(sink).cast(),
            write: Some(write),
        };
        // SAFETY: a complete stream whose callback only touches `sink`.
        unsafe { write_stream(&raw const stream, bytes) }
    }

    #[test]
    fn a_stream_is_written_across_partial_writes() {
        let mut sink = Sink {
            taken: Vec::new(),
            per_write: 3,
            claimed_extra: 0,
        };
        assert!(write_all(&mut sink, &[1, 2, 3, 4, 5, 6, 7]));
        assert_eq!(sink.taken, [1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn a_stream_that_reports_more_written_than_it_was_offered_fails_the_save() {
        let mut sink = Sink {
            taken: Vec::new(),
            per_write: 8,
            claimed_extra: 1,
        };
        assert!(!write_all(&mut sink, &[1, 2, 3, 4]));
    }

    #[test]
    fn truncated_names_and_texts_stay_valid_utf8() {
        // "Größe" is 7 bytes ("ö" and "ß" take two each): a cut inside one backs off.
        let mut name = [0 as c_char; 6];
        fill_c_char_array(&mut name, "Größe");
        let bytes: Vec<u8> = name
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| c.to_ne_bytes()[0])
            .collect();
        assert_eq!(std::str::from_utf8(&bytes), Ok("Grö"));
        let mut buffer = [0x7f as c_char; 4];
        // SAFETY: `buffer` is writable for the four bytes of capacity passed.
        assert!(unsafe { write_c_str_buffer(buffer.as_mut_ptr(), 4, "1 µs") });
        let bytes: Vec<u8> = buffer
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| c.to_ne_bytes()[0])
            .collect();
        assert_eq!(std::str::from_utf8(&bytes), Ok("1 "));
    }
}
