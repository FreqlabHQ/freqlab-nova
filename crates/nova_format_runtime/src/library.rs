//! Keeping the plugin's library loaded until the process ends, for a thread of its own that
//! may still be running when a host unloads it (code that runs after an unload crashes the
//! host).

use std::sync::OnceLock;

/// Keeps the library this code is linked into (the plugin's) loaded until the process
/// ends. Calls after the first do nothing. Returns false when the system refused, which it
/// logs.
pub fn keep_library_loaded() -> bool {
    static PINNED: OnceLock<bool> = OnceLock::new();
    *PINNED.get_or_init(|| {
        let pinned = pin_this_library();
        if !pinned {
            log::warn!(
                "couldn't keep the plugin's library loaded: a host unloading it while a thread runs could crash"
            );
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
        // Code linked into the program itself (a test, the standalone app) is never
        // unloaded; Linux's loader won't open the program by its path to say so.
        #[cfg(target_os = "linux")]
        if is_the_program(info.dli_fbase) {
            return true;
        }
        let handle = libc::dlopen(
            info.dli_fname,
            libc::RTLD_LAZY | libc::RTLD_NOLOAD | libc::RTLD_NODELETE,
        );
        !handle.is_null()
    }
}

/// Whether the object loaded at `base` is the program itself: the one its program headers
/// (`AT_PHDR`) are in.
#[cfg(target_os = "linux")]
fn is_the_program(base: *mut libc::c_void) -> bool {
    // SAFETY: `getauxval` only reads the auxiliary vector; `dladdr` fills `program` for an
    // address the loader mapped (the program's headers), or answers 0.
    unsafe {
        let headers = libc::getauxval(libc::AT_PHDR) as *const libc::c_void;
        let mut program: libc::Dl_info = std::mem::zeroed();
        !headers.is_null()
            && libc::dladdr(headers, &mut program) != 0
            && !base.is_null()
            && program.dli_fbase == base
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn pin_this_library() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeping_the_library_loaded_answers_the_same_each_time() {
        let first = keep_library_loaded();
        assert_eq!(keep_library_loaded(), first);
        // In a test the code is in the test executable, which is never unloaded.
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        assert!(first);
    }
}
