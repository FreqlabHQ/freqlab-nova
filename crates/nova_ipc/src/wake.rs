//! Waiting on, and waking a waiter of, a 32-bit word in shared memory.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

#[cfg(target_os = "macos")]
type OsSyncWait = unsafe extern "C" fn(*mut libc::c_void, u64, usize, u32, u32, u64) -> libc::c_int;
#[cfg(target_os = "macos")]
type OsSyncWake = unsafe extern "C" fn(*mut libc::c_void, usize, u32) -> libc::c_int;
#[cfg(target_os = "macos")]
type UlockWait = unsafe extern "C" fn(u32, *mut libc::c_void, u64, u64, u64) -> libc::c_int;
#[cfg(target_os = "macos")]
type UlockWake = unsafe extern "C" fn(u32, *mut libc::c_void, u64) -> libc::c_int;

#[derive(Clone, Copy)]
enum Wake {
    #[cfg(target_os = "macos")]
    OsSync { wait: OsSyncWait, wake: OsSyncWake },
    #[cfg(target_os = "macos")]
    Ulock { wait: UlockWait, wake: UlockWake },
    #[cfg(target_os = "linux")]
    Futex,
    /// No kernel wait found: sleep in short steps.
    #[cfg(not(target_os = "linux"))]
    Sleep,
}

static WAKE: OnceLock<Wake> = OnceLock::new();

#[cfg(target_os = "macos")]
fn symbol(name: &std::ffi::CStr) -> *mut libc::c_void {
    // SAFETY: `name` is NUL-terminated and outlives the call; `RTLD_DEFAULT` is a valid
    // pseudo-handle that searches every loaded image.
    unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) }
}

fn find_wake() -> Wake {
    #[cfg(target_os = "macos")]
    {
        let (wait, wake) = (
            symbol(c"os_sync_wait_on_address_with_timeout"),
            symbol(c"os_sync_wake_by_address_any"),
        );
        if !wait.is_null() && !wake.is_null() {
            // SAFETY: both pointers are non-null symbols of libSystem, which stays loaded for
            // the life of the process, and the types are the signatures
            // `<os/os_sync_wait_on_address.h>` declares for them.
            return unsafe {
                Wake::OsSync {
                    wait: std::mem::transmute::<*mut libc::c_void, OsSyncWait>(wait),
                    wake: std::mem::transmute::<*mut libc::c_void, OsSyncWake>(wake),
                }
            };
        }
        let (wait, wake) = (symbol(c"__ulock_wait2"), symbol(c"__ulock_wake"));
        if !wait.is_null() && !wake.is_null() {
            // SAFETY: both pointers are non-null symbols of libSystem, which stays loaded for
            // the life of the process, and the types are the signatures xnu's
            // `bsd/sys/ulock.h` declares for them.
            return unsafe {
                Wake::Ulock {
                    wait: std::mem::transmute::<*mut libc::c_void, UlockWait>(wait),
                    wake: std::mem::transmute::<*mut libc::c_void, UlockWake>(wake),
                }
            };
        }
        Wake::Sleep
    }
    #[cfg(target_os = "linux")]
    {
        Wake::Futex
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Wake::Sleep
    }
}

/// Looks up the wait and wake functions. Call it on the main thread before a real-time
/// thread waits, so that thread never calls `dlsym`.
pub fn prepare() {
    WAKE.get_or_init(find_wake);
}

fn wake_impl() -> Wake {
    *WAKE.get_or_init(find_wake)
}

#[cfg(target_os = "macos")]
const OS_SYNC_SHARED: u32 = 1;
#[cfg(target_os = "macos")]
const OS_CLOCK_MACH_ABSOLUTE_TIME: u32 = 32;
#[cfg(target_os = "macos")]
const UL_COMPARE_AND_WAIT_SHARED: u32 = 3;
#[cfg(target_os = "macos")]
const ULF_NO_ERRNO: u32 = 0x0100_0000;

