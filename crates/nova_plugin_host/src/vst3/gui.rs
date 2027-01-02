//! A VST3 plugin's editor (`IPlugView`): embedding, sizing within the constraints it
//! sets, and the host's display scale.

use super::*;

impl Vst3Instance {
    fn platform() -> &'static std::ffi::CStr {
        if cfg!(target_os = "macos") {
            c"NSView"
        } else if cfg!(windows) {
            c"HWND"
        } else {
            c"X11EmbedWindowID"
        }
    }

    /// Whether the plugin has an editor for this platform.
    pub fn has_gui(&self) -> bool {
        // SAFETY: a live plugin; a static platform string.
        unsafe { nova_vst3_view_supported(self.raw(), Self::platform().as_ptr()) }
    }

    /// Opens the editor inside `parent` (an NSView, HWND or X11 window). Returns its size.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] for a window of another kind;
    /// [`HostError::Refused`] if an editor is already open, or the plugin has none for
    /// this platform or it fails to attach.
    pub fn create_gui(&mut self, parent: RawWindowHandle) -> Result<(u32, u32), HostError> {
        let pointer: *mut c_void = match parent {
            RawWindowHandle::AppKit(h) => h.ns_view.as_ptr(),
            RawWindowHandle::Win32(h) => h.hwnd.get() as *mut c_void,
            RawWindowHandle::Xlib(h) => h.window as *mut c_void,
            RawWindowHandle::Xcb(h) => h.window.get() as usize as *mut c_void,
            _ => {
                return Err(HostError::InvalidArgument(
                    "unsupported window handle".into(),
                ));
            }
        };
        let (mut width, mut height) = (0, 0);
        // SAFETY: the caller's live window on the main thread.
        let ok = unsafe {
            nova_vst3_view_open(
                self.raw(),
                pointer,
                Self::platform().as_ptr(),
                &mut width,
                &mut height,
            )
        };
        accepted(ok, "IPlugView::attached")?;
        self.view_open = true;
        Ok((width.max(0) as u32, height.max(0) as u32))
    }

    /// The open editor's size in pixels; `None` without one.
    pub fn gui_size(&self) -> Option<(u32, u32)> {
        let (mut width, mut height) = (0, 0);
        // SAFETY: a live plugin.
        unsafe { nova_vst3_view_size(self.raw(), &mut width, &mut height) }
            .then_some((width.max(0) as u32, height.max(0) as u32))
    }

    /// Whether the open editor can be resized (`IPlugView::canResize`).
    pub fn can_resize_gui(&self) -> bool {
        // SAFETY: a live plugin.
        unsafe { nova_vst3_view_can_resize(self.raw()) }
    }

    /// The size nearest to `width` × `height` the open editor takes: the one
    /// `IPlugView::checkSizeConstraint` adjusts it to (an aspect ratio kept, a minimum met),
    /// or its own size when it can't be resized. `None` without an editor.
    pub fn adjust_gui_size(&self, width: u32, height: u32) -> Option<(u32, u32)> {
        let (mut width, mut height) = (clamp_i32(width), clamp_i32(height));
        // SAFETY: a live plugin; `width` and `height` are locals the shim reads and writes
        // during the call.
        unsafe { nova_vst3_view_check_size(self.raw(), &mut width, &mut height) }
            .then_some((width.max(0) as u32, height.max(0) as u32))
    }

    /// Resizes the open editor (after the host resized its parent) to the size nearest
    /// `width` × `height` it takes ([`adjust_gui_size`](Self::adjust_gui_size)).
    ///
    /// # Errors
    ///
    /// [`HostError::Refused`] if no editor is open or it refuses the size.
    pub fn set_gui_size(&mut self, width: u32, height: u32) -> Result<(), HostError> {
        // SAFETY: a live plugin.
        accepted(
            unsafe { nova_vst3_view_resize(self.raw(), clamp_i32(width), clamp_i32(height)) },
            "IPlugView::onSize",
        )
    }

    /// Passes the host's display scale to the editor
    /// (`IPlugViewContentScaleSupport::setContentScaleFactor`): at once when one is open
    /// (the editor then asks for its new size, as [`HostRequest::GuiResize`]), else when one
    /// opens. False when the open editor doesn't take a scale, or for a scale that isn't a
    /// positive number. A scale given from inside the editor's own scaling is applied
    /// before that returns, not in a nested call.
    pub fn set_gui_scale(&mut self, scale: f64) -> bool {
        if !(scale.is_finite() && scale > 0.0) {
            return false;
        }
        // SAFETY: a live plugin on the main thread.
        unsafe { nova_vst3_view_set_scale(self.raw(), scale as f32) }
    }

    /// Closes the editor, if open (also done when the instance is dropped).
    pub fn destroy_gui(&mut self) {
        if std::mem::take(&mut self.view_open) {
            // SAFETY: main thread.
            unsafe { nova_vst3_view_close(self.raw()) };
        }
    }
}

/// A size for the shim, which takes VST3's signed coordinates.
fn clamp_i32(pixels: u32) -> i32 {
    pixels.min(i32::MAX as u32) as i32
}
