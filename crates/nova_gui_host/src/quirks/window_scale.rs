//! The scale the system gives the editor's window, for [`editor_scale`](super::editor_scale):
//! on Windows the parent window's DPI and its monitor's, on Linux (X11) the desktop's
//! scale, the same for every window. macOS sizes in points, so it has none.

use crate::window::StoredParentWindow;

/// What the system says about the editor window's scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct WindowScale {
    /// What the system draws the window at.
    pub(crate) window: f64,
    /// The scale of the monitor the window is on. Above `window` when the system stretches
    /// the window's pixels itself (a DPI-unaware window on Windows).
    pub(crate) monitor: f64,
}

impl WindowScale {
    /// The same scale for the window and its monitor.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn uniform(scale: f64) -> Self {
        Self {
            window: scale,
            monitor: scale,
        }
    }

    /// Whether the system stretches the window's pixels to its monitor's scale.
    pub(crate) fn is_stretched(self) -> bool {
        self.monitor - self.window > SCALE_EPSILON
    }
}

/// Scales closer than this are the same (DPI steps are 1/96 apart).
pub(crate) const SCALE_EPSILON: f64 = 0.001;

/// Whether an open window's scale can change, when it moves to another monitor, so the
/// controller keeps looking. X11 has one scale for the whole desktop.
pub(crate) const FOLLOWS_MONITOR_MOVES: bool = cfg!(windows);

/// Reads the system's scale for an editor in `parent` (`None` before the host has given
/// one). `None` where the platform can't say.
pub(crate) type Reader = dyn Fn(Option<StoredParentWindow>) -> Option<WindowScale> + Send + Sync;

/// The platform's [`Reader`].
pub(crate) fn of(parent: Option<StoredParentWindow>) -> Option<WindowScale> {
    platform::of(parent)
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    use super::{StoredParentWindow, WindowScale};

    pub(super) fn of(_parent: Option<StoredParentWindow>) -> Option<WindowScale> {
        None
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::sync::OnceLock;

    use super::{StoredParentWindow, WindowScale, desktop_scale};

    /// The desktop's scale, read once: X11 has no per-window scale, and the desktop's
    /// changes only with a new session.
    pub(super) fn of(_parent: Option<StoredParentWindow>) -> Option<WindowScale> {
        static DESKTOP: OnceLock<Option<f64>> = OnceLock::new();
        DESKTOP
            .get_or_init(|| {
                let scale =
                    desktop_scale(xft_resources().as_deref(), |name| std::env::var(name).ok());
                log::debug!("window scale: the desktop's is {scale:?}");
                scale
            })
            .map(WindowScale::uniform)
    }

    /// The X server's resource database (`xrdb -query`), where desktops put `Xft.dpi`.
    fn xft_resources() -> Option<String> {
        use x11_dl::xlib::Xlib;

        let xlib = Xlib::open().ok()?;
        // SAFETY: a null name opens `$DISPLAY`; the connection is closed below and nothing
        // else sees it. The resource string belongs to the connection and is copied out
        // before it closes.
        unsafe {
            let display = (xlib.XOpenDisplay)(std::ptr::null());
            if display.is_null() {
                return None;
            }
            let resources = (xlib.XResourceManagerString)(display);
            let copied = (!resources.is_null()).then(|| {
                std::ffi::CStr::from_ptr(resources)
                    .to_string_lossy()
                    .into_owned()
            });
            (xlib.XCloseDisplay)(display);
            copied
        }
    }
}

/// The desktop's scale on Linux: `Xft.dpi` over 96 from the X resources, then the
/// toolkits' variables the host was started with (`GDK_SCALE`, `QT_SCALE_FACTOR`).
/// `None` when none says, or says 100 % or less.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn desktop_scale(
    resources: Option<&str>,
    variable: impl Fn(&str) -> Option<String>,
) -> Option<f64> {
    let from_resources = resources.and_then(xft_dpi).map(|dpi| dpi / BASE_DPI);
    let from_variables = || {
        ["GDK_SCALE", "QT_SCALE_FACTOR"]
            .into_iter()
            .find_map(|name| variable(name)?.trim().parse::<f64>().ok())
    };
    from_resources
        .or_else(from_variables)
        .filter(|scale| scale.is_finite() && *scale > 1.0 + SCALE_EPSILON && *scale <= 8.0)
}

/// What Windows and X11 call 100 %.
#[cfg(any(windows, target_os = "linux", test))]
const BASE_DPI: f64 = 96.0;

/// `Xft.dpi` from an X resource database string (`name:\tvalue` lines).
#[cfg(any(target_os = "linux", test))]
fn xft_dpi(resources: &str) -> Option<f64> {
    resources.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        (name.trim() == "Xft.dpi")
            .then(|| value.trim().parse::<f64>().ok())
            .flatten()
            .filter(|dpi| *dpi > 0.0)
    })
}

