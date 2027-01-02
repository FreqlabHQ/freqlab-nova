//! The container on Windows: a plain child window of the host's, of a class whose window
//! procedure is the system's own (so no code of this library runs for it). Sizes are
//! physical pixels.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::OnceLock;

use nova_plugin_api::{GuiSize, HostWindow};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, RegisterClassW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, SetWindowPos, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
    WS_VISIBLE,
};

/// The class's name, NUL-terminated UTF-16.
fn class_name() -> &'static [u16] {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    NAME.get_or_init(|| "NovaLv2Editor\0".encode_utf16().collect())
}

/// Registers the class once; a class already registered (another Nova plugin in the
/// process) is the same.
fn register() {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        let class = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(DefWindowProcW),
            cbClsExtra: 0,
            cbWndExtra: 0,
            // SAFETY: the process's own module.
            hInstance: unsafe { GetModuleHandleW(std::ptr::null()) },
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name().as_ptr(),
        };
        // SAFETY: a whole class description with a static name.
        unsafe { RegisterClassW(&class) };
    });
}

pub(crate) struct Container {
    window: HWND,
    /// The size this side last gave the window.
    size: Cell<GuiSize>,
}

impl Container {
    /// A shown child window of the host's `parent` (an `HWND`) of `size`.
    pub(crate) fn new(parent: *mut c_void, size: GuiSize) -> Option<Self> {
        register();
        // SAFETY: the host's `ui:parent` on Windows is an `HWND`; the class is registered.
        let window = unsafe {
            CreateWindowExW(
                0,
                class_name().as_ptr(),
                std::ptr::null(),
                WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                0,
                0,
                size.width.max(1) as i32,
                size.height.max(1) as i32,
                parent as HWND,
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        if window.is_null() {
            log::warn!("lv2: the host's window refused the editor's window in it");
            return None;
        }
        Some(Self {
            window,
            size: Cell::new(size),
        })
    }

    /// The window the editor goes in.
    pub(crate) fn window(&self) -> Option<HostWindow> {
        HostWindow::win32(self.widget())
    }

    /// The window as the bridge names it: its handle.
    pub(crate) fn raw(&self) -> u64 {
        self.window as usize as u64
    }

    /// What the UI hands the host as its widget: the `HWND`.
    pub(crate) fn widget(&self) -> *mut c_void {
        self.window.cast()
    }

    /// Gives the window `size`.
    pub(crate) fn resize(&self, size: GuiSize) {
        self.size.set(size);
        // SAFETY: this container's window.
        unsafe {
            SetWindowPos(
                self.window,
                std::ptr::null_mut(),
                0,
                0,
                size.width.max(1) as i32,
                size.height.max(1) as i32,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// A size the host gave the window since the last look.
    pub(crate) fn host_size(&self) -> Option<GuiSize> {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: this container's window and a rectangle to fill.
        if unsafe { GetClientRect(self.window, &mut rect) } == 0 {
            return None;
        }
        let size = GuiSize {
            width: (rect.right - rect.left).max(1) as u32,
            height: (rect.bottom - rect.top).max(1) as u32,
        };
        (size != self.size.get()).then(|| {
            self.size.set(size);
            size
        })
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: this container's window, destroyed once (with the editor's inside it,
        // which has already closed).
        unsafe { DestroyWindow(self.window) };
    }
}
