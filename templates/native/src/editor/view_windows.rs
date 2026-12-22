//! A child window of the host's, painted with GDI (text with `DrawTextW` in Segoe UI).
//! Win32 works in physical pixels, the panel in logical ones, so coordinates are divided by
//! the scale the host reports.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::OnceLock;

use nova::plugin::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use nova::prelude::{EditorWindow, LogicalSize, ParentWindow};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DT_CENTER, DT_EDITCONTROL, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DT_WORDBREAK, DeleteObject, DrawTextW, EndPaint, FF_SWISS, FW_NORMAL, FillRect, HDC,
    InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT, VARIABLE_PITCH,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleHandleExW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClassInfoW,
    GetClientRect, GetWindowLongPtrW, IDC_ARROW, LoadCursorW, RegisterClassW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, UnregisterClassW, WM_CAPTURECHANGED,
    WM_ERASEBKGND, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY,
    WM_PAINT, WM_RBUTTONUP, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS, WS_VISIBLE,
};

use super::panel::{Color, Label, Panel, Rect};

/// What the window procedure reaches through `GWLP_USERDATA`.
struct WindowState {
    panel: Panel,
    /// Physical pixels per logical pixel.
    scale: Cell<f64>,
}

/// The open editor: the child window, and the state its window procedure shares.
pub(crate) struct View {
    hwnd: HWND,
    state: Rc<WindowState>,
}

impl View {
    pub(crate) fn open(
        parent: &ParentWindow,
        size: LogicalSize<f64>,
        scale: f64,
        panel: Panel,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let RawWindowHandle::Win32(handle) = parent
            .window_handle()
            .map_err(|error| error.to_string())?
            .as_raw()
        else {
            return Err("the host's parent isn't an HWND".into());
        };
        let (instance, class) = module_class().ok_or("the plugin's module wasn't found")?;
        if !register_class(instance, class) {
            return Err("the editor's window class couldn't be registered".into());
        }
        let state = Rc::new(WindowState {
            panel,
            scale: Cell::new(scale),
        });
        // SAFETY: a child of the host's window, with a class registered above.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                null_mut(),
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                0,
                0,
                physical(size.width, scale),
                physical(size.height, scale),
                handle.hwnd.get() as HWND,
                null_mut(),
                instance,
                null_mut(),
            )
        };
        if hwnd.is_null() {
            unregister_class(instance, class);
            return Err("CreateWindowExW failed".into());
        }
        // SAFETY: the window's own data slot; WM_NCDESTROY takes the count back.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(state.clone()) as isize) };
        Ok(Self { hwnd, state })
    }
}

impl EditorWindow for View {
    fn resized(&mut self, size: LogicalSize<f64>, scale: f64) {
        self.state.scale.set(scale);
        // SAFETY: our window, on its thread.
        unsafe {
            SetWindowPos(
                self.hwnd,
                null_mut(),
                0,
                0,
                physical(size.width, scale),
                physical(size.height, scale),
                SWP_NOZORDER | SWP_NOMOVE | SWP_NOACTIVATE,
            );
            InvalidateRect(self.hwnd, std::ptr::null(), 0);
        }
    }

    fn idle(&mut self) {
        if self.state.panel.idle() {
            // SAFETY: as in `resized`.
            unsafe { InvalidateRect(self.hwnd, std::ptr::null(), 0) };
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: our window; WM_NCDESTROY releases the state it holds.
        unsafe { DestroyWindow(self.hwnd) };
        if let Some((instance, class)) = module_class() {
            unregister_class(instance, class);
        }
    }
}

fn physical(logical: f64, scale: f64) -> i32 {
    (logical * scale).round() as i32
}

/// This module's instance and its window class name. The name carries the module's
/// address: class names are per process, and two copies of the plugin may share one.
fn module_class() -> Option<(HINSTANCE, &'static [u16])> {
    static CLASS: OnceLock<Option<(usize, Vec<u16>)>> = OnceLock::new();
    let (instance, name) = CLASS
        .get_or_init(|| {
            let mut instance: HINSTANCE = null_mut();
            // SAFETY: looks up the module holding this function, without a reference.
            let found = unsafe {
                GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                        | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                    module_class as *const () as *const u16,
                    &mut instance,
                )
            };
            if found == 0 {
                return None;
            }
            let name = format!(
                "{}_EditorView_{:x}",
                env!("CARGO_PKG_NAME"),
                instance as usize
            )
            .encode_utf16()
            .chain(Some(0))
            .collect();
            Some((instance as usize, name))
        })
        .as_ref()?;
    Some((*instance as HINSTANCE, name.as_slice()))
}