#[cfg(windows)]
mod platform {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    use super::{BASE_DPI, StoredParentWindow, WindowScale};

    /// The parent window's DPI and its monitor's; nothing before the host gives a parent.
    pub(super) fn of(parent: Option<StoredParentWindow>) -> Option<WindowScale> {
        let hwnd = parent?.win32_hwnd()? as HWND;
        if hwnd.is_null() {
            return None;
        }
        let monitor = monitor_dpi(hwnd);
        let window = window_dpi(hwnd).or(monitor)?;
        Some(WindowScale {
            window: window / BASE_DPI,
            monitor: monitor.unwrap_or(window) / BASE_DPI,
        })
    }

    /// `GetDpiForWindow`: 96 for a window Windows stretches (DPI-unaware), whatever its
    /// monitor's.
    fn window_dpi(hwnd: HWND) -> Option<f64> {
        let get_dpi_for_window = windows::get_dpi_for_window()?;
        // SAFETY: the function takes any window handle value and answers 0 for one that
        // is not a window; `hwnd` is the handle the host gave as the editor's parent.
        let dpi = unsafe { get_dpi_for_window(hwnd) };
        (dpi > 0).then(|| f64::from(dpi))
    }

    fn monitor_dpi(hwnd: HWND) -> Option<f64> {
        // SAFETY: as above, any handle value is accepted; an invalid one yields the
        // nearest monitor to nothing, or null.
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if monitor.is_null() {
            return None;
        }
        let (mut dpi_x, mut dpi_y) = (0_u32, 0_u32);
        // SAFETY: `monitor` is the non-null handle just returned, and both out pointers
        // are live `u32`s for the call.
        let result =
            unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        (result == 0 && dpi_x > 0).then(|| f64::from(dpi_x))
    }

    mod windows {
        use std::sync::OnceLock;

        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExA,
        };

        pub(super) type GetDpiForWindow = unsafe extern "system" fn(HWND) -> u32;

        /// `GetDpiForWindow`, found at run time. The function arrived in Windows 10 1607,
        /// and Nova's floor is Windows 10 from its first release (the Rust toolchain's),
        /// where a plugin that imports it directly fails to load at all.
        /// `GetDpiForMonitor` (Windows 8.1) is imported directly. Replace this with a
        /// direct import once the floor is 1607 or later.
        pub(super) fn get_dpi_for_window() -> Option<GetDpiForWindow> {
            static FOUND: OnceLock<Option<GetDpiForWindow>> = OnceLock::new();
            *FOUND.get_or_init(|| {
                // SAFETY: the name is NUL-terminated; with a null file handle and
                // `LOAD_LIBRARY_SEARCH_SYSTEM32` the loader looks in the system directory
                // only, so no DLL planted beside the host is loaded. user32 is already
                // mapped in any process that has a window; this adds a reference that is
                // never released, which keeps the function pointer valid for the
                // process's life.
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
                // SAFETY: `found` is user32's `GetDpiForWindow`, whose documented
                // signature is `UINT GetDpiForWindow(HWND)` in the system ABI; function
                // pointers of different signatures have the same size and representation.
                Some(unsafe {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, GetDpiForWindow>(
                        found,
                    )
                })
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_variables(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn the_desktop_scale_comes_from_xft_dpi_first() {
        let resources = "Xcursor.size:\t24\nXft.dpi:\t192\nXft.antialias:\t1\n";
        assert_eq!(desktop_scale(Some(resources), no_variables), Some(2.0));
        assert_eq!(
            desktop_scale(Some("Xft.dpi: 144"), |_| Some("3".into())),
            Some(1.5),
            "the resource wins over the variables"
        );
    }

    #[test]
    fn without_xft_dpi_the_toolkit_variables_say() {
        let gdk = |name: &str| (name == "GDK_SCALE").then(|| "2".to_string());
        let qt = |name: &str| (name == "QT_SCALE_FACTOR").then(|| "1.25".to_string());
        assert_eq!(desktop_scale(Some("Xcursor.size: 24"), gdk), Some(2.0));
        assert_eq!(desktop_scale(None, qt), Some(1.25));
    }

    #[test]
    fn a_desktop_at_100_percent_or_nonsense_has_no_scale() {
        assert_eq!(desktop_scale(Some("Xft.dpi:\t96"), no_variables), None);
        assert_eq!(desktop_scale(Some("Xft.dpi:\tlots"), no_variables), None);
        assert_eq!(desktop_scale(None, |_| Some("0".into())), None);
        assert_eq!(desktop_scale(None, no_variables), None);
    }

    #[test]
    fn a_stretched_window_is_drawn_below_its_monitors_scale() {
        assert!(!WindowScale::uniform(1.5).is_stretched());
        assert!(
            WindowScale {
                window: 1.0,
                monitor: 1.5
            }
            .is_stretched()
        );
    }
}
