//! `wxp` is a WebView integration crate based on [`wry`](https://github.com/tauri-apps/wry).
//! It provides bidirectional communication between Rust and JavaScript, primarily for building
//! CLAP/VST3 audio plugin GUIs with WebView technology.
//!
//! See the [README](https://github.com/novonotes/wxp) for usage and examples.
//!
//! ## Caveats
//!
//! - WebViews must be created and destroyed on the run loop thread.
//! - [`WxpWebView`] owns the native WebView lifetime and is intentionally not `Send`/`Sync`.
//! - [`WebViewDispatch`] is the cloneable, thread-safe handle for posting WebView operations.

#[cfg(feature = "webview")]
mod builder;
mod initialization;
pub mod keyboard;
mod page_load;
#[cfg(feature = "webview")]
mod web_context;
mod webview;
mod wxp_channel;
mod wxp_command;
mod wxp_webview;

// --------------------------------------------------
// Re-export wxp types
// --------------------------------------------------

#[cfg(feature = "webview")]
pub use builder::WxpWebViewBuilder;
pub use initialization::initialization_script;
pub use page_load::{PageLoadMonitor, PageLoadState};
#[cfg(feature = "webview")]
pub use web_context::WebContext;
#[cfg(feature = "webview")]
pub use webview::WxpWebView;
pub use webview::{RemoteWebView, WebViewDispatch, WebViewOperation};
pub use wxp_channel::Channel;
pub use wxp_channel::internals::{
    CHANNEL_ID_HEADER, CHANNEL_SCHEME, ChannelFetchResponse, respond_to_channel_fetch,
};
pub use wxp_command::setup::receive_ipc;
pub use wxp_command::{CommandContext, WxpCommandHandler};
pub use wxp_webview::error::{Error, Result};

/// [Freqlab Nova] A WebView's position and size inside its parent: wry's `Rect`, defined
/// here so it exists without wry (a [`RemoteWebView`] takes it too).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub position: dpi::Position,
    pub size: dpi::Size,
}

#[cfg(feature = "webview")]
impl From<Rect> for wry::Rect {
    fn from(rect: Rect) -> Self {
        Self {
            position: rect.position,
            size: rect.size,
        }
    }
}

/// [Freqlab Nova] The origin of a page served from custom scheme `scheme`, as the page sees
/// it: wry maps custom schemes to `http://<scheme>.localhost` on Windows (WebView2 only
/// intercepts http(s) there, and Chromium treats `*.localhost` as a secure context) and keeps
/// `<scheme>://localhost` elsewhere. Every URL Nova gives a page for a custom scheme is built
/// from this, so an `iframe`, `fetch` or content security policy never names a form the
/// platform doesn't use.
pub fn custom_scheme_origin(scheme: &str) -> String {
    if cfg!(any(windows, target_os = "android")) {
        format!("http://{scheme}.localhost")
    } else {
        format!("{scheme}://localhost")
    }
}
pub mod dpi {
    pub use dpi::{LogicalPosition, LogicalSize, PhysicalSize, Position, Size};
}
pub mod raw_window_handle {
    pub use raw_window_handle::{
        AppKitWindowHandle, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
        XcbWindowHandle,
    };
}
