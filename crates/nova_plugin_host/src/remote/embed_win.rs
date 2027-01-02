//! An editor in the helper embedded in the host's window (Windows): a child window of the
//! host's, made by the helper, that the plugin's editor goes in.
//!
//! Windows lets a window have another process's as its parent; the two processes' input
//! is then handled together, so a plugin that stops answering also stalls the host's
//! window until the helper is ended (the host's hang timeout does that for a stuck
//! helper). A click in the editor gives it the keyboard, as a click in an editor in the
//! host's own process would.
//!
//! The container tells the host's window nothing as it is made and destroyed
//! (`WS_EX_NOPARENTNOTIFY`): that message would be sent to the host's thread while it
//! waits for the helper's answer, and neither would go on.

use std::num::NonZeroIsize;

use raw_window_handle::{RawWindowHandle, Win32WindowHandle};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GW_CHILD, GetWindow, IDC_ARROW, IsChild,
    IsWindow, LoadCursorW, MA_ACTIVATE, RegisterClassW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SetWindowPos, WM_MOUSEACTIVATE, WM_SETFOCUS, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN,
    WS_CLIPSIBLINGS, WS_EX_NOPARENTNOTIFY, WS_VISIBLE,
};

use crate::HostError;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// The container's window class, registered once per process.
fn class() -> Result<Vec<u16>, HostError> {
    static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let name = wide("NovaEmbeddedEditor");
    let registered = *REGISTERED.get_or_init(|| {
        // SAFETY: the class name outlives the call; the procedure is this module's; the
        // module is the helper's executable.
        unsafe {
            let class = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(procedure),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: GetModuleHandleW(std::ptr::null()),
                hIcon: std::ptr::null_mut(),
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: name.as_ptr(),
            };
            RegisterClassW(&class) != 0
        }
    });
    if registered {
        Ok(name)
    } else {
        Err(HostError::Remote(
            "couldn't register the embedded editor's window class".into(),
        ))
    }
}

/// The keyboard goes to the editor: a click in it that lands where the focus isn't gives
/// the focus to the container, which hands it to the editor's window.
unsafe extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => {
            // SAFETY: this window; `GetFocus` takes nothing.
            unsafe {
                let focus = GetFocus();
                if focus != window && IsChild(window, focus) == 0 {
                    SetFocus(window);
                }
            }
            MA_ACTIVATE as LRESULT
        }
        WM_SETFOCUS => {
            // SAFETY: this window and its first child (the editor's), if any.
            unsafe {
                let editor = GetWindow(window, GW_CHILD);
                if !editor.is_null() {
                    SetFocus(editor);
                }
            }
            0
        }
        // SAFETY: the default procedure for the rest.
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

/// The helper's child window in the host's window, holding the editor. Destroyed when
/// dropped (the editor in it is closed first).
#[derive(Debug)]
pub(super) struct Container {
    window: HWND,
    handle: NonZeroIsize,
}

impl Container {
    /// A container in the host's window `parent`, at its top-left corner, `width` ×
    /// `height` (0 × 0 until the editor's size is known).
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] when `parent` isn't a window;
    /// [`HostError::Remote`] when the container can't be made.
    pub(super) fn new(parent: u64) -> Result<Self, HostError> {
        let parent = parent as usize as HWND;
        // SAFETY: a handle the host passed, checked before use.
        if parent.is_null() || unsafe { IsWindow(parent) } == 0 {
            return Err(HostError::InvalidArgument(
                "the host's window for the editor isn't a window".into(),
            ));
        }
        let class = class()?;
        // SAFETY: a registered class; the parent is a window (checked above).
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                class.as_ptr(),
                std::ptr::null(),
                WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                0,
                0,
                0,
                0,
                parent,
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        let handle = NonZeroIsize::new(window as isize).ok_or_else(|| {
            HostError::Remote(format!(
                "couldn't make the editor's window in the host's: {}",
                std::io::Error::last_os_error()
            ))
        })?;
        Ok(Self { window, handle })
    }

    /// The container, as the parent an editor takes.
    pub(super) fn parent(&self) -> RawWindowHandle {
        RawWindowHandle::Win32(Win32WindowHandle::new(self.handle))
    }

    /// Sizes the container to the editor's size (physical pixels).
    pub(super) fn resize(&self, width: u32, height: u32) {
        // SAFETY: this window.
        unsafe {
            SetWindowPos(
                self.window,
                std::ptr::null_mut(),
                0,
                0,
                width.min(i32::MAX as u32) as i32,
                height.min(i32::MAX as u32) as i32,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: this window, destroyed once.
        unsafe { DestroyWindow(self.window) };
    }
}
