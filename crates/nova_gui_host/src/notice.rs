//! A native message shown in an editor's place when the editor can't show anything: a
//! WebView that couldn't be created or keeps dying (the WebView editor's notices), or an
//! editor that failed to open in a host that can't be told (VST3, AU). Plain AppKit, Win32
//! or Xlib: a wrapped text and, where trying again can help, a "Reload Editor" button.
//!
//! The button is a toggle the editor polls (`reload_requested`), so no Objective-C class or
//! window procedure is registered for it: nothing that two plugins in one host could collide
//! on, or that could outlive the plugin's binary.

use nova_plugin_api::{GuiSize, PluginError, PluginResult};
use novonotes_run_loop::RunLoopLocal;

use crate::{AUDIO_UNAFFECTED, GuiRuntime, ParentWindowHandle};

/// One native message, removed from the parent when dropped.
pub trait Notice {
    /// Fills the parent again after the host resized it.
    fn fit_to_parent(&self);
    /// Shows or hides it with the editor.
    fn set_visible(&self, visible: bool);
    /// Whether the Reload Editor button was clicked since the last call.
    fn reload_requested(&self) -> bool;
}

/// Shows notices; an editor takes this as a parameter so its tests can record them.
pub trait NoticeFactory {
    /// Draws `text` over `parent`, filling it, with a Reload Editor button when
    /// `reload_button`.
    ///
    /// # Errors
    ///
    /// [`PluginError::Message`] when the controls can't be made (or, on a platform without
    /// a notice, always: the editor's creation fails with `text` instead).
    fn show(
        &self,
        parent: &ParentWindowHandle,
        text: &str,
        reload_button: bool,
    ) -> PluginResult<Box<dyn Notice>>;
}

/// The platform's native controls.
#[derive(Debug)]
pub struct NativeNotices;

impl NoticeFactory for NativeNotices {
    fn show(
        &self,
        parent: &ParentWindowHandle,
        text: &str,
        reload_button: bool,
    ) -> PluginResult<Box<dyn Notice>> {
        platform::show(parent, text, reload_button)
    }
}

/// A notice standing in an editor's place, as the editor: it fills the host's view, follows
/// its size and visibility, and goes with the session.
struct NoticeRuntime(Box<dyn Notice>);

impl GuiRuntime for NoticeRuntime {
    fn set_scale(&mut self, _scale: f64) -> PluginResult<()> {
        Ok(())
    }

    fn set_size(&mut self, _size: GuiSize) -> PluginResult<()> {
        self.0.fit_to_parent();
        Ok(())
    }

    fn show(&mut self, _run_loop: &RunLoopLocal) -> PluginResult<()> {
        self.0.set_visible(true);
        Ok(())
    }

    fn hide(&mut self) -> PluginResult<()> {
        self.0.set_visible(false);
        Ok(())
    }
}

/// A native notice saying `text`, as an editor in `parent`.
pub(crate) fn notice_runtime(
    parent: &ParentWindowHandle,
    text: &str,
) -> PluginResult<Box<dyn GuiRuntime>> {
    let notice = NativeNotices.show(parent, text, false)?;
    Ok(Box::new(NoticeRuntime(notice)))
}

/// What an editor that couldn't open shows in its place: why, what to try, and that the
/// audio is unaffected.
pub(crate) fn failed_editor_text(error: &PluginError) -> String {
    format!(
        "The editor couldn't open ({error}).\n\nClose this window and open the editor again. If it still doesn't open, restart the host. On a virtual machine or a remote desktop, the graphics the editor needs may be missing.\n\n{AUDIO_UNAFFECTED}"
    )
}

// The drawn notice's layout.
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
const RELOAD_LABEL: &str = "Reload Editor";
const MARGIN: f64 = 24.0;
const BUTTON_WIDTH: f64 = 140.0;
const BUTTON_HEIGHT: f64 = 30.0;

/// A rectangle as `(x, y, width, height)`, top-left origin.
type Rect = (f64, f64, f64, f64);

