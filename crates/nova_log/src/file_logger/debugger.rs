//! The Windows debugger output (`OutputDebugStringW`). Elsewhere the
//! debugger target writes to stderr and the "while attached" copy does nothing.

/// One record as the NUL-terminated UTF-16 `OutputDebugStringW` takes: invalid UTF-8
/// replaced, interior NULs dropped (they would cut the record short).
#[cfg_attr(
    not(any(windows, test)),
    expect(dead_code, reason = "only the Windows debugger output takes UTF-16")
)]
pub(super) fn wide_record(buf: &[u8]) -> Vec<u16> {
    String::from_utf8_lossy(buf)
        .encode_utf16()
        .filter(|&unit| unit != 0)
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
mod ffi {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub(super) fn OutputDebugStringW(output: *const u16);
        pub(super) fn IsDebuggerPresent() -> i32;
    }
}

#[cfg(windows)]
pub(super) fn write(buf: &[u8]) -> std::io::Result<()> {
    let wide = wide_record(buf);
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call.
    unsafe { ffi::OutputDebugStringW(wide.as_ptr()) };
    Ok(())
}

#[cfg(windows)]
pub(super) fn write_if_attached(buf: &[u8]) {
    // SAFETY: no arguments; reads the process's debugger flag.
    if unsafe { ffi::IsDebuggerPresent() } != 0 {
        let _ = write(buf);
    }
}

#[cfg(windows)]
pub(super) fn flush() -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub(super) fn write(buf: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    std::io::stderr().write_all(buf)
}

#[cfg(not(windows))]
pub(super) fn write_if_attached(_buf: &[u8]) {}

#[cfg(not(windows))]
pub(super) fn flush() -> std::io::Result<()> {
    use std::io::Write;
    std::io::stderr().flush()
}
