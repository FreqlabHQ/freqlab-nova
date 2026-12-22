//! The WebView editor for Nova plugins, on top of the format-neutral editor host
//! (`nova_gui_host`): the session that loads and supervises the page (bundle or dev server),
//! the notices shown when it can't, and the frontend runtime's resize and cursor commands.

mod bounds;
mod commands;
mod notice;
mod pointer;
mod quirks;
mod resize_drag;
mod session;

use std::time::Duration;

pub use commands::{register_native_cursor_bridge_commands, register_resize_commands};
pub use nova_gui_host::{GuiWindow, ParentWindowHandle};
pub use nova_webview;
pub use quirks::sets_page_cursors_natively;
pub use session::{
    CREATION_TIMEOUT, DEFAULT_PAGE_LOAD_TIMEOUT, FrontendSource, InitialData, WebViewSession,
    WebViewSessionConfig, webview_diagnostics,
};
pub use wxp::{PageLoadMonitor, PageLoadState};

/// How long after a WebView editor closes a new one may open: a child WebView must not be
/// made before the previous one's teardown has finished. See the editor host's
/// `reopen_delay` quirk.
pub const RECREATE_QUIET_PERIOD: Duration = Duration::from_millis(500);