/// Where the text and button go in a parent of `width` x `height`: `(text, button)`.
#[cfg_attr(
    not(any(windows, target_os = "macos", target_os = "linux")),
    allow(dead_code, reason = "no notice is drawn on this platform")
)]
fn layout(width: f64, height: f64, reload_button: bool) -> (Rect, Option<Rect>) {
    let inner_width = (width - 2.0 * MARGIN).max(0.0);
    let button_space = if reload_button {
        BUTTON_HEIGHT + MARGIN / 2.0
    } else {
        0.0
    };
    let text_height = (height - 2.0 * MARGIN - button_space).max(0.0);
    let text = (MARGIN, MARGIN, inner_width, text_height);
    let button = reload_button.then(|| {
        (
            ((width - BUTTON_WIDTH) / 2.0).max(0.0),
            (height - MARGIN - BUTTON_HEIGHT).max(0.0),
            BUTTON_WIDTH.min(width),
            BUTTON_HEIGHT,
        )
    });
    (text, button)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Gdi::{DEFAULT_GUI_FONT, GetStockObject};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_PUSHLIKE, CreateWindowExW, DestroyWindow,
        GetClientRect, HWND_TOP, MoveWindow, SW_HIDE, SW_SHOW, SWP_NOMOVE, SWP_NOSIZE,
        SendMessageW, SetWindowPos, ShowWindow, WM_SETFONT, WS_CHILD, WS_TABSTOP, WS_VISIBLE,
    };

    // Static control styles (WinUser.h); windows-sys keeps them behind another feature.
    const SS_CENTER: u32 = 0x1;
    const SS_NOPREFIX: u32 = 0x80;
    const BST_CHECKED: usize = 1;

    struct Win32Notice {
        parent: HWND,
        text: HWND,
        button: Option<HWND>,
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn create_child(parent: HWND, class: &str, text: &str, style: u32) -> PluginResult<HWND> {
        let class = wide(class);
        let text = wide(text);
        // SAFETY: `parent` is the host's live window for this editor; both strings are
        // NUL-terminated and outlive the call. STATIC and BUTTON are system classes.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                text.as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                0,
                0,
                parent,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(PluginError::Message(
                "failed to show the editor's notice".into(),
            ));
        }
        // SAFETY: `hwnd` was just created; stock objects need no release. On top of the
        // WebView's container, which may still exist underneath.
        unsafe {
            SendMessageW(
                hwnd,
                WM_SETFONT,
                GetStockObject(DEFAULT_GUI_FONT) as usize,
                1,
            );
            SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        }
        Ok(hwnd)
    }

    pub(super) fn show(
        parent: &ParentWindowHandle,
        text: &str,
        reload_button: bool,
    ) -> PluginResult<Box<dyn Notice>> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let RawWindowHandle::Win32(handle) = parent
            .window_handle()
            .map_err(|error| PluginError::Message(format!("no parent window: {error}").into()))?
            .as_raw()
        else {
            return Err(PluginError::InvalidState);
        };
        let parent = handle.hwnd.get() as HWND;
        // A STATIC control draws `\n` as a line break only after a `\r`.
        let text = create_child(
            parent,
            "STATIC",
            &text.replace('\n', "\r\n"),
            SS_CENTER | SS_NOPREFIX,
        )?;
        let button = if reload_button {
            // A push-like check box: a click flips its check state, which the editor polls.
            match create_child(
                parent,
                "BUTTON",
                RELOAD_LABEL,
                (BS_AUTOCHECKBOX | BS_PUSHLIKE) as u32 | WS_TABSTOP,
            ) {
                Ok(button) => Some(button),
                Err(error) => {
                    // SAFETY: created above and owned here.
                    unsafe { DestroyWindow(text) };
                    return Err(error);
                }
            }
        } else {
            None
        };
        let notice = Win32Notice {
            parent,
            text,
            button,
        };
        notice.fit_to_parent();
        Ok(Box::new(notice))
    }

    impl Notice for Win32Notice {
        fn fit_to_parent(&self) {
            let mut client = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            // SAFETY: the windows are alive while `self` is (destroyed in `drop`).
            unsafe {
                if GetClientRect(self.parent, &mut client) == 0 {
                    return;
                }
                let ((x, y, width, height), button) = layout(
                    f64::from(client.right),
                    f64::from(client.bottom),
                    self.button.is_some(),
                );
                MoveWindow(
                    self.text,
                    x as i32,
                    y as i32,
                    width as i32,
                    height as i32,
                    1,
                );
                if let (Some(hwnd), Some((x, y, width, height))) = (self.button, button) {
                    MoveWindow(hwnd, x as i32, y as i32, width as i32, height as i32, 1);
                }
            }
        }

        fn set_visible(&self, visible: bool) {
            let command = if visible { SW_SHOW } else { SW_HIDE };
            // SAFETY: alive while `self` is.
            unsafe {
                ShowWindow(self.text, command);
                if let Some(button) = self.button {
                    ShowWindow(button, command);
                }
            }
        }

        fn reload_requested(&self) -> bool {
            let Some(button) = self.button else {
                return false;
            };
            // SAFETY: alive while `self` is.
            unsafe {
                if SendMessageW(button, BM_GETCHECK, 0, 0) as usize != BST_CHECKED {
                    return false;
                }
                SendMessageW(button, BM_SETCHECK, 0, 0);
            }
            true
        }
    }

    impl Drop for Win32Notice {
        fn drop(&mut self) {
            // SAFETY: created by `show` and destroyed only here.
            unsafe {
                DestroyWindow(self.text);
                if let Some(button) = self.button {
                    DestroyWindow(button);
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::{
        NSBezelStyle, NSButton, NSButtonType, NSColor, NSControlStateValueOff,
        NSControlStateValueOn, NSTextAlignment, NSTextField, NSView,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

    struct AppKitNotice {
        parent: Retained<NSView>,
        text: Retained<NSTextField>,
        button: Option<Retained<NSButton>>,
    }

    pub(super) fn show(
        parent: &ParentWindowHandle,
        text: &str,
        reload_button: bool,
    ) -> PluginResult<Box<dyn Notice>> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let mtm = MainThreadMarker::new().ok_or(PluginError::InvalidState)?;
        let RawWindowHandle::AppKit(handle) = parent
            .window_handle()
            .map_err(|error| PluginError::Message(format!("no parent view: {error}").into()))?
            .as_raw()
        else {
            return Err(PluginError::InvalidState);
        };
        // SAFETY: the host's NSView for this editor, alive while the editor is open.
        let parent: Retained<NSView> = unsafe { Retained::retain(handle.ns_view.as_ptr().cast()) }
            .ok_or(PluginError::InvalidState)?;

        let label = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
        label.setAlignment(NSTextAlignment::Center);
        label.setSelectable(true);
        // Drawn opaque in the system's colours, so it reads on any host background.
        label.setDrawsBackground(true);
        label.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
        label.setTextColor(Some(&NSColor::labelColor()));
        parent.addSubview(&label);

        let button = reload_button.then(|| {
            let button = NSButton::new(mtm);
            // Push on, push off: a click flips its state, which the editor polls.
            button.setButtonType(NSButtonType::PushOnPushOff);
            button.setBezelStyle(NSBezelStyle::Push);
            button.setTitle(&NSString::from_str(RELOAD_LABEL));
            parent.addSubview(&button);
            button
        });

        let notice = AppKitNotice {
            parent,
            text: label,
            button,
        };
        notice.fit_to_parent();
        Ok(Box::new(notice))
    }

    impl AppKitNotice {
        fn frame(&self, (x, y, width, height): (f64, f64, f64, f64)) -> NSRect {
            // `layout` uses a top-left origin; AppKit views usually have a bottom-left one.
            let bounds = self.parent.bounds();
            let y = if self.parent.isFlipped() {
                y
            } else {
                bounds.size.height - y - height
            };
            NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
        }
    }

    impl Notice for AppKitNotice {
        fn fit_to_parent(&self) {
            let bounds = self.parent.bounds();
            let (text, button) =
                layout(bounds.size.width, bounds.size.height, self.button.is_some());
            self.text.setFrame(self.frame(text));
            if let (Some(view), Some(button)) = (&self.button, button) {
                view.setFrame(self.frame(button));
            }
        }

        fn set_visible(&self, visible: bool) {
            self.text.setHidden(!visible);
            if let Some(button) = &self.button {
                button.setHidden(!visible);
            }
        }

        fn reload_requested(&self) -> bool {
            let Some(button) = &self.button else {
                return false;
            };
            if button.state() != NSControlStateValueOn {
                return false;
            }
            button.setState(NSControlStateValueOff);
            true
        }
    }

    impl Drop for AppKitNotice {
        fn drop(&mut self) {
            self.text.removeFromSuperview();
            if let Some(button) = &self.button {
                button.removeFromSuperview();
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[path = "notice/x11.rs"]
mod platform;

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod platform {
    use super::*;

    /// Not a target platform; the editor's creation fails with the message instead.
    pub(super) fn show(
        _parent: &ParentWindowHandle,
        text: &str,
        _reload_button: bool,
    ) -> PluginResult<Box<dyn Notice>> {
        Err(PluginError::Message(text.to_string().into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layout_leaves_room_for_the_button() {
        let (text, button) = layout(400.0, 300.0, true);
        let button = button.expect("a button");
        assert_eq!(text, (24.0, 24.0, 352.0, 300.0 - 48.0 - 42.0));
        assert_eq!(button, (130.0, 300.0 - 24.0 - 30.0, 140.0, 30.0));
        assert!(
            text.1 + text.3 <= button.1,
            "the text ends above the button"
        );
        let (text, button) = layout(400.0, 300.0, false);
        assert!(button.is_none());
        assert_eq!(text.3, 252.0);
        let (text, button) = layout(10.0, 10.0, true);
        assert_eq!((text.2, text.3), (0.0, 0.0), "no negative sizes");
        assert_eq!(button.unwrap().2, 10.0);
    }
}
