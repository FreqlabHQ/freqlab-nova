// Copyright 2020-2023 Tauri Programme within The Commons Conservancy
// SPDX-License-Identifier: Apache-2.0
// SPDX-License-Identifier: MIT

use once_cell::sync::Lazy;
use windows::{
  core::{HRESULT, HSTRING, PCSTR},
  Win32::{
    Foundation::{FARPROC, HINSTANCE, HWND, S_OK},
    Graphics::Gdi::{
      GetDC, GetDeviceCaps, MonitorFromWindow, HMONITOR, LOGPIXELSX, MONITOR_DEFAULTTONEAREST,
    },
    System::{
      LibraryLoader::{GetProcAddress, LoadLibraryW},
      SystemServices::IMAGE_DOS_HEADER,
    },
    UI::{
      HiDpi::{
        GetThreadDpiAwarenessContext, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
        MDT_EFFECTIVE_DPI, MONITOR_DPI_TYPE,
      },
      WindowsAndMessaging::IsProcessDPIAware,
    },
  },
};

fn get_function_impl(library: &str, function: &str) -> FARPROC {
  let library = HSTRING::from(library);
  assert_eq!(function.chars().last(), Some('\0'));

  // Library names we will use are ASCII so we can use the A version to avoid string conversion.
  let module = unsafe { LoadLibraryW(&library) }.unwrap_or_default();
  if module.is_invalid() {
    return None;
  }

  unsafe { GetProcAddress(module, PCSTR::from_raw(function.as_ptr())) }
}

/// [Freqlab Nova] The module (EXE or DLL) this code is linked into, from wry #1933.
///
/// Window classes belong to the module passed at registration, and outlive a DLL's unload.
/// A plug-in DLL that registered under the host EXE's handle (`GetModuleHandleW(NULL)`)
/// left a class pointing at unmapped code once the host unloaded it.
pub fn module_instance() -> HINSTANCE {
  // The linker's `__ImageBase` pseudo-variable sits at the module's base address, which is
  // its HINSTANCE: https://devblogs.microsoft.com/oldnewthing/20041025-00/?p=37483
  extern "C" {
    static __ImageBase: IMAGE_DOS_HEADER;
  }

  HINSTANCE(unsafe { std::ptr::addr_of!(__ImageBase) as _ })
}

/// [Freqlab Nova] A thread's DPI awareness context, saved so it can be put back.
///
/// WebView2 switches the creating thread to the process's DPI awareness while it builds the
/// environment and controller, and leaves it there. A host that runs plug-in editors
/// DPI-unaware (Ableton Live's "Auto-Scale Plug-In Window") then gets `put_Bounds` in another
/// coordinate space from what WebView2 draws, and Nova's next editor would pick a WebView2
/// user-data folder for the wrong awareness. wry puts the context back after each creation
/// step, as another framework's fix does.
#[derive(Clone, Copy)]
pub struct ThreadDpiAwareness(DPI_AWARENESS_CONTEXT);

impl ThreadDpiAwareness {
  /// The calling thread's current context.
  pub fn current() -> Self {
    Self(unsafe { GetThreadDpiAwarenessContext() })
  }

  /// Makes this the calling thread's context again.
  pub fn restore(self) {
    if !self.0.is_invalid() {
      unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
  }

  /// Whether `self` and `other` describe the same awareness. Contexts are compared through
  /// Windows, since one awareness has several handle values.
  #[cfg(test)]
  pub fn same_as(self, other: Self) -> bool {
    unsafe { windows::Win32::UI::HiDpi::AreDpiAwarenessContextsEqual(self.0, other.0) }.as_bool()
  }
}

macro_rules! get_function {
  ($lib:expr, $func:ident) => {
    crate::webview2::util::get_function_impl($lib, concat!(stringify!($func), '\0'))
      .map(|f| unsafe { std::mem::transmute::<_, $func>(f) })
  };
}

pub type GetDpiForWindow = unsafe extern "system" fn(hwnd: HWND) -> u32;
pub type GetDpiForMonitor = unsafe extern "system" fn(
  hmonitor: HMONITOR,
  dpi_type: MONITOR_DPI_TYPE,
  dpi_x: *mut u32,
  dpi_y: *mut u32,
) -> HRESULT;

static GET_DPI_FOR_WINDOW: Lazy<Option<GetDpiForWindow>> =
  Lazy::new(|| get_function!("user32.dll", GetDpiForWindow));
static GET_DPI_FOR_MONITOR: Lazy<Option<GetDpiForMonitor>> =
  Lazy::new(|| get_function!("shcore.dll", GetDpiForMonitor));

pub const BASE_DPI: u32 = 96;
pub fn dpi_to_scale_factor(dpi: u32) -> f64 {
  dpi as f64 / BASE_DPI as f64
}

#[allow(non_snake_case)]
pub unsafe fn hwnd_dpi(hwnd: HWND) -> u32 {
  if let Some(GetDpiForWindow) = *GET_DPI_FOR_WINDOW {
    // We are on Windows 10 Anniversary Update (1607) or later.
    match GetDpiForWindow(hwnd) {
      0 => BASE_DPI, // 0 is returned if hwnd is invalid
      #[allow(clippy::unnecessary_cast)]
      dpi => dpi as u32,
    }
  } else if let Some(GetDpiForMonitor) = *GET_DPI_FOR_MONITOR {
    // We are on Windows 8.1 or later.
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    if monitor.is_invalid() {
      return BASE_DPI;
    }

    let mut dpi_x = 0;
    let mut dpi_y = 0;
    #[allow(clippy::unnecessary_cast)]
    if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) == S_OK {
      dpi_x as u32
    } else {
      BASE_DPI
    }
  } else {
    let hdc = GetDC(Some(hwnd));
    if hdc.is_invalid() {
      return BASE_DPI;
    }

    // We are on Vista or later.
    if IsProcessDPIAware().as_bool() {
      // If the process is DPI aware, then scaling must be handled by the application using
      // this DPI value.
      GetDeviceCaps(Some(hdc), LOGPIXELSX) as u32
    } else {
      // If the process is DPI unaware, then scaling is performed by the OS; we thus return
      // 96 (scale factor 1.0) to prevent the window from being re-scaled by both the
      // application and the WM.
      BASE_DPI
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_CONTEXT_UNAWARE,
  };

  // [Freqlab Nova] Runs on its own thread so the awareness change cannot leak into other tests.
  #[test]
  fn restores_the_saved_thread_dpi_awareness() {
    std::thread::spawn(|| unsafe {
      SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_UNAWARE);
      let saved = ThreadDpiAwareness::current();

      SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
      assert!(!ThreadDpiAwareness::current().same_as(saved));

      saved.restore();
      assert!(ThreadDpiAwareness::current().same_as(saved));
    })
    .join()
    .unwrap();
  }

  #[test]
  fn module_instance_is_this_image() {
    use windows::{core::PCWSTR, Win32::System::LibraryLoader::GetModuleHandleW};

    // A test binary is an EXE, so its own image and the process's main module coincide.
    let exe = unsafe { GetModuleHandleW(PCWSTR::null()) }.unwrap();
    assert_eq!(module_instance().0, exe.0);
  }
}
