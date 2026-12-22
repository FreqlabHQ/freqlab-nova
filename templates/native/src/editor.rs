//! A fader for each parameter in a native view with no toolkit: AppKit on macOS, GDI in a
//! Win32 child window on Windows, Xlib in an X11 child window on Linux. Drag a fader to
//! change its parameter, double-click to reset it, right-click for the host's menu. While
//! the processor is stopped (the DSP panicked), a banner with a Reload button covers the
//! top.
//!
//! [`panel::Panel`] is the logic the views share: what to draw, and what the pointer does.
//! Grow it, or replace the views with a toolkit that takes a raw window handle (wgpu, egui
//! or vizia through baseview).

use nova::prelude::{Editor, EditorContext, EditorWindow, LogicalSize, ParentWindow};

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod panel;
#[cfg(target_os = "macos")]
mod view_macos;
#[cfg(target_os = "macos")]
use view_macos::View;
#[cfg(windows)]
mod view_windows;
#[cfg(windows)]
use view_windows::View;
#[cfg(target_os = "linux")]
mod view_x11;
#[cfg(target_os = "linux")]
use view_x11::View;

/// The editor `Dsp::editor` hands Nova: none where there is no view for the platform.
pub(crate) fn create() -> Option<Box<dyn Editor>> {
    if cfg!(any(target_os = "macos", windows, target_os = "linux")) {
        Some(Box::new(Faders))
    } else {
        None
    }
}

/// Opens a [`View`] each time the host shows the editor.
struct Faders;

impl Editor for Faders {
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    fn open(
        &self,
        parent: ParentWindow,
        size: LogicalSize<f64>,
        scale: f64,
        context: EditorContext,
    ) -> Result<Box<dyn EditorWindow>, Box<dyn std::error::Error>> {
        Ok(Box::new(View::open(
            &parent,
            size,
            scale,
            panel::Panel::new(context),
        )?))
    }

    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    fn open(
        &self,
        _parent: ParentWindow,
        _size: LogicalSize<f64>,
        _scale: f64,
        _context: EditorContext,
    ) -> Result<Box<dyn EditorWindow>, Box<dyn std::error::Error>> {
        Err("no native view on this platform".into())
    }
}
