//! A native message shown in the editor's place when the WebView can't show anything: no
//! usable WebView2 Runtime, a WebView that couldn't be created or didn't start, or one whose
//! processes keep dying. A page can't explain those (it needs the very process that failed),
//! so this is plain AppKit, Win32 or Xlib: a wrapped text and, where trying again can help, a
//! "Reload Editor" button.
//!
//! The button is a toggle the editor polls (`reload_requested`), so no Objective-C class or
//! window procedure is registered for it: nothing that two plugins in one host could collide
//! on, or that could outlive the plugin's binary.

use nova_plugin_api::{PluginError, PluginResult};

use nova_gui_host::ParentWindowHandle;
use nova_webview::{AUDIO_UNAFFECTED, WEBKITGTK_PACKAGES, WEBVIEW2_DOWNLOAD};

/// One native message, removed from the parent when dropped.
pub(crate) trait Notice {
    /// Fills the parent again after the host resized it.
    fn fit_to_parent(&self);
    fn set_visible(&self, visible: bool);
    /// Whether the Reload Editor button was clicked since the last call.
    fn reload_requested(&self) -> bool;
}

/// Shows notices; the session takes this as a parameter so its tests can record them.
pub(crate) trait NoticeFactory {
    fn show(
        &self,
        parent: &ParentWindowHandle,
        text: &str,
        reload_button: bool,
    ) -> PluginResult<Box<dyn Notice>>;
}

/// The platform's native controls.
pub(crate) struct NativeNotices;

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

/// Why the editor shows a notice instead of its page, and the text for it. Every text says
/// what happened, what to do, and that the audio is unaffected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EditorProblem {
    /// The WebView couldn't be created (WebView2, or the Linux editor helper).
    CreationFailed { detail: String },
    /// The WebView wasn't created after [`crate::session::CREATION_TIMEOUT`] (WebView2, or
    /// the Linux editor helper).
    CreationTimedOut,
    /// The browser process (WebView2), the editor helper (Linux) or the page's content
    /// process kept dying.
    KeepsStopping,
    /// macOS: the WebContent process ended before the page ever loaded, every time: what a
    /// sandboxed host without the network client entitlement does to WebKit.
    ContentProcessCantStart { host: String },
}

/// What to try when the WebView itself fails: repair WebView2 on Windows, reinstall
/// WebKitGTK on Linux. macOS's WebKit is part of the system, with nothing to repair, so
/// the steps there are the ones that clear a host's or a bundle's bad state.
fn repair_steps() -> String {
    if cfg!(target_os = "linux") {
        format!(
            "Reinstall WebKitGTK 4.1 with your distribution's package manager ({WEBKITGTK_PACKAGES})."
        )
    } else if cfg!(target_os = "macos") {
        "Restart the host. If the editor still doesn't start, reinstall the plug-in.".to_owned()
    } else {
        format!(
            "Repair the Microsoft Edge WebView2 Runtime: Settings > Apps > Installed apps > Microsoft Edge WebView2 Runtime > Modify > Repair (or reinstall it from {WEBVIEW2_DOWNLOAD}; use the Evergreen Standalone Installer on a computer without internet access)."
        )
    }
}

impl EditorProblem {
    pub(crate) fn message(&self, product: &str) -> String {
        let repair_steps = repair_steps();
        match self {
            Self::CreationFailed { detail } => format!(
                "{product} couldn't start its editor ({detail}).\n\n{repair_steps} Then click Reload Editor.\n\n{AUDIO_UNAFFECTED}"
            ),
            Self::CreationTimedOut => format!(
                "{product}'s editor didn't start within {} seconds.\n\n{} {repair_steps} Then click Reload Editor.\n\n{AUDIO_UNAFFECTED}",
                crate::session::CREATION_TIMEOUT.as_secs(),
                if cfg!(target_os = "linux") {
                    "The editor's helper process may be blocked, or WebKitGTK damaged."
                } else if cfg!(target_os = "macos") {
                    "The host may be busy, or blocking the editor."
                } else {
                    "The Microsoft Edge WebView2 Runtime may be blocked by a security tool or by a policy on this computer, or damaged."
                }
            ),
            Self::KeepsStopping => format!(
                "{product}'s editor stopped several times in a row, so it's paused here.\n\nClick Reload Editor to start it again. If this keeps happening, restart the host and update its graphics drivers{}.\n\n{AUDIO_UNAFFECTED}",
                if cfg!(windows) {
                    ", or repair the Microsoft Edge WebView2 Runtime (Settings > Apps > Installed apps > Microsoft Edge WebView2 Runtime > Modify > Repair)"
                } else {
                    ""
                }
            ),
            Self::ContentProcessCantStart { host } => format!(
                "{product}'s editor can't start inside {host}.\n\nmacOS stopped the web content process that draws it before the editor could load. Hosts that run plug-ins in an App Sandbox block it unless they allow outgoing network connections (com.apple.security.network.client), even for an editor that never goes online. Check for an update of {host}, or open {product} in another host.\n\n{AUDIO_UNAFFECTED}"
            ),
        }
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

    #[test]
    fn every_message_says_what_to_do_and_that_audio_is_fine() {
        let problems = [
            EditorProblem::CreationFailed {
                detail: "WebView2 controller creation failed: 0x80004005".into(),
            },
            EditorProblem::CreationTimedOut,
            EditorProblem::KeepsStopping,
            EditorProblem::ContentProcessCantStart {
                host: "GarageBand".into(),
            },
        ];
        for problem in problems {
            let message = problem.message("Nova Gain");
            assert!(message.starts_with("Nova Gain"), "{message}");
            assert!(message.contains(AUDIO_UNAFFECTED), "{message}");
        }
        let failed = EditorProblem::CreationFailed {
            detail: "0x80004005".into(),
        }
        .message("Nova Gain");
        let timed_out = EditorProblem::CreationTimedOut.message("Nova Gain");
        assert!(failed.contains("(0x80004005)"));
        assert!(timed_out.contains("within 10 seconds"));
        if cfg!(target_os = "linux") {
            assert!(failed.contains("libwebkit2gtk-4.1-0") && timed_out.contains("helper"));
        } else if cfg!(target_os = "macos") {
            // No runtime to repair: nothing may send a Mac user after WebView2.
            assert!(
                failed.contains("Restart the host") && failed.contains("reinstall the plug-in")
            );
            for message in [&failed, &timed_out] {
                assert!(!message.contains("WebView2") && !message.contains("WebKitGTK"));
            }
        } else {
            assert!(failed.contains("Modify > Repair") && timed_out.contains("policy"));
        }
        let sandboxed = EditorProblem::ContentProcessCantStart {
            host: "GarageBand".into(),
        }
        .message("Nova Gain");
        assert!(sandboxed.contains("inside GarageBand"));
        assert!(sandboxed.contains("com.apple.security.network.client"));
    }
}
