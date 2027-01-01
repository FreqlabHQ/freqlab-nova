//! Showing a hosted plugin's editor through the CLAP gui extension: embedded in a parent
//! window the host owns, or floating in the plugin's own window.

use std::ffi::CStr;

use clap_sys::ext::gui::{
    CLAP_EXT_GUI, CLAP_WINDOW_API_COCOA, CLAP_WINDOW_API_WAYLAND, CLAP_WINDOW_API_WIN32,
    CLAP_WINDOW_API_X11, clap_plugin_gui, clap_window, clap_window_handle,
};
use raw_window_handle::RawWindowHandle;

use crate::error::{HostError, accepted};
use crate::instance::ClapInstance;

/// A windowing API a plugin editor can be embedded with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GuiApi {
    /// macOS: an `NSView`.
    Cocoa,
    /// Windows: an `HWND`.
    Win32,
    /// X11: a window ID (from an Xlib or XCB handle).
    X11,
    /// Wayland: a `wl_surface`.
    Wayland,
}

impl GuiApi {
    /// This platform's API (Cocoa on macOS, Win32 on Windows, X11 elsewhere).
    pub const fn native() -> Self {
        if cfg!(target_os = "macos") {
            Self::Cocoa
        } else if cfg!(windows) {
            Self::Win32
        } else {
            Self::X11
        }
    }

    fn id(self) -> &'static CStr {
        match self {
            Self::Cocoa => CLAP_WINDOW_API_COCOA,
            Self::Win32 => CLAP_WINDOW_API_WIN32,
            Self::X11 => CLAP_WINDOW_API_X11,
            Self::Wayland => CLAP_WINDOW_API_WAYLAND,
        }
    }

    fn from_id(id: &CStr) -> Option<Self> {
        [Self::Cocoa, Self::Win32, Self::X11, Self::Wayland]
            .into_iter()
            .find(|api| api.id() == id)
    }
}

pub(crate) struct GuiState {
    api: GuiApi,
    floating: bool,
}

/// The CLAP window for a raw handle, if it is of `api`'s kind.
fn window(api: GuiApi, handle: RawWindowHandle) -> Option<clap_window> {
    let specific = match (api, handle) {
        (GuiApi::Cocoa, RawWindowHandle::AppKit(h)) => clap_window_handle {
            cocoa: h.ns_view.as_ptr(),
        },
        (GuiApi::Win32, RawWindowHandle::Win32(h)) => clap_window_handle {
            win32: h.hwnd.get() as *mut std::ffi::c_void,
        },
        (GuiApi::X11, RawWindowHandle::Xlib(h)) => clap_window_handle { x11: h.window as _ },
        (GuiApi::X11, RawWindowHandle::Xcb(h)) => clap_window_handle {
            x11: h.window.get() as _,
        },
        (GuiApi::Wayland, RawWindowHandle::Wayland(h)) => clap_window_handle {
            ptr: h.surface.as_ptr(),
        },
        _ => return None,
    };
    Some(clap_window {
        api: api.id().as_ptr(),
        specific,
    })
}

impl ClapInstance {
    fn gui_ext(&self) -> Result<&clap_plugin_gui, HostError> {
        self.extension::<clap_plugin_gui>(CLAP_EXT_GUI)
            .ok_or(HostError::Unsupported("clap.gui"))
    }

    /// Whether the plugin has an editor.
    pub fn has_gui(&self) -> bool {
        self.gui_ext().is_ok()
    }

    /// Whether the plugin can show its editor with `api`, embedded or `floating`.
    pub fn is_gui_api_supported(&self, api: GuiApi, floating: bool) -> bool {
        self.gui_ext().is_ok_and(|gui| {
            // SAFETY: main thread, a live plugin; the API name is a static C string.
            gui.is_api_supported.is_some_and(|supported| unsafe {
                supported(self.plugin(), api.id().as_ptr(), floating)
            })
        })
    }

    /// The API (and whether floating) the plugin prefers, if it says.
    pub fn preferred_gui_api(&self) -> Option<(GuiApi, bool)> {
        let gui = self.gui_ext().ok()?;
        let mut api = std::ptr::null();
        let mut floating = false;
        // SAFETY: main thread, a live plugin; `api` and `floating` are locals the plugin writes
        // during the call (`api` checked for null before it is read).
        let ok = unsafe { (gui.get_preferred_api?)(self.plugin(), &mut api, &mut floating) };
        if !ok || api.is_null() {
            return None;
        }
        // SAFETY: the plugin returned a NUL-terminated API name.
        let api = GuiApi::from_id(unsafe { CStr::from_ptr(api) })?;
        Some((api, floating))
    }

