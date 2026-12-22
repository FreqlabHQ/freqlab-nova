//! The scale of the window the host parents the editor in, for
//! [`scale_from_parent_window`](super::scale_from_parent_window).

use crate::window::StoredParentWindow;

/// The parent window's scale (its DPI over 96), when the platform can say. Only Windows
/// needs it: the hosts the quirk names report wrong scales there alone.
#[cfg(not(windows))]
pub(crate) fn of(_parent: StoredParentWindow) -> Option<f64> {
    None
}

#[cfg(windows)]
pub(crate) fn of(parent: StoredParentWindow) -> Option<f64> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    /// What Windows calls 100 %.
    const BASE_DPI: f64 = 96.0;

    let hwnd = parent.win32_hwnd()? as HWND;
    if hwnd.is_null() {
        return None;
    }
    if let Some(get_dpi_for_window) = windows::get_dpi_for_window() {
        // SAFETY: the function takes any window handle value and answers 0 for one that
        // is not a window; `hwnd` is the handle the host gave as the editor's parent.
        let dpi = unsafe { get_dpi_for_window(hwnd) };
        if dpi > 0 {
            return Some(f64::from(dpi) / BASE_DPI);
        }
    }

    // SAFETY: as above, any handle value is accepted; an invalid one yields the nearest
    // monitor to nothing, or null.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return None;
    }
    let (mut dpi_x, mut dpi_y) = (0_u32, 0_u32);
    // SAFETY: `monitor` is the non-null handle just returned, and both out pointers are
    // live `u32`s for the call.
    let result = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    (result == 0 && dpi_x > 0).then(|| f64::from(dpi_x) / BASE_DPI)
}

#[cfg(windows)]
mod windows {
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExA,
    };

    pub(super) type GetDpiForWindow = unsafe extern "system" fn(HWND) -> u32;

    /// `GetDpiForWindow`, found at run time. The function arrived in Windows 10 1607, and
    /// Nova's floor is Windows 10 from its first release (the Rust toolchain's), where a
    /// plugin that imports it directly fails to load at all. `GetDpiForMonitor` (Windows
    /// 8.1) is imported directly. Replace this with a direct import once the floor is
    /// 1607 or later.
    pub(super) fn get_dpi_for_window() -> Option<GetDpiForWindow> {
        static FOUND: OnceLock<Option<GetDpiForWindow>> = OnceLock::new();
        *FOUND.get_or_init(|| {
            // SAFETY: the name is NUL-terminated; with a null file handle and
            // `LOAD_LIBRARY_SEARCH_SYSTEM32` the loader looks in the system directory
            // only, so no DLL planted beside the host is loaded. user32 is already mapped
            // in any process that has a window; this adds a reference that is never
            // released, which keeps the function pointer valid for the process's life.
            let user32 = unsafe {
                LoadLibraryExA(
                    c"user32.dll".as_ptr().cast(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            if user32.is_null() {
                return None;
            }
            // SAFETY: `user32` is the live module handle from above and the name is
            // NUL-terminated.
            let found = unsafe { GetProcAddress(user32, c"GetDpiForWindow".as_ptr().cast()) }?;
            // SAFETY: `found` is user32's `GetDpiForWindow`, whose documented signature is
            // `UINT GetDpiForWindow(HWND)` in the system ABI; function pointers of
            // different signatures have the same size and representation.
            Some(unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, GetDpiForWindow>(found)
            })
        })
    }
}
