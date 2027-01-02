//! The rack's native views on Windows: two child windows of the host's window, the strip's
//! (which the WebView fills) and, below it, the one the hosted editor embeds in. Sizes and
//! positions are the host's units, the window's pixels; screen positions for a floating
//! editor are physical pixels, as the helper's windows are placed in.

use std::num::NonZeroIsize;

use nova_plugin_api::HostWindow;
use raw_window_handle::{RawWindowHandle, Win32WindowHandle};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GA_ROOT, GetAncestor, GetWindowRect, IsWindow, MoveWindow,
    SW_HIDE, SW_SHOW, ShowWindow, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_VISIBLE,
};

use super::gui::CHROME;
use crate::sizing::{self, Size};

/// `SS_BLACKRECT` (WinUser.h): a static control filled with the frame colour, dark like the
/// strip, behind a hosted editor smaller than the area. windows-sys keeps static styles
/// behind another feature.
const SS_BLACKRECT: u32 = 0x4;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// A child of `parent`: a system static control, which draws its fill and nothing else.
fn child(parent: HWND) -> Option<HWND> {
    let class = wide("STATIC");
    let style = WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | SS_BLACKRECT;
    // SAFETY: `parent` is the host's live window for this editor; the class name is
    // NUL-terminated and outlives the call; STATIC is a system class.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            style,
            0,
            0,
            10,
            10,
            parent,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    (!hwnd.is_null()).then_some(hwnd)
}

/// The native views, in the host's window.
pub(super) struct Views {
    parent: HWND,
    chrome: HWND,
    holder: HWND,
    /// `holder`, as a handle the hosted editor takes.
    holder_id: NonZeroIsize,
}

impl Views {
    /// The views, in the host's `HWND`; `None` for another kind of parent or when the
    /// windows can't be made.
    pub(super) fn new(parent: HostWindow) -> Option<Self> {
        let HostWindow::Win32 { hwnd } = parent else {
            return None;
        };
        let parent = hwnd.get() as HWND;
        // Made first, so the strip's window, made after, is above it: an open drawer covers
        // the hosted editor.
        let holder = child(parent)?;
        let Some(chrome) = child(parent) else {
            // SAFETY: the window just made.
            unsafe { DestroyWindow(holder) };
            return None;
        };
        let holder_id = NonZeroIsize::new(holder as isize)?;
        Some(Self {
            parent,
            chrome,
            holder,
            holder_id,
        })
    }

    /// The strip's window, which the WebView fills.
    pub(super) fn strip(&self) -> Option<HostWindow> {
        HostWindow::win32(self.chrome)
    }

    /// The window the hosted editor embeds in.
    pub(super) fn holder_handle(&self) -> RawWindowHandle {
        RawWindowHandle::Win32(Win32WindowHandle::new(self.holder_id))
    }

    /// Lays the windows out for a window of `window`'s size: the strip on top (the whole
    /// window while `full`), the hosted editor placed in the area below it. An editor
    /// bigger than the area is cut at its edges.
    pub(super) fn layout(&self, window: Size, full: bool, child: Option<Size>) {
        let strip = if full {
            window.height
        } else {
            CHROME.height.min(window.height)
        };
        let area = sizing::area_in(window, CHROME);
        let shown = child.filter(|_| !full);
        let child = child.unwrap_or_default();
        let placement = sizing::place(area, child);
        // SAFETY: the windows `new` made, children of the host's live window.
        unsafe {
            MoveWindow(self.chrome, 0, 0, window.width as i32, strip as i32, 1);
            MoveWindow(
                self.holder,
                placement.x as i32,
                (CHROME.height.min(window.height) + placement.y) as i32,
                child.width as i32,
                child.height as i32,
                1,
            );
            ShowWindow(self.holder, if shown.is_some() { SW_SHOW } else { SW_HIDE });
        }
    }

    /// The area's top-left corner in physical screen pixels (y down).
    pub(super) fn area_top_left(&self) -> Option<(f64, f64)> {
        // The area starts where the strip (a borderless child at the window's top) ends; its
        // rectangle on screen is measured in this thread's units, physical here.
        physical(|| {
            let mut strip = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            // SAFETY: the strip's window and a rectangle on the stack.
            let ok = unsafe { GetWindowRect(self.chrome, &mut strip) } != 0;
            ok.then(|| (f64::from(strip.left), f64::from(strip.bottom)))
        })
    }

    /// Where a window of `size` goes beside the rack's top-level window (its top-left
    /// corner, as [`area_top_left`](Self::area_top_left) gives it): right of it, else left
    /// of it, else a step in from its corner, on its monitor's work area.
    pub(super) fn beside(&self, size: Size) -> Option<(f64, f64)> {
        const GAP: i32 = 8;
        const STEP: i32 = 40;
        // SAFETY: the host's window; the rectangles are on the stack.
        let (rack, work) = physical(|| unsafe {
            let top = GetAncestor(self.parent, GA_ROOT);
            let mut rack: RECT = std::mem::zeroed();
            if GetWindowRect(top, &mut rack) == 0 {
                return None;
            }
            Some((rack, work_area(top)?))
        })?;
        let width = size.width as i32;
        let right = rack.right + GAP;
        let left = rack.left - GAP - width;
        let (x, y) = if right + width <= work.right {
            (right, rack.top)
        } else if left >= work.left {
            (left, rack.top)
        } else {
            (rack.left + STEP, rack.top + STEP)
        };
        Some((f64::from(x), f64::from(y)))
    }

    /// The work area (the screen without the taskbar) of the monitor the rack's window is
    /// on, or the primary one before it is on any.
    pub(super) fn screen(views: Option<&Self>) -> Option<Size> {
        let window = views.map_or(std::ptr::null_mut(), |views| views.parent);
        // SAFETY: a window handle or null, which MonitorFromWindow takes.
        let work = unsafe { work_area(window) }?;
        Some(Size::new(
            (work.right - work.left).max(0) as u32,
            (work.bottom - work.top).max(0) as u32,
        ))
    }

    /// The scale of the display the rack's window is on, as the host's window sees it: 1
    /// in a host the system scales as a bitmap (not DPI aware).
    pub(super) fn scale(&self) -> Option<f64> {
        // SAFETY: the host's window; 0 when it is gone.
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        (dpi > 0).then(|| f64::from(dpi) / 96.0)
    }

    /// Destroys the windows (the host may have destroyed them with its own already).
    pub(super) fn remove(&self) {
        for window in [self.chrome, self.holder] {
            // SAFETY: a window `new` made, destroyed only if it still exists.
            unsafe {
                if IsWindow(window) != 0 {
                    DestroyWindow(window);
                }
            }
        }
    }
}

/// `measure` with this thread per-monitor DPI aware: what it measures on screen is in
/// physical pixels whatever the host's own awareness (which is put back after).
fn physical<T>(measure: impl FnOnce() -> T) -> T {
    // SAFETY: one of the system's awareness contexts, then the thread's own back.
    unsafe {
        let before = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let measured = measure();
        if !before.is_null() {
            SetThreadDpiAwarenessContext(before);
        }
        measured
    }
}

/// `window`'s monitor's work area.
///
/// # Safety
///
/// `window` is a window handle or null.
unsafe fn work_area(window: HWND) -> Option<RECT> {
    // SAFETY: as the caller promises; the info is on the stack with its size set.
    unsafe {
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        (GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcWork)
    }
}
