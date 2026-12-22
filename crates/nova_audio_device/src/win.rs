//! Windows plumbing the WASAPI and ASIO backends share: COM apartments on Nova's own
//! threads, the process's multithreaded apartment, event handles, and the strings and
//! errors COM hands back.

use std::sync::OnceLock;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Com::{
    COINIT, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows_core::{PCWSTR, PWSTR};

use crate::AudioError;

/// Keeps a multithreaded apartment alive for the whole process, once, so that WASAPI calls
/// work on any thread without Nova choosing the caller's apartment: a thread that never
/// initialised COM joins this implicit MTA, and one that did (the UI thread, which WebView2
/// needs single-threaded) keeps its own. Nova's threads join the MTA explicitly
/// ([`ComThread`]). The usage is never released; COM tears the MTA down at exit.
pub(crate) fn ensure_mta() -> Result<(), AudioError> {
    static MTA: OnceLock<Result<(), i32>> = OnceLock::new();
    let started = *MTA.get_or_init(|| {
        // SAFETY: no preconditions; the cookie is deliberately kept for the process's life.
        unsafe { CoIncrementMTAUsage() }
            .map(|_cookie| ())
            .map_err(|error| error.code().0)
    });
    started.map_err(|code| AudioError::Os {
        context: "starting COM's multithreaded apartment".into(),
        code: i64::from(code),
    })
}

/// The calling thread in a COM apartment until dropped. For Nova's own threads (WASAPI's
/// audio and watch threads, ASIO's host thread), which nothing else initialises.
pub(crate) struct ComThread {
    initialised: bool,
    /// Apartments belong to threads.
    _thread: std::marker::PhantomData<*const ()>,
}

impl ComThread {
    pub(crate) fn multithreaded() -> Self {
        Self::new(COINIT_MULTITHREADED)
    }

    /// A single-threaded apartment: the thread must pump window messages.
    #[cfg_attr(
        not(feature = "asio"),
        allow(dead_code, reason = "only the ASIO host's thread pumps messages")
    )]
    pub(crate) fn single_threaded() -> Self {
        Self::new(COINIT_APARTMENTTHREADED)
    }

    fn new(apartment: COINIT) -> Self {
        // SAFETY: no reserved pointer; balanced by `CoUninitialize` in `drop` on success.
        let result = unsafe { CoInitializeEx(None, apartment) };
        if result.is_err() {
            log::warn!("COM refused an apartment for one of Nova's audio threads ({result:?})");
        }
        Self {
            initialised: result.is_ok(),
            _thread: std::marker::PhantomData,
        }
    }
}

impl Drop for ComThread {
    fn drop(&mut self) {
        if self.initialised {
            // SAFETY: balances the successful `CoInitializeEx` on this thread (not `Send`).
            unsafe { CoUninitialize() };
        }
    }
}

/// An auto-reset event, closed on drop.
pub(crate) struct Event(HANDLE);

// SAFETY: an event handle is a kernel object any thread may wait on, set or close.
unsafe impl Send for Event {}
// SAFETY: as above; `set` and waiting need no exclusive access.
unsafe impl Sync for Event {}

impl Event {
    pub(crate) fn new() -> Result<Self, AudioError> {
        // SAFETY: default security, auto-reset, initially unset, unnamed.
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map(Self)
            .map_err(|error| os_error("creating an event", &error))
    }

    pub(crate) fn handle(&self) -> HANDLE {
        self.0
    }

    pub(crate) fn set(&self) {
        // SAFETY: a handle this value owns. It can only fail for an invalid handle.
        if let Err(error) = unsafe { SetEvent(self.0) } {
            log::error!("setting an event failed: {error}");
        }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: a handle this value owns, closed once.
        if let Err(error) = unsafe { CloseHandle(self.0) } {
            log::error!("closing an event failed: {error}");
        }
    }
}

/// Takes a string COM allocated, freeing it.
pub(crate) fn take_string(text: PWSTR) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: a null-terminated string COM allocated with CoTaskMemAlloc, freed once here.
    unsafe {
        let string = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as *const _));
        string
    }
}

/// `text` as a null-terminated UTF-16 string.
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn os_error(context: &str, error: &windows_core::Error) -> AudioError {
    AudioError::Os {
        context: context.to_string(),
        code: i64::from(error.code().0),
    }
}
