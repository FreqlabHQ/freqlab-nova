//! Threads a plugin starts itself (a licence check, a file load, a render), and keeping
//! the plugin's library loaded while they run.
//!
//! A host may unload the library as soon as its last plugin instance is gone (a host
//! scanning plugins does, on Windows especially). Code still running on one of the
//! plugin's threads would then crash the host. Nova's own threads are counted, and the
//! library waits for them before it's unloaded; [`spawn`] counts the plugin's too.
//! [`keep_loaded`] is for a thread that may outlast that wait.

use crate::data::{LIVE_THREADS, LiveThreads};

/// How long the library waits for counted threads before the host unloads it.
pub const UNLOAD_WAIT: std::time::Duration = crate::entry::DEINIT_WORKER_TIMEOUT;

/// Starts a thread named `name` running `work`, which the library waits for, as it does
/// for Nova's own workers, before the host unloads it: up to [`UNLOAD_WAIT`] after the
/// last plugin closed. A thread that may take longer checks [`unloading`] and returns, or
/// calls [`keep_loaded`] first.
///
/// # Errors
///
/// When the system can't start the thread.
pub fn spawn<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<T>> {
    spawn_counted(&LIVE_THREADS, name, work)
}

fn spawn_counted<T: Send + 'static>(
    threads: &'static LiveThreads,
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<T>> {
    // Counted before it starts, so an unload can't miss a thread that is starting.
    let live = threads.enter();
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _live = live;
            work()
        })
}

/// Whether the host is about to unload the library: a thread from [`spawn`] should return
/// now.
pub fn unloading() -> bool {
    LIVE_THREADS.is_unloading()
}

/// Keeps the plugin's library loaded until the host quits, for a thread that may run
/// longer than the wait before an unload ([`UNLOAD_WAIT`]). Call it before starting the
/// thread; calls after the first do nothing. Returns false when the system refused, which
/// it logs.
pub fn keep_loaded() -> bool {
    static PINNED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PINNED.get_or_init(|| {
        let pinned = pin_this_library();
        if !pinned {
            log::warn!("couldn't keep the plugin's library loaded: a host unloading it while a thread runs could crash");
        }
        pinned
    })
}

#[cfg(windows)]
fn pin_this_library() -> bool {
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
    };
    let mut module: HMODULE = std::ptr::null_mut();
    // SAFETY: with FROM_ADDRESS the "name" is an address inside this library (this
    // function's), and PIN keeps that library loaded until the process ends.
    let pinned = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            pin_this_library as fn() -> bool as *const u16,
            &mut module,
        )
    };
    pinned != 0
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn pin_this_library() -> bool {
    // SAFETY: `info` is filled by `dladdr` for an address inside this library (this
    // function's); `dli_fname` is the loaded file's path, valid while it is loaded.
    // Opening an already-loaded library with NOLOAD | NODELETE only marks it as never to
    // be unloaded; the handle is left open on purpose.
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(
            pin_this_library as fn() -> bool as *const libc::c_void,
            &mut info,
        ) == 0
            || info.dli_fname.is_null()
        {
            return false;
        }
        let handle = libc::dlopen(
            info.dli_fname,
            libc::RTLD_LAZY | libc::RTLD_NOLOAD | libc::RTLD_NODELETE,
        );
        !handle.is_null()
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn pin_this_library() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn an_unload_waits_for_a_spawned_thread() {
        static THREADS: LiveThreads = LiveThreads::new();
        let (finish, finished) = mpsc::channel::<()>();
        let thread = spawn_counted(&THREADS, "nova-test-spawn", move || {
            let _ = finished.recv();
            7
        })
        .unwrap();
        assert!(!THREADS.wait(Duration::from_millis(50)), "still running");
        finish.send(()).unwrap();
        assert_eq!(thread.join().unwrap(), 7);
        assert!(THREADS.wait(Duration::from_millis(50)));
    }

    #[test]
    fn keeping_the_library_loaded_answers_the_same_each_time() {
        let first = keep_loaded();
        assert_eq!(keep_loaded(), first);
    }
}
