//! Windows' Audio/MIDI settings window, hosting the settings page's session
//! ([`super::super::settings_session`]). Made the first time it's shown, hidden (not
//! destroyed) when closed, so the page keeps its state; destroyed as the app quits.

use std::cell::RefCell;

use ::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::UI::HiDpi::GetDpiForWindow;
use ::windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, IsWindowVisible,
    SW_HIDE, SW_SHOW, SetForegroundWindow, ShowWindow, WINDOW_EX_STYLE, WM_CLOSE, WM_DPICHANGED,
    WM_KEYDOWN, WM_SYSKEYDOWN, WS_OVERLAPPEDWINDOW,
};
use ::windows::core::{HSTRING, w};
use nova_plugin_api::{GuiSize, HostWindow};
use nova_webview_editor::WebViewSession;

use super::super::settings_session::{self, SIZE, TITLE};

struct SettingsWindow {
    window: HWND,
    session: WebViewSession,
    /// The size the page was last given.
    sized: Option<GuiSize>,
}

thread_local! {
    static SETTINGS: RefCell<Option<SettingsWindow>> = const { RefCell::new(None) };
}

/// Shows the window, making it the first time.
pub(super) fn show() {
    SETTINGS.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return;
        };
        if slot.is_none() {
            match create() {
                Ok(created) => *slot = Some(created),
                Err(error) => {
                    log::error!("the settings window didn't open: {error}");
                    return;
                }
            }
        }
        if let Some(settings) = slot.as_mut() {
            if let Err(error) = settings.session.show() {
                log::warn!("the settings page didn't show: {error}");
            }
            // SAFETY: a window of this thread.
            unsafe {
                let _ = ShowWindow(settings.window, SW_SHOW);
                let _ = SetForegroundWindow(settings.window);
            }
        }
    });
}

/// Keeps the WebView supervised and sized while the window is shown; every tick.
pub(super) fn poll() {
    SETTINGS.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return;
        };
        let Some(settings) = slot.as_mut() else {
            return;
        };
        let mut client = RECT::default();
        // SAFETY: queries of a window of this thread.
        let visible = unsafe {
            IsWindowVisible(settings.window).as_bool()
                && GetClientRect(settings.window, &mut client).is_ok()
        };
        if !visible {
            return;
        }
        let size = GuiSize {
            width: (client.right - client.left).max(0) as u32,
            height: (client.bottom - client.top).max(0) as u32,
        };
        settings_session::fit(&mut settings.session, &mut settings.sized, size);
        settings.session.poll();
    });
}

/// Destroys the window and its WebView, as the app quits.
pub(super) fn close() {
    let Some(settings) =
        SETTINGS.with(|slot| slot.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
    else {
        return;
    };
    let SettingsWindow {
        window, session, ..
    } = settings;
    drop(session);
    // SAFETY: a window of this thread, destroyed once.
    if let Err(error) = unsafe { DestroyWindow(window) } {
        log::warn!("closing the settings window failed: {error}");
    }
}

fn create() -> Result<SettingsWindow, String> {
    let class = w!("NovaStandaloneSettings");
    super::register_class(class, procedure)?;
    // SAFETY: a registered class and a title; the window is destroyed in `close`.
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            &HSTRING::from(TITLE),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            SIZE.width as i32,
            SIZE.height as i32,
            None,
            None,
            GetModuleHandleW(None).ok().map(Into::into),
            None,
        )
    }
    .map_err(|error| error.to_string())?;
    // SIZE is at 96 DPI; the window's pixels are at its monitor's.
    // SAFETY: a window of this thread.
    let dpi = unsafe { GetDpiForWindow(window) }.max(96);
    let size = GuiSize {
        width: SIZE.width * dpi / 96,
        height: SIZE.height * dpi / 96,
    };
    super::set_client_size(window, size);
    super::place(window, None);
    let session = HostWindow::win32(window.0)
        .ok_or_else(|| "the settings window has no handle".to_string())
        .and_then(|parent| settings_session::create(parent, size, super::app_call));
    match session {
        Ok(session) => Ok(SettingsWindow {
            window,
            session,
            sized: None,
        }),
        Err(error) => {
            // SAFETY: the window just made, which nothing else holds.
            let _ = unsafe { DestroyWindow(window) };
            Err(error)
        }
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        // Closing hides: the page keeps its state for the next time.
        WM_CLOSE => {
            // SAFETY: a window of this thread.
            let _ = unsafe { ShowWindow(window, SW_HIDE) };
            LRESULT(0)
        }
        WM_DPICHANGED => {
            // SAFETY: WM_DPICHANGED's lparam is the suggested window rectangle.
            super::move_to(window, unsafe { *(lparam.0 as *const RECT) });
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN
            if super::forwarded_accelerator(window, message, wparam, lparam) =>
        {
            LRESULT(0)
        }
        // SAFETY: the default handling of this window's message.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}
