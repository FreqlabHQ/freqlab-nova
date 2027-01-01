//! A floating window of the host's own to show a plugin's editor in (Windows).
//!
//! The out-of-process helper puts every editor in one. Windows allows another process's
//! window as a parent or owner, but either ties the two processes' input together (a hung
//! plugin would freeze the host's window), so the editor gets a top-level window of its
//! own, kept above the host's windows as DAWs keep their plugin windows (and behind
//! another application's brought to the front), and the host places it.
//! Positions are physical screen pixels: the helper is per-monitor DPI aware.

use std::cell::Cell;
use std::num::NonZeroIsize;

use raw_window_handle::{RawWindowHandle, Win32WindowHandle};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GWLP_USERDATA, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, IsWindowVisible, LoadCursorW, MSG, PM_REMOVE,
    PeekMessageW, RegisterClassW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, WM_CLOSE, WNDCLASSW, WS_CAPTION, WS_CLIPCHILDREN, WS_MINIMIZEBOX,
    WS_OVERLAPPED, WS_SYSMENU,
};

use crate::HostError;

/// Set in the environment, editor windows stay offscreen (for tests).
pub const OFFSCREEN_ENV: &str = "NOVA_REMOTE_EDITOR_OFFSCREEN";

const STYLE: u32 = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
const EX_STYLE: u32 = 0;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// The window class, registered once per process (the helper is a process of its own).
fn class() -> Result<Vec<u16>, HostError> {
    static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let name = wide("NovaEditorWindow");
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
            "couldn't register the editor's window class".into(),
        ))
    }
}

/// Closing the window hides it and marks it closed (the host then closes the editor); the
/// window itself is destroyed by [`EditorWindow::close`].
unsafe extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_CLOSE {
        // SAFETY: the window's user data is its `Cell<bool>` (set in `new`) or null.
        unsafe {
            if let Some(closed) =
                (GetWindowLongPtrW(window, GWLP_USERDATA) as *const Cell<bool>).as_ref()
            {
                closed.set(true);
            }
            ShowWindow(window, SW_HIDE);
        }
        return 0;
    }
    // SAFETY: the default procedure for the rest.
    unsafe { DefWindowProcW(window, message, w, l) }
}

/// A titled, closable window whose client area takes a plugin editor.
#[derive(Debug)]
pub struct EditorWindow {
    window: HWND,
    /// `window`, as a handle an editor takes.
    handle: NonZeroIsize,
    /// Boxed so its address, the window's user data, stays put.
    closed: Box<Cell<bool>>,
    shown: Cell<bool>,
    /// Whether [`OFFSCREEN_ENV`] was set when the window was made.
    offscreen: bool,
    /// Asked to float ([`set_floating`](Self::set_floating)).
    floating: Cell<bool>,
    /// The process whose windows in front keep this one floating, besides this process.
    host: Cell<Option<u32>>,
    /// Floating now: topmost.
    above: Cell<bool>,
}

