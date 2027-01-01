//! A wait and wake on a 32-bit word in shared memory, the same on every platform.
//!
//! On Linux and macOS it is the word's own futex ([`wait()`](crate::wait) and
//! [`wake()`](crate::wake)), and a [`Signal`] holds nothing. Windows' address wait
//! (`WaitOnAddress`) works within a process only, so there a [`Signal`] holds an
//! auto-reset event, which the other process gets a handle to: a wake sets it, and a wait
//! that still sees the expected value waits on it. A wake nobody waits for stays set, so
//! the next wait returns at once, and the caller's loop reads the word again.

use std::io;
use std::sync::atomic::AtomicU32;
use std::time::Duration;

/// The wake of one word in shared memory: each process holds its own [`Signal`] for it.
#[derive(Debug)]
pub struct Signal {
    #[cfg(windows)]
    event: std::os::windows::io::OwnedHandle,
}

#[cfg(unix)]
impl Signal {
    /// A signal for a word.
    ///
    /// # Errors
    ///
    /// None on Linux and macOS (the futex needs nothing made).
    pub fn new() -> io::Result<Self> {
        Ok(Self {})
    }

    /// Waits while `word` holds `expected`, for `timeout` at most; may return early, so
    /// callers loop on the word.
    pub fn wait(&self, word: &AtomicU32, expected: u32, timeout: Duration) {
        crate::wait(word, expected, timeout);
    }

    /// Wakes one waiter on `word`.
    pub fn wake(&self, word: &AtomicU32) {
        crate::wake(word);
    }
}

#[cfg(windows)]
impl Signal {
    /// A signal for a word: an unnamed auto-reset event.
    ///
    /// # Errors
    ///
    /// The OS error when the event can't be created.
    pub fn new() -> io::Result<Self> {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::Threading::CreateEventW;
        // SAFETY: no attributes or name; an auto-reset event, not set.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle was just created and is owned here.
        let event = unsafe { OwnedHandle::from_raw_handle(event) };
        Ok(Self { event })
    }

    /// The signal the other process sent for a word: its handle, duplicated into this
    /// process.
    pub fn from_handle(event: std::os::windows::io::OwnedHandle) -> Self {
        Self { event }
    }

    /// The event's handle, to duplicate into the other process.
    pub fn handle(&self) -> std::os::windows::io::RawHandle {
        use std::os::windows::io::AsRawHandle;
        self.event.as_raw_handle()
    }

    /// Waits while `word` holds `expected`, for `timeout` at most; may return early (a wake
    /// left set by an earlier one), so callers loop on the word.
    pub fn wait(&self, word: &AtomicU32, expected: u32, timeout: Duration) {
        use std::os::windows::io::AsRawHandle;
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        if word.load(Ordering::Acquire) != expected {
            return;
        }
        // At least a millisecond: a zero wait would spin a caller's loop.
        let millis = timeout.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32;
        // SAFETY: the event this signal owns.
        unsafe { WaitForSingleObject(self.event.as_raw_handle(), millis) };
    }

    /// Wakes the waiter on `word` (the word's new value is already stored).
    pub fn wake(&self, word: &AtomicU32) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Threading::SetEvent;
        let _ = word;
        // SAFETY: the event this signal owns.
        unsafe { SetEvent(self.event.as_raw_handle()) };
    }
}
