//! macOS's Audio/MIDI settings window, hosting the settings page's session
//! ([`super::settings_session`]). Made the first time it's shown, then hidden and shown
//! again, so the page keeps its state.

use std::cell::RefCell;

use nova_plugin_api::{GuiSize, HostWindow};
use nova_webview_editor::WebViewSession;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use super::settings_session::{self, SIZE, TITLE};

struct SettingsWindow {
    window: Retained<NSWindow>,
    session: WebViewSession,
    /// The size the page was last given.
    sized: Option<GuiSize>,
}

thread_local! {
    static SETTINGS: RefCell<Option<SettingsWindow>> = const { RefCell::new(None) };
}

/// Shows the window, making it the first time.
pub(crate) fn show(mtm: MainThreadMarker) {
    SETTINGS.with(|slot| {
        // Borrowed already when the menu command arrives from inside a tick's nested
        // event loop: the window is shown by the next command instead.
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return;
        };
        if slot.is_none() {
            match create(mtm) {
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
            settings.window.makeKeyAndOrderFront(None);
        }
    });
}

/// Keeps the WebView supervised and sized while the window is shown; every tick.
pub(crate) fn poll() {
    SETTINGS.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return;
        };
        let Some(settings) = slot.as_mut() else {
            return;
        };
        if !settings.window.isVisible() {
            return;
        }
        if let Some(view) = settings.window.contentView() {
            let frame = view.frame();
            let size = GuiSize {
                width: frame.size.width.round() as u32,
                height: frame.size.height.round() as u32,
            };
            settings_session::fit(&mut settings.session, &mut settings.sized, size);
        }
        settings.session.poll();
    });
}

fn create(mtm: MainThreadMarker) -> Result<SettingsWindow, String> {
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let frame = NSRect::new(
        NSPoint::new(0.0, 0.0),
        NSSize::new(f64::from(SIZE.width), f64::from(SIZE.height)),
    );
    // SAFETY: a fresh window with a valid frame and style, kept (not released) on close.
    let window = unsafe {
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            style,
            NSBackingStoreType::Buffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        window
    };
    window.setTitle(&NSString::from_str(TITLE));
    window.center();
    let view = window
        .contentView()
        .ok_or("the window has no content view")?;
    let parent = HostWindow::cocoa(Retained::as_ptr(&view) as *mut _)
        .ok_or("the window has no content view")?;
    let session = settings_session::create(parent, SIZE, super::macos::app_call)?;
    Ok(SettingsWindow {
        window,
        session,
        sized: None,
    })
}