/// Registers the window class for a view about to open; false when it can't be.
///
/// Windows keeps a DLL's classes when the DLL unloads, so the class lives only while a
/// view does: [`unregister_class`] removes it with the last one.
fn register_class(instance: HINSTANCE, name: &[u16]) -> bool {
    let class = WNDCLASSW {
        style: CS_DBLCLKS,
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        // SAFETY: a system cursor.
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        lpszClassName: name.as_ptr(),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hIcon: null_mut(),
        hbrBackground: null_mut(),
        lpszMenuName: std::ptr::null(),
    };
    // SAFETY: the class describes a valid window procedure and a live name.
    if unsafe { RegisterClassW(&class) } != 0 {
        return true;
    }
    // The name is taken: by another open view of this module, or by a copy of the plugin
    // that was unloaded from this address with a window still open, whose class outlived
    // it. Only a class with this window procedure can be used; one left behind points
    // into the old image, and is replaced if Windows lets it go.
    // SAFETY: a plain C struct, filled in by the call below.
    let mut registered: WNDCLASSW = unsafe { std::mem::zeroed() };
    // SAFETY: a live name and a struct to fill.
    if unsafe { GetClassInfoW(instance, name.as_ptr(), &mut registered) } == 0 {
        return false;
    }
    let registered_procedure = registered
        .lpfnWndProc
        .map(|procedure| procedure as *const ());
    if registered_procedure == Some(window_proc as *const ()) {
        return true;
    }
    // SAFETY: as above; a class that still has a window stays, and this fails.
    unsafe { UnregisterClassW(name.as_ptr(), instance) != 0 && RegisterClassW(&class) != 0 }
}

/// Unregisters the window class once no view uses it: while another view of this module
/// is open, Windows refuses and the class stays for it.
fn unregister_class(instance: HINSTANCE, name: &[u16]) {
    // SAFETY: a live name; failing (a window of the class exists) changes nothing.
    unsafe { UnregisterClassW(name.as_ptr(), instance) };
}

/// The pointer coordinates in a mouse message, in logical pixels.
fn point(lparam: LPARAM, scale: f64) -> (f64, f64) {
    let x = (lparam & 0xffff) as u16 as i16;
    let y = ((lparam >> 16) & 0xffff) as u16 as i16;
    (f64::from(x) / scale, f64::from(y) / scale)
}

fn physical_rect(rect: Rect, scale: f64) -> RECT {
    RECT {
        left: physical(rect.x, scale),
        top: physical(rect.y, scale),
        right: physical(rect.x + rect.width, scale),
        bottom: physical(rect.y + rect.height, scale),
    }
}

/// The window's width in logical pixels.
fn client_width(hwnd: HWND, scale: f64) -> f64 {
    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: our window.
    unsafe { GetClientRect(hwnd, &mut client) };
    f64::from(client.right) / scale
}

fn colorref(Color(red, green, blue): Color) -> u32 {
    let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    channel(red) | channel(green) << 8 | channel(blue) << 16
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the window's data slot holds `Rc::into_raw` of its state, or null.
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WindowState;
    if pointer.is_null() {
        // SAFETY: the default handling.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    if message == WM_NCDESTROY {
        // SAFETY: the window is going away: take its count back, once.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Rc::from_raw(pointer));
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
    }
    // SAFETY: the window holds a count until WM_NCDESTROY. This call takes its own, so
    // the state outlives it when the host closes the editor from inside it (from the
    // parameter menu, say).
    let state = unsafe {
        Rc::increment_strong_count(pointer);
        Rc::from_raw(pointer)
    };
    let handled = catch_unwind(AssertUnwindSafe(|| handle(hwnd, message, lparam, &state)));
    match handled {
        Ok(Some(result)) => result,
        // SAFETY: the default handling.
        Ok(None) => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        Err(_) => {
            nova::nova_error!("the editor's view panicked");
            0
        }
    }
}