    /// Creates the editor (not yet shown). Embedded editors then need
    /// [`set_gui_parent`](Self::set_gui_parent); floating ones may take
    /// [`set_gui_transient`](Self::set_gui_transient). An editor already created is
    /// destroyed first.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the plugin has no editor (or no `gui.create`);
    /// [`HostError::Refused`] if it refuses the API.
    pub fn create_gui(&mut self, api: GuiApi, floating: bool) -> Result<(), HostError> {
        if self.gui.is_some() {
            self.destroy_gui();
        }
        let create = self
            .gui_ext()?
            .create
            .ok_or(HostError::Unsupported("gui.create"))?;
        accepted(
            // SAFETY: main thread, a live plugin; the API name is a static C string.
            unsafe { create(self.plugin(), api.id().as_ptr(), floating) },
            "gui.create",
        )?;
        self.gui = Some(GuiState { api, floating });
        Ok(())
    }

    /// Whether an editor is created (by [`create_gui`](Self::create_gui), and not yet
    /// destroyed).
    pub fn is_gui_created(&self) -> bool {
        self.gui.is_some()
    }

    fn created(&self) -> Result<&GuiState, HostError> {
        self.gui
            .as_ref()
            .ok_or(HostError::InvalidArgument("no editor created".into()))
    }

    /// Embeds the editor in `parent` (an NSView, HWND or X11 window of the API it was
    /// created with).
    ///
    /// # Errors
    ///
    /// - [`HostError::InvalidArgument`] if no editor is created, it is floating, or
    ///   `parent` isn't a window of its API.
    /// - [`HostError::Unsupported`] if the plugin lacks `gui.set_parent`.
    /// - [`HostError::Refused`] if the plugin refuses the parent.
    pub fn set_gui_parent(&mut self, parent: RawWindowHandle) -> Result<(), HostError> {
        let state = self.created()?;
        if state.floating {
            return Err(HostError::InvalidArgument(
                "a floating editor has no parent".into(),
            ));
        }
        let window = window(state.api, parent).ok_or_else(|| {
            HostError::InvalidArgument("the window isn't of the editor's API".into())
        })?;
        let set_parent = self
            .gui_ext()?
            .set_parent
            .ok_or(HostError::Unsupported("gui.set_parent"))?;
        // SAFETY: main thread; the window is the caller's live window.
        accepted(
            unsafe { set_parent(self.plugin(), &window) },
            "gui.set_parent",
        )
    }

    /// Keeps a floating editor above `window_handle`.
    ///
    /// # Errors
    ///
    /// - [`HostError::InvalidArgument`] if no editor is created, or the window isn't of
    ///   its API.
    /// - [`HostError::Unsupported`] if the plugin lacks `gui.set_transient`.
    /// - [`HostError::Refused`] if the plugin refuses it.
    pub fn set_gui_transient(&mut self, window_handle: RawWindowHandle) -> Result<(), HostError> {
        let state = self.created()?;
        let window = window(state.api, window_handle).ok_or_else(|| {
            HostError::InvalidArgument("the window isn't of the editor's API".into())
        })?;
        let set = self
            .gui_ext()?
            .set_transient
            .ok_or(HostError::Unsupported("gui.set_transient"))?;
        // SAFETY: as set_gui_parent.
        accepted(unsafe { set(self.plugin(), &window) }, "gui.set_transient")
    }

    /// The display scale (ignored by plugins that read it from the window, as on macOS).
    pub fn set_gui_scale(&mut self, scale: f64) -> bool {
        self.gui.is_some()
            && self.gui_ext().is_ok_and(|gui| {
                gui.set_scale
                    // SAFETY: main thread, a live plugin; `set_scale` takes the scale by value.
                    .is_some_and(|set| unsafe { set(self.plugin(), scale) })
            })
    }

    /// The editor's size in pixels (physical on Windows and X11, logical on macOS).
    pub fn gui_size(&self) -> Option<(u32, u32)> {
        self.gui.as_ref()?;
        let gui = self.gui_ext().ok()?;
        let (mut width, mut height) = (0, 0);
        // SAFETY: main thread, a live plugin; the editor exists (checked above); `width` and
        // `height` are locals the plugin writes.
        unsafe { (gui.get_size?)(self.plugin(), &mut width, &mut height) }
            .then_some((width, height))
    }

    /// Whether the created editor can be resized; false when none is created.
    pub fn can_resize_gui(&self) -> bool {
        self.gui.is_some()
            && self.gui_ext().is_ok_and(|gui| {
                gui.can_resize
                    // SAFETY: main thread, a live plugin; the editor exists (checked above);
                    // `can_resize` takes no pointers.
                    .is_some_and(|can| unsafe { can(self.plugin()) })
            })
    }