/// Sleeps while `word` holds `expected`, for at most `timeout` (spurious returns happen:
/// callers re-check). Real-time safe apart from the system call itself.
pub fn wait(word: &AtomicU32, expected: u32, timeout: Duration) {
    if word.load(Ordering::Acquire) != expected {
        return;
    }
    let address = word.as_ptr() as *mut libc::c_void;
    let nanos = timeout.as_nanos().clamp(1, u64::MAX as u128) as u64;
    match wake_impl() {
        #[cfg(target_os = "macos")]
        Wake::OsSync { wait, .. } => {
            // The timeout is in nanoseconds; the clock only says which clock measures it.
            // SAFETY: `address` comes from a live `&AtomicU32`, so it is 4 readable, aligned
            // bytes for the whole call, the size passed. The kernel only reads the word.
            unsafe {
                wait(
                    address,
                    u64::from(expected),
                    4,
                    OS_SYNC_SHARED,
                    OS_CLOCK_MACH_ABSOLUTE_TIME,
                    nanos,
                )
            };
        }
        #[cfg(target_os = "macos")]
        Wake::Ulock { wait, .. } => {
            // SAFETY: as for `OsSync`: `address` is a live, aligned 4-byte word, which is
            // what `UL_COMPARE_AND_WAIT_SHARED` compares. The timeout is in nanoseconds.
            unsafe {
                wait(
                    UL_COMPARE_AND_WAIT_SHARED | ULF_NO_ERRNO,
                    address,
                    u64::from(expected),
                    nanos,
                    0,
                )
            };
        }
        #[cfg(target_os = "linux")]
        Wake::Futex => {
            let timespec = libc::timespec {
                tv_sec: (nanos / 1_000_000_000) as libc::time_t,
                tv_nsec: (nanos % 1_000_000_000) as libc::c_long,
            };
            // SAFETY: `address` comes from a live `&AtomicU32` (4 aligned bytes, as a futex
            // word must be) and `timespec` lives across the call. Without the private flag
            // the wait works across processes on a shared mapping.
            unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    address,
                    libc::FUTEX_WAIT,
                    expected,
                    &timespec as *const libc::timespec,
                    std::ptr::null::<u32>(),
                    0,
                )
            };
        }
        #[cfg(not(target_os = "linux"))]
        Wake::Sleep => std::thread::sleep(timeout.min(Duration::from_micros(100))),
    }
}

/// Wakes a process waiting on `word`.
pub fn wake(word: &AtomicU32) {
    let address = word.as_ptr() as *mut libc::c_void;
    match wake_impl() {
        #[cfg(target_os = "macos")]
        Wake::OsSync { wake, .. } => {
            // SAFETY: `address` comes from a live `&AtomicU32`; the size and flag match the
            // waiter's. Waking only reads the address as a key.
            unsafe { wake(address, 4, OS_SYNC_SHARED) };
        }
        #[cfg(target_os = "macos")]
        Wake::Ulock { wake, .. } => {
            // SAFETY: as for `OsSync`: a live word used as the key the waiter passed.
            unsafe { wake(UL_COMPARE_AND_WAIT_SHARED | ULF_NO_ERRNO, address, 0) };
        }
        #[cfg(target_os = "linux")]
        Wake::Futex => {
            // Wakes one waiter, as the other platforms do.
            // SAFETY: `address` comes from a live `&AtomicU32`; `FUTEX_WAKE` uses it only as
            // the key the waiter passed.
            unsafe { libc::syscall(libc::SYS_futex, address, libc::FUTEX_WAKE, 1) };
        }
        #[cfg(not(target_os = "linux"))]
        Wake::Sleep => {}
    }
}

/// Which wait the platform gave (for logs and the overhead measurement).
pub fn wake_mechanism() -> &'static str {
    match wake_impl() {
        #[cfg(target_os = "macos")]
        Wake::OsSync { .. } => "os_sync_wait_on_address",
        #[cfg(target_os = "macos")]
        Wake::Ulock { .. } => "__ulock_wait2",
        #[cfg(target_os = "linux")]
        Wake::Futex => "futex",
        #[cfg(not(target_os = "linux"))]
        Wake::Sleep => "sleep",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use super::*;
    use crate::SharedMemory;

    fn word(memory: &SharedMemory) -> &AtomicU32 {
        // SAFETY: the mapping is page-aligned, at least 4 bytes, zero-initialised (a valid
        // `AtomicU32`) and lives as long as `memory`; it is only ever used as this atomic.
        unsafe { &*(memory.as_ptr() as *const AtomicU32) }
    }

    #[test]
    fn a_waiter_wakes_when_woken_and_gives_up_after_its_timeout() {
        prepare();
        let memory = Arc::new(SharedMemory::create(64).unwrap());
        let started = Instant::now();
        wait(word(&memory), 0, Duration::from_millis(20));
        assert!(started.elapsed() >= Duration::from_millis(5), "it slept");
        let waker = {
            let memory = memory.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                word(&memory).store(1, Ordering::Release);
                wake(word(&memory));
            })
        };
        let started = Instant::now();
        while word(&memory).load(Ordering::Acquire) == 0 {
            wait(word(&memory), 0, Duration::from_secs(5));
        }
        assert!(started.elapsed() < Duration::from_secs(2));
        waker.join().unwrap();
        assert_ne!(wake_mechanism(), "sleep");
    }

    #[test]
    fn a_word_that_already_changed_is_not_waited_on() {
        let memory = SharedMemory::create(64).unwrap();
        word(&memory).store(3, Ordering::Release);
        let started = Instant::now();
        wait(word(&memory), 0, Duration::from_secs(5));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
