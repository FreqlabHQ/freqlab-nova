//! The Audio/MIDI settings page's WebView session, as every platform's settings window
//! hosts it: the page (`ui/settings.html`), its data folder apart from the plugin editor's,
//! and its commands answered from the app.

use std::rc::Rc;

use nova_plugin_api::{GuiSize, GuiSizeUnit, HostWindow};
use nova_webview::{AcceleratorDestination, KeyEventDestination, KeyboardRouting};
use nova_webview_editor::{FrontendSource, WebViewSession, WebViewSessionConfig};
use wxp::WxpCommandHandler;

use crate::settings_page::AppCall;

/// The page, built by `pnpm --filter nova-standalone-settings build`.
const PAGE: &str = include_str!("../../ui/settings.html");

/// The WebView's data folder name, apart from the plugin editor's.
const DATA_ID: &str = "com.freqlab.nova.standalone-settings";

/// The window's title.
pub(crate) const TITLE: &str = "Audio/MIDI Settings";

/// The window's content size, in points (macOS) or 96-DPI pixels (Windows).
pub(crate) const SIZE: GuiSize = GuiSize {
    width: 560,
    height: 640,
};

/// Sizes the page to `size`, its window's content now, when that differs from `sized`, the
/// size it was last given. A refusal is logged once, not again until the window resizes.
pub(crate) fn fit(session: &mut WebViewSession, sized: &mut Option<GuiSize>, size: GuiSize) {
    if *sized == Some(size) {
        return;
    }
    *sized = Some(size);
    if let Err(error) = session.set_size(size) {
        log::warn!(
            "the settings page didn't resize to {}x{}: {error}",
            size.width,
            size.height
        );
    }
}

/// The page's session in `parent`, `initial_size` in the platform's units, answering its
/// commands through `app`. Keys go to the page; accelerators to the window, whose menus
/// own them.
pub(crate) fn create(
    parent: HostWindow,
    initial_size: GuiSize,
    app: AppCall,
) -> Result<WebViewSession, String> {
    let parent = parent
        .try_into()
        .map_err(|error: nova_plugin_api::PluginError| error.to_string())?;
    let handler = Rc::new(WxpCommandHandler::new());
    crate::settings_page::register_commands(&handler, app);
    WebViewSession::create(
        WebViewSessionConfig {
            plugin_id: DATA_ID,
            initial_size,
            host_size_unit: GuiSizeUnit::PLATFORM,
            window: nova_webview_editor::GuiWindow::Embedded(parent),
            frontend: FrontendSource::Html { html: PAGE },
            devtools: cfg!(debug_assertions),
            product_name: TITLE,
            context_menu: false,
            allowed_origins: Vec::new(),
            image_origins: Vec::new(),
            schemes: Vec::new(),
            keyboard_routing: KeyboardRouting::new(
                KeyEventDestination::WebView,
                AcceleratorDestination::Parent,
            ),
            background: None,
            initial_data: None,
        },
        handler,
    )
    .map_err(|error| error.to_string())
}
