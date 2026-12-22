// [Freqlab Nova] Paints the webview's container window in the page's background colour.
//
// WebView2 draws `DefaultBackgroundColor` only once its controller exists, which takes from a
// few hundred milliseconds to over a second on a cold start. The container window had no
// background brush, so until then the editor showed whatever was on screen before (often black,
// or a stale image of the host). With a brush in the page's colour the editor opens as one
// solid colour and the page appears on it.

use windows::{
  core::w,
  Win32::{
    Foundation::*,
    Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, HBRUSH, HDC, HGDIOBJ},
    UI::WindowsAndMessaging::{
      GetClientRect, GetPropW, RemovePropW, SetPropW, WM_ERASEBKGND, WM_NCDESTROY,
    },
  },
};

const BRUSH_PROPERTY: windows::core::PCWSTR = w!("NovaWryBackgroundBrush");

/// Gives `hwnd` an opaque background in `color` (RGBA). Transparent colours keep the old
/// behaviour, so a transparent webview stays see-through.
pub(super) unsafe fn set(hwnd: HWND, color: Option<crate::RGBA>) {
  let Some((red, green, blue, alpha)) = color else {
    return;
  };
  if alpha == 0 {
    return;
  }
  let colorref = COLORREF(u32::from(red) | (u32::from(green) << 8) | (u32::from(blue) << 16));
  let brush = CreateSolidBrush(colorref);
  if brush.is_invalid() {
    return;
  }
  if SetPropW(hwnd, BRUSH_PROPERTY, Some(HANDLE(brush.0))).is_err() {
    let _ = DeleteObject(HGDIOBJ(brush.0));
  }
}

/// Handles the container's background messages; `None` passes the message on.
pub(super) unsafe fn handle(hwnd: HWND, msg: u32, wparam: WPARAM) -> Option<LRESULT> {
  match msg {
    WM_ERASEBKGND => {
      let brush = GetPropW(hwnd, BRUSH_PROPERTY);
      if brush.is_invalid() {
        return None;
      }
      let mut client = RECT::default();
      GetClientRect(hwnd, &mut client).ok()?;
      FillRect(HDC(wparam.0 as _), &client, HBRUSH(brush.0));
      Some(LRESULT(1))
    }
    WM_NCDESTROY => {
      if let Ok(brush) = RemovePropW(hwnd, BRUSH_PROPERTY) {
        if !brush.is_invalid() {
          let _ = DeleteObject(HGDIOBJ(brush.0));
        }
      }
      None
    }
    _ => None,
  }
}