fn handle(hwnd: HWND, message: u32, lparam: LPARAM, state: &WindowState) -> Option<LRESULT> {
    let scale = state.scale.get();
    let panel = &state.panel;
    let redraw = || {
        // SAFETY: our window, on its thread.
        unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
    };
    match message {
        WM_PAINT => {
            // SAFETY: plain C structs, filled in by the calls below.
            let (mut paint, mut client): (PAINTSTRUCT, RECT) = unsafe { std::mem::zeroed() };
            // SAFETY: painting our own window between BeginPaint and EndPaint.
            unsafe {
                let dc = BeginPaint(hwnd, &mut paint);
                GetClientRect(hwnd, &mut client);
                let (width, height) = (
                    f64::from(client.right) / scale,
                    f64::from(client.bottom) / scale,
                );
                let scene = panel.paint(width, height);
                for (rect, color) in scene.fills {
                    let brush = CreateSolidBrush(colorref(color));
                    FillRect(dc, &physical_rect(rect, scale), brush);
                    DeleteObject(brush);
                }
                for label in &scene.labels {
                    draw_label(dc, label, scale);
                }
                EndPaint(hwnd, &paint);
            }
            Some(0)
        }
        // Everything is painted in WM_PAINT.
        WM_ERASEBKGND => Some(1),
        WM_LBUTTONDOWN => {
            // SAFETY: our window keeps the mouse while dragging.
            unsafe { SetCapture(hwnd) };
            let (x, y) = point(lparam, scale);
            panel.press(x, y, client_width(hwnd, scale));
            Some(0)
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = point(lparam, scale);
            panel.reset(x, y, client_width(hwnd, scale));
            redraw();
            Some(0)
        }
        WM_MOUSEMOVE => {
            let mut client = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            // SAFETY: our window.
            unsafe { GetClientRect(hwnd, &mut client) };
            if panel.drag_to(point(lparam, scale).1, f64::from(client.bottom) / scale) {
                redraw();
            }
            Some(0)
        }
        WM_LBUTTONUP => {
            // SAFETY: the capture `WM_LBUTTONDOWN` took; `WM_CAPTURECHANGED` follows.
            unsafe { ReleaseCapture() };
            Some(0)
        }
        // The capture is gone: released above, or taken away mid-drag (another window
        // came forward), when no button-up arrives. Either way the gesture ends here.
        WM_CAPTURECHANGED => {
            panel.release();
            Some(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = point(lparam, scale);
            panel.context_menu(x, y, client_width(hwnd, scale));
            Some(0)
        }
        _ => None,
    }
}

/// Draws `label` in Segoe UI at the view's scale: wrapped in its rectangle and clipped
/// there, or centred on one line.
///
/// # Safety
///
/// `dc` is the device context of a paint in progress.
unsafe fn draw_label(dc: HDC, label: &Label, scale: f64) {
    let face: Vec<u16> = "Segoe UI".encode_utf16().chain(Some(0)).collect();
    let text: Vec<u16> = label.text.encode_utf16().collect();
    let mut area = physical_rect(label.rect, scale);
    let format = DT_NOPREFIX
        | if label.centered {
            DT_CENTER | DT_VCENTER | DT_SINGLELINE
        } else {
            // Whole lines only: the last one that doesn't fit is left out.
            DT_WORDBREAK | DT_EDITCONTROL
        };
    // SAFETY: a font made, selected and deleted here, and text drawn into the caller's
    // paint.
    unsafe {
        let font = CreateFontW(
            -physical(label.size, scale),
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            u32::from(OUT_DEFAULT_PRECIS),
            u32::from(CLIP_DEFAULT_PRECIS),
            u32::from(CLEARTYPE_QUALITY),
            u32::from(VARIABLE_PITCH | FF_SWISS),
            face.as_ptr(),
        );
        let previous = SelectObject(dc, font);
        SetTextColor(dc, colorref(label.color));
        SetBkMode(dc, TRANSPARENT as i32);
        DrawTextW(dc, text.as_ptr(), text.len() as i32, &mut area, format);
        SelectObject(dc, previous);
        DeleteObject(font);
    }
}