impl EditorWindow {
    /// A hidden window titled `title`, 400 × 300 until [`show`](Self::show) sizes it.
    ///
    /// # Errors
    ///
    /// [`HostError::Remote`] when the window can't be made.
    pub fn new(title: &str) -> Result<Self, HostError> {
        let class = class()?;
        let title = wide(title);
        // SAFETY: a registered class and a NUL-terminated title; a top-level window.
        let window = unsafe {
            CreateWindowExW(
                EX_STYLE,
                class.as_ptr(),
                title.as_ptr(),
                STYLE,
                200,
                200,
                400,
                300,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        if window.is_null() {
            return Err(HostError::Remote(format!(
                "couldn't make the editor's window: {}",
                std::io::Error::last_os_error()
            )));
        }
        let Some(handle) = NonZeroIsize::new(window as isize) else {
            return Err(HostError::Remote(
                "the editor's window has no handle".into(),
            ));
        };
        let closed = Box::new(Cell::new(false));
        // SAFETY: the window just made; the cell outlives it (destroyed in `close` or
        // `Drop` before the box goes).
        unsafe {
            SetWindowLongPtrW(
                window,
                GWLP_USERDATA,
                &*closed as *const Cell<bool> as isize,
            )
        };
        Ok(Self {
            window,
            handle,
            closed,
            shown: Cell::new(false),
            offscreen: std::env::var_os(OFFSCREEN_ENV).is_some(),
            floating: Cell::new(false),
            host: Cell::new(None),
            above: Cell::new(false),
        })
    }

    /// The client area, as the parent an editor embeds into.
    pub fn parent(&self) -> RawWindowHandle {
        RawWindowHandle::Win32(Win32WindowHandle::new(self.handle))
    }

    /// Sizes the window to the editor and shows it (offscreen under [`OFFSCREEN_ENV`]).
    pub fn show(&self, width: u32, height: u32) {
        self.resize(width, height);
        if self.offscreen {
            // Tests: far off any screen, never activated.
            // SAFETY: this window.
            unsafe {
                SetWindowPos(
                    self.window,
                    std::ptr::null_mut(),
                    -30_000,
                    -30_000,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
                ShowWindow(self.window, SW_SHOW);
            }
            return;
        }
        // SAFETY: this window.
        unsafe {
            ShowWindow(self.window, SW_SHOW);
            SetForegroundWindow(self.window);
        }
        self.shown.set(true);
    }

    /// Follows an editor that asked to be resized: the client area becomes its size.
    pub fn resize(&self, width: u32, height: u32) {
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        // SAFETY: a rectangle on the stack and this window's styles.
        unsafe {
            AdjustWindowRectEx(&mut frame, STYLE, 0, EX_STYLE);
            SetWindowPos(
                self.window,
                std::ptr::null_mut(),
                0,
                0,
                frame.right - frame.left,
                frame.bottom - frame.top,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Puts the window's top-left corner at `x`, `y` (screen pixels, y down) and brings it
    /// to the front when `focus`.
    pub fn place(&self, x: f64, y: f64, focus: bool) {
        if self.offscreen {
            return;
        }
        // SAFETY: this window.
        unsafe {
            SetWindowPos(
                self.window,
                std::ptr::null_mut(),
                x.round() as i32,
                y.round() as i32,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            // Allowed when the host let this process come forward (it asks before this).
            if focus {
                ShowWindow(self.window, SW_SHOW);
                SetForegroundWindow(self.window);
            }
        }
    }

    /// The window's top-left corner (screen pixels, y down), as [`place`](Self::place)
    /// takes it.
    pub fn top_left(&self) -> (f64, f64) {
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: this window and a rectangle on the stack.
        unsafe { GetWindowRect(self.window, &mut frame) };
        (f64::from(frame.left), f64::from(frame.top))
    }

    /// Keeps the window above ordinary windows, as DAWs float their plugin windows: while
    /// the [`float_with`](Self::float_with) process's window or this process's is in front,
    /// once one is given.
    pub fn set_floating(&self, floating: bool) {
        self.floating.set(floating);
        self.restack();
    }

    /// Floats only while `host`'s window or this process's is in front: an owned window
    /// of the host's would, but ownership across processes ties their input together.
    pub fn float_with(&self, host: u32) {
        self.host.set(Some(host));
        self.restack();
    }

    /// Follows the window in front (see [`float_with`](Self::float_with)); between requests.
    pub fn restack(&self) {
        // SAFETY: no arguments; null while the front window is changing, which is left be.
        let front = unsafe { GetForegroundWindow() };
        if front.is_null() {
            return;
        }
        let in_front = self.host.get().is_none_or(|host| {
            let mut process = 0;
            // SAFETY: a window handle (closed ones fail, leaving 0) and an out-value.
            unsafe { GetWindowThreadProcessId(front, &mut process) };
            // SAFETY: no arguments.
            process == host || process == unsafe { GetCurrentProcessId() }
        });
        let above = self.floating.get() && in_front;
        if above == self.above.get() {
            return;
        }
        self.above.set(above);
        // Leaving the top: behind the window now in front (it may not be topmost).
        let after = match (above, front == self.window) {
            (true, _) => HWND_TOPMOST,
            (false, true) => HWND_NOTOPMOST,
            (false, false) => front,
        };
        // SAFETY: this window and a window handle or one of the system's positions.
        unsafe {
            SetWindowPos(
                self.window,
                after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// False once the user closed it.
    pub fn is_open(&self) -> bool {
        // SAFETY: this window.
        !self.closed.get() && (!self.shown.get() || unsafe { IsWindowVisible(self.window) } != 0)
    }

    /// Destroys the window (an editor in it should be destroyed first).
    pub fn close(self) {
        // `Drop` destroys it.
        drop(self);
    }
}

impl Drop for EditorWindow {
    fn drop(&mut self) {
        // SAFETY: this window, destroyed once; its user data goes with it, before the
        // cell it points at.
        unsafe {
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            DestroyWindow(self.window);
        }
    }
}

/// Handles the window messages waiting on this thread (the helper's main thread between
/// requests: the editor's and the plugin's own windows).
pub fn pump() {
    // SAFETY: a message on the stack, for this thread's queue.
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// Nothing on Windows: a process has windows without becoming a kind of application.
///
/// # Errors
///
/// None.
pub fn become_accessory_app() -> Result<(), HostError> {
    Ok(())
}
