//! The stderr files of the child processes a host starts: reading one back after the
//! child died, and keeping a long-lived child's from growing without bound.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// A child's stderr file as text, at most about `limit` bytes: its start (where a panic
/// message is, before any backtrace) and its end (the last words before it died). Only
/// those bytes are read, however long the file is.
pub(crate) fn ends_of_text(path: &Path, limit: usize) -> String {
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map_or(0, |metadata| metadata.len());
    let read = |file: &mut std::fs::File, most: usize| {
        let mut bytes = Vec::with_capacity(most);
        let _ = file.take(most as u64).read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    };
    if len <= limit as u64 {
        return read(&mut file, limit);
    }
    let half = limit / 2;
    let start = read(&mut file, half);
    if file.seek(SeekFrom::End(-(half as i64))).is_err() {
        return start;
    }
    format!("{start}\n[...]\n{}", read(&mut file, half))
}

/// The size past which [`trim_own_stderr`] empties the file.
#[cfg(any(unix, windows))]
pub(crate) const STDERR_FILE_LIMIT: u64 = 1024 * 1024;

/// Empties this process's stderr when it is a file longer than [`STDERR_FILE_LIMIT`]: a
/// helper that lives as long as a session would otherwise fill the temp folder with a
/// plugin's log output. The host opens the file in append mode, so writing goes on from
/// the new start.
#[cfg(unix)]
pub(crate) fn trim_own_stderr() {
    trim_log(libc::STDERR_FILENO, STDERR_FILE_LIMIT);
}

/// As on Unix.
#[cfg(windows)]
pub(crate) fn trim_own_stderr() {
    use std::os::windows::io::AsRawHandle;
    trim_log(std::io::stderr().as_raw_handle(), STDERR_FILE_LIMIT);
}

/// The handle the host passed appends only, which can't shorten the file, so the file is
/// opened again to write for that.
#[cfg(windows)]
fn trim_log(handle: std::os::windows::io::RawHandle, limit: u64) {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK,
        GetFileType, ReOpenFile,
    };

    // SAFETY: a handle this process holds, or null; a null or closed one isn't a disk file.
    if handle.is_null() || unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
        return;
    }
    // SAFETY: a disk file's handle, borrowed for its size only: never closed here.
    let file = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_handle(handle) });
    if file
        .metadata()
        .is_ok_and(|metadata| metadata.len() <= limit)
    {
        return;
    }
    // SAFETY: the same file again, shared as the host opened it; checked before it is owned.
    let writer = unsafe {
        ReOpenFile(
            handle,
            FILE_GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            0,
        )
    };
    if writer.is_null() || writer == INVALID_HANDLE_VALUE {
        return;
    }
    // SAFETY: just opened, owned here.
    let writer = std::fs::File::from(unsafe { OwnedHandle::from_raw_handle(writer) });
    // The appending handle goes on writing at the new end.
    let _ = writer.set_len(0);
}

#[cfg(unix)]
fn trim_log(fd: std::os::fd::RawFd, limit: u64) {
    // SAFETY: `stat` is plain data that `fstat` fills in; a descriptor that isn't open
    // makes it fail, which leaves the zeroed value (not a regular file).
    let status = unsafe {
        let mut status: libc::stat = std::mem::zeroed();
        libc::fstat(fd, &mut status);
        status
    };
    let regular = status.st_mode & libc::S_IFMT == libc::S_IFREG;
    if regular && u64::try_from(status.st_size).is_ok_and(|size| size > limit) {
        // SAFETY: a system call on a descriptor number; it fails harmlessly on one that
        // is closed or read-only.
        unsafe { libc::ftruncate(fd, 0) };
    }
}

#[cfg(test)]
mod tests {
    use nova_files::PrivateTempDir;

    use super::*;

    #[test]
    fn a_long_log_is_read_at_both_ends_only() {
        let dir = PrivateTempDir::new("nova-ends").unwrap();
        let path = dir.path().join("stderr.txt");
        assert_eq!(ends_of_text(&path, 2000), "", "no file, no text");
        std::fs::write(&path, b"short").unwrap();
        assert_eq!(ends_of_text(&path, 2000), "short");
        let mut long = b"panicked at the start".to_vec();
        long.resize(8 * 1024 * 1024, b'.');
        long.extend_from_slice(b"the last words");
        std::fs::write(&path, &long).unwrap();
        let text = ends_of_text(&path, 2000);
        assert!(text.starts_with("panicked at the start"));
        assert!(text.ends_with("the last words"));
        assert_eq!(text.len(), 2000 + "\n[...]\n".len());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn a_log_file_past_its_limit_is_emptied_and_written_on_from_the_start() {
        use std::io::Write;
        #[cfg(unix)]
        use std::os::fd::AsRawFd as _;
        #[cfg(windows)]
        use std::os::windows::io::AsRawHandle as _;
        #[cfg(unix)]
        let raw = |log: &std::fs::File| log.as_raw_fd();
        #[cfg(windows)]
        let raw = |log: &std::fs::File| log.as_raw_handle();
        let dir = PrivateTempDir::new("nova-trim").unwrap();
        let path = dir.path().join("stderr.txt");
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        log.write_all(&[b'x'; 100]).unwrap();
        trim_log(raw(&log), 100);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 100, "at the limit");
        log.write_all(b"y").unwrap();
        trim_log(raw(&log), 100);
        log.write_all(b"after").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"after");
    }
}
