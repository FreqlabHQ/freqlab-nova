use std::ffi::c_void;
use std::num::{NonZeroIsize, NonZeroU32};
use std::ptr::NonNull;

use nova_plugin_api::{HostWindow, PluginError, PluginResult};
use raw_window_handle::{
    AppKitDisplayHandle, AppKitWindowHandle, DisplayHandle, HandleError, HasDisplayHandle,
    HasWindowHandle, RawDisplayHandle, RawWindowHandle, UiKitDisplayHandle, UiKitWindowHandle,
    Win32WindowHandle, WindowHandle, WindowsDisplayHandle, XcbDisplayHandle, XcbWindowHandle,
};

/// The host's parent view as a `raw-window-handle` 0.6 handle: an `NSView` (AppKit), a
/// `UIView` (UIKit, iOS), an `HWND` (Win32) or an X11 window (Xcb). Toolkits that take a
/// raw handle (softbuffer, wgpu, baseview, glutin) accept it directly.
///
/// The handle is valid until the editor is closed: the host owns the view.
#[derive(Debug)]
pub struct ParentWindowHandle {
    raw: RawWindowHandle,
}

impl TryFrom<HostWindow> for ParentWindowHandle {
    type Error = PluginError;

    fn try_from(window: HostWindow) -> Result<Self, Self::Error> {
        StoredParentWindow::from_host_window(window).to_parent_window_handle()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoredParentWindow {
    Cocoa { ns_view: usize },
    Win32 { hwnd: isize },
    X11 { window: u64 },
}

impl StoredParentWindow {
    pub(crate) fn from_host_window(window: HostWindow) -> Self {
        match window {
            HostWindow::Cocoa { ns_view } => Self::Cocoa {
                ns_view: ns_view.get(),
            },
            HostWindow::Win32 { hwnd } => Self::Win32 { hwnd: hwnd.get() },
            HostWindow::X11 { window } => Self::X11 {
                window: window.get(),
            },
        }
    }

    #[cfg(windows)]
    pub(crate) fn win32_hwnd(self) -> Option<*mut c_void> {
        match self {
            Self::Win32 { hwnd } => Some(hwnd as *mut c_void),
            _ => None,
        }
    }

    pub(crate) fn to_parent_window_handle(self) -> PluginResult<ParentWindowHandle> {
        match self {
            Self::Cocoa { ns_view } => {
                let view = NonNull::new(ns_view as *mut c_void).ok_or(PluginError::InvalidState)?;
                // On iOS the Cocoa view is a `UIView` (an AUv3's view controller's).
                let raw = if cfg!(target_os = "ios") {
                    RawWindowHandle::UiKit(UiKitWindowHandle::new(view))
                } else {
                    RawWindowHandle::AppKit(AppKitWindowHandle::new(view))
                };
                Ok(ParentWindowHandle { raw })
            }
            Self::Win32 { hwnd } => {
                let hwnd = NonZeroIsize::new(hwnd).ok_or(PluginError::InvalidState)?;
                Ok(ParentWindowHandle {
                    raw: RawWindowHandle::Win32(Win32WindowHandle::new(hwnd)),
                })
            }
            Self::X11 { window } => {
                let window = u32::try_from(window)
                    .ok()
                    .and_then(NonZeroU32::new)
                    .ok_or(PluginError::InvalidState)?;
                Ok(ParentWindowHandle {
                    raw: RawWindowHandle::Xcb(XcbWindowHandle::new(window)),
                })
            }
        }
    }
}

impl HasWindowHandle for ParentWindowHandle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // SAFETY: the handle is the one the host passed to `set_parent`, and the host keeps
        // its parent view alive until its call that closes the editor returns. On the GUI
        // thread that call drops the editor, and this handle with it, before it returns
        // (`GuiRuntimeHandle::destroy`, which also says what a re-entrant or off-thread
        // close gets).
        Ok(unsafe { WindowHandle::borrow_raw(self.raw) })
    }
}

impl HasDisplayHandle for ParentWindowHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = match self.raw {
            RawWindowHandle::AppKit(_) => RawDisplayHandle::AppKit(AppKitDisplayHandle::new()),
            RawWindowHandle::UiKit(_) => RawDisplayHandle::UiKit(UiKitDisplayHandle::new()),
            RawWindowHandle::Win32(_) => RawDisplayHandle::Windows(WindowsDisplayHandle::new()),
            // The host's X connection isn't given to the plugin: a toolkit opens its own.
            RawWindowHandle::Xcb(_) => RawDisplayHandle::Xcb(XcbDisplayHandle::new(None, 0)),
            _ => return Err(HandleError::NotSupported),
        };
        // SAFETY: none of these display handles point at anything (AppKit, UIKit and
        // Windows carry no data; the Xcb one has no connection).
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }
}