    /// How the editor resizes (CLAP `gui.get_resize_hints`): `None` when it can't say.
    pub fn gui_resize_hints(&self) -> Option<GuiResizeHints> {
        self.gui.as_ref()?;
        let gui = self.gui_ext().ok()?;
        let mut hints = clap_sys::ext::gui::clap_gui_resize_hints {
            can_resize_horizontally: false,
            can_resize_vertically: false,
            preserve_aspect_ratio: false,
            aspect_ratio_width: 0,
            aspect_ratio_height: 0,
        };
        // SAFETY: main thread; the editor was created; `hints` outlives the call.
        unsafe { (gui.get_resize_hints?)(self.plugin(), &mut hints) }.then_some(GuiResizeHints {
            horizontal: hints.can_resize_horizontally,
            vertical: hints.can_resize_vertically,
            aspect: (hints.preserve_aspect_ratio
                && hints.aspect_ratio_width > 0
                && hints.aspect_ratio_height > 0)
                .then_some((hints.aspect_ratio_width, hints.aspect_ratio_height)),
        })
    }

    /// The nearest size the editor accepts to `width` × `height`.
    pub fn adjust_gui_size(&self, width: u32, height: u32) -> Option<(u32, u32)> {
        self.gui.as_ref()?;
        let gui = self.gui_ext().ok()?;
        let (mut width, mut height) = (width, height);
        // SAFETY: main thread, a live plugin; the editor exists (checked above); `width` and
        // `height` are locals the plugin adjusts.
        unsafe { (gui.adjust_size?)(self.plugin(), &mut width, &mut height) }
            .then_some((width, height))
    }

    /// Resizes the editor (after the host resized the parent).
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] if no editor is created;
    /// [`HostError::Unsupported`] if the plugin lacks `gui.set_size`; [`HostError::Refused`]
    /// if it refuses the size.
    pub fn set_gui_size(&mut self, width: u32, height: u32) -> Result<(), HostError> {
        self.created()?;
        let set = self
            .gui_ext()?
            .set_size
            .ok_or(HostError::Unsupported("gui.set_size"))?;
        // SAFETY: main thread, a live plugin; the editor exists (`created` checked); `set_size`
        // takes the size by value.
        accepted(unsafe { set(self.plugin(), width, height) }, "gui.set_size")
    }

    /// Shows the created editor.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] if no editor is created;
    /// [`HostError::Unsupported`] if the plugin lacks `gui.show`; [`HostError::Refused`] if
    /// it refuses (many embedded editors do, being shown once parented).
    pub fn show_gui(&mut self) -> Result<(), HostError> {
        self.created()?;
        let show = self
            .gui_ext()?
            .show
            .ok_or(HostError::Unsupported("gui.show"))?;
        // SAFETY: main thread, a live plugin; the editor exists (`created` checked).
        accepted(unsafe { show(self.plugin()) }, "gui.show")
    }

    /// Hides the created editor without destroying it.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] if no editor is created;
    /// [`HostError::Unsupported`] if the plugin lacks `gui.hide`; [`HostError::Refused`] if
    /// it refuses.
    pub fn hide_gui(&mut self) -> Result<(), HostError> {
        self.created()?;
        let hide = self
            .gui_ext()?
            .hide
            .ok_or(HostError::Unsupported("gui.hide"))?;
        // SAFETY: main thread, a live plugin; the editor exists (`created` checked).
        accepted(unsafe { hide(self.plugin()) }, "gui.hide")
    }

    /// Destroys the editor (also done when the instance is dropped).
    pub fn destroy_gui(&mut self) {
        if self.gui.take().is_some()
            && let Ok(gui) = self.gui_ext()
            && let Some(destroy) = gui.destroy
        {
            // SAFETY: main thread; the editor was created.
            unsafe { destroy(self.plugin()) };
        }
    }
}

/// How an editor resizes (CLAP `clap_gui_resize_hints`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct GuiResizeHints {
    /// Whether the width can change.
    pub horizontal: bool,
    /// Whether the height can change.
    pub vertical: bool,
    /// `(width, height)` the editor keeps while resizing.
    pub aspect: Option<(u32, u32)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_names_match_the_clap_window_apis() {
        for api in [GuiApi::Cocoa, GuiApi::Win32, GuiApi::X11, GuiApi::Wayland] {
            assert_eq!(GuiApi::from_id(api.id()), Some(api));
        }
        assert_eq!(GuiApi::from_id(c"carbon"), None);
    }

    #[test]
    fn a_window_of_another_api_is_refused() {
        let handle =
            raw_window_handle::Win32WindowHandle::new(std::num::NonZeroIsize::new(1).unwrap());
        assert!(window(GuiApi::Cocoa, RawWindowHandle::Win32(handle)).is_none());
        let made = window(GuiApi::Win32, RawWindowHandle::Win32(handle)).unwrap();
        // SAFETY: `window` points `api` at a static C string.
        assert_eq!(unsafe { CStr::from_ptr(made.api) }, CLAP_WINDOW_API_WIN32);
    }
}
