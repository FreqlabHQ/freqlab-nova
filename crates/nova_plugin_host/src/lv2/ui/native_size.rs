//! The size of the view an embedded UI made, for a UI that never asks the host for one
//! (`ui:resize`): its widget is the platform's view (an `NSView*`, an `HWND`), whose size
//! the platform gives; on X11, the window it made in the host's (asked of the host's
//! window, which is known to exist: asking about a window that doesn't ends a process in
//! Xlib's default error handler).

use std::ffi::c_void;

/// The size of the view the UI made as `widget` in `parent`, in the platform's units
/// (points on macOS, pixels elsewhere).
pub(super) fn of(widget: *mut c_void, parent: *mut c_void) -> Option<(u32, u32)> {
    let (width, height) = platform(widget, parent)?;
    (width > 0 && height > 0).then_some((width, height))
}

#[cfg(target_os = "macos")]
fn platform(widget: *mut c_void, _parent: *mut c_void) -> Option<(u32, u32)> {
    use objc2_app_kit::NSView;
    // SAFETY: a Cocoa UI's widget is its `NSView`, alive while the UI is.
    let view = unsafe { widget.cast::<NSView>().as_ref() }?;
    let size = view.frame().size;
    Some((size.width.round() as u32, size.height.round() as u32))
}

#[cfg(windows)]
fn platform(widget: *mut c_void, _parent: *mut c_void) -> Option<(u32, u32)> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    if widget.is_null() {
        return None;
    }
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: a Windows UI's widget is its `HWND`; an invalid one fails the call.
    let ok = unsafe { GetClientRect(widget, &mut rect) };
    (ok != 0).then(|| {
        (
            (rect.right - rect.left).max(0) as u32,
            (rect.bottom - rect.top).max(0) as u32,
        )
    })
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform(_widget: *mut c_void, parent: *mut c_void) -> Option<(u32, u32)> {
    use x11_dl::xlib::{Window, Xlib};
    let xlib = Xlib::open().ok()?;
    let parent = parent as usize as Window;
    // SAFETY: Xlib's own connection, closed below; the parent is the host's window, and
    // the window asked about one the server just listed in it.
    unsafe {
        let display = (xlib.XOpenDisplay)(std::ptr::null());
        if display.is_null() {
            return None;
        }
        let (mut root, mut above) = (0, 0);
        let mut children: *mut Window = std::ptr::null_mut();
        let mut count = 0;
        let listed = (xlib.XQueryTree)(
            display,
            parent,
            &mut root,
            &mut above,
            &mut children,
            &mut count,
        );
        let child = (listed != 0 && !children.is_null() && count > 0).then(|| *children);
        if !children.is_null() {
            (xlib.XFree)(children.cast());
        }
        let size = child.and_then(|child| {
            let (mut x, mut y) = (0, 0);
            let (mut width, mut height, mut border, mut depth) = (0, 0, 0, 0);
            let ok = (xlib.XGetGeometry)(
                display,
                child,
                &mut root,
                &mut x,
                &mut y,
                &mut width,
                &mut height,
                &mut border,
                &mut depth,
            );
            (ok != 0).then_some((width, height))
        });
        (xlib.XCloseDisplay)(display);
        size
    }
}
