//! What the plugin and its editor helper say to each other: JSON headers on a
//! [`nova_ipc::Channel`], with bytes (scheme response bodies) in the payload and the UI
//! archive's shared memory attached to [`ToHelper::Open`].
//!
//! The helper ships inside the plugin it serves (`nova build` embeds it), so both sides are
//! always built from the same source; [`PROTOCOL_VERSION`] still guards a helper found
//! another way (`NOVA_WEBVIEW_HELPER` during development).

use std::io;
use std::os::fd::RawFd;
use std::path::PathBuf;

use nova_ipc::{Channel, Frame};
use serde::{Deserialize, Serialize};
use wxp::keyboard::KeyboardRouting;

use crate::{ContentSecurityPolicy, FileDialogRequest, NavigationPolicy};

/// The descriptor the helper finds the plugin's socket on.
pub use nova_gui_host::helper::HELPER_SOCKET_FD;

/// Bumped whenever a message changes shape.
pub const PROTOCOL_VERSION: u32 = 2;
/// The helper's first argument; the second is [`PROTOCOL_VERSION`].
pub const PROTOCOL_ARG: &str = "--nova-editor-protocol";

/// The helper's exit codes besides 0 (closed) and the dynamic loader's 127 (a library is
/// missing: `nova_gui_host::helper::HelperExit::LIBRARY_MISSING`).
pub mod exit {
    /// It speaks another protocol version.
    pub const PROTOCOL_MISMATCH: i32 = 3;
    /// GTK couldn't open the display.
    pub const NO_DISPLAY: i32 = 4;
    /// Its first message wasn't a usable [`super::ToHelper::Open`].
    pub const BAD_OPEN: i32 = 5;
}

/// Plugin to helper.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToHelper {
    /// The first message: what to show and where. With [`Page::Assets`] the archive's
    /// shared memory is attached.
    Open(Box<OpenEditor>),
    /// Runs framework-built JavaScript in the page.
    EvaluateScript(String),
    /// Replaces the page with inline HTML.
    LoadHtml(String),
    /// Reloads the current page.
    Reload,
    /// The WebView's size: physical pixels, or logical points at the current scale.
    SetSize {
        /// Width, in the unit `logical` picks.
        width: f64,
        /// Height, in the unit `logical` picks.
        height: f64,
        /// True: logical points, multiplied by the last [`ToHelper::SetScale`]; false:
        /// physical pixels.
        logical: bool,
    },
    /// The host's scale (physical pixels per logical point); the page is zoomed by it.
    SetScale(f64),
    /// Shows or hides the editor's window.
    SetVisible(bool),
    /// Gives keyboard focus back to the host's window.
    FocusParent,
    /// Where key events and accelerators go from now on.
    SetKeyboardRouting(KeyboardRouting),
    /// The answer to [`FromHelper::SchemeRequest`] `id`; the payload is the body.
    SchemeResponse {
        /// The request's id.
        id: u64,
        /// HTTP status code.
        status: u16,
        /// Response headers (name, value).
        headers: Vec<(String, String)>,
    },
    /// Shows a file dialog; the answer comes back as [`FromHelper::FileDialogResult`].
    ShowFileDialog {
        /// Chosen by the plugin; echoed in the result.
        id: u64,
        /// What to ask for.
        request: FileDialogRequest,
    },
    /// A floating editor's window title.
    SetTitle(String),
    /// Whether files dragged in from other apps may be dropped on the page (off at first).
    SetFileDrops(bool),
    /// Starts dragging these files out of the page to other apps, from the mouse button held
    /// now.
    StartFileDrag(Vec<String>),
}

/// Helper to plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FromHelper {
    /// The WebView exists and its window is in place.
    Ready {
        /// WebKitGTK's version, `major.minor.micro`, for the log.
        webkit_version: String,
    },
    /// The page started loading.
    PageLoadStarted,
    /// The page finished loading.
    PageLoadFinished,
    /// An `invoke()` message from the page, from the editor's own origin.
    Ipc(String),
    /// The page fetched from a scheme the plugin serves (`Open::forwarded_schemes`); answer
    /// with [`ToHelper::SchemeResponse`].
    SchemeRequest {
        /// Chosen by the helper; echoed in the response.
        id: u64,
        /// The scheme's name, without `:`.
        scheme: String,
        /// HTTP method (`GET`, `POST`, ...).
        method: String,
        /// The URL's path.
        path: String,
        /// Request headers (name, value).
        headers: Vec<(String, String)>,
    },
    /// The page's web process kept ending; the helper stopped reloading it.
    ContentProcessGaveUp,
    /// The paths the user picked in dialog `id` (empty: cancelled).
    FileDialogResult {
        /// The id from [`ToHelper::ShowFileDialog`].
        id: u64,
        /// The chosen paths.
        paths: Vec<String>,
    },
    /// The user closed a floating editor's window.
    WindowClosed,
    /// Files from another app were dropped on the page while drops were on: their paths.
    FilesDropped(Vec<String>),
    /// A line for the plugin's log.
    Log {
        /// Logged at this level.
        level: LogLevel,
        /// The line, without the `editor helper:` prefix the plugin adds.
        message: String,
    },
}

/// A [`FromHelper::Log`] line's level, mapped onto [`log::Level`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogLevel {
    /// [`log::Level::Error`].
    Error,
    /// [`log::Level::Warn`].
    Warn,
    /// [`log::Level::Info`].
    Info,
    /// [`log::Level::Debug`].
    Debug,
}

impl From<LogLevel> for log::Level {
    fn from(level: LogLevel) -> Self {
        match level {
            LogLevel::Error => Self::Error,
            LogLevel::Warn => Self::Warn,
            LogLevel::Info => Self::Info,
            LogLevel::Debug => Self::Debug,
        }
    }
}

/// Where the editor goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EditorWindow {
    /// Inside the host's X11 window `parent` (XEmbed).
    Embedded {
        /// The host's X11 window id.
        parent: u64,
    },
    /// In a window of the helper's own, kept above the host's X11 window `transient_for`
    /// when the host gave one.
    Floating {
        /// The window's title.
        title: String,
        /// The host's X11 window id to stay above, if any.
        transient_for: Option<u64>,
    },
}

/// What the WebView loads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Page {
    /// The editor bundle: a zip of `len` bytes in the attached shared memory, served from
    /// [`crate::ASSET_SCHEME`] with this policy.
    Assets {
        /// The archive's size in bytes (the shared memory may be larger).
        len: usize,
        /// The policy sent with the bundle's HTML.
        csp: ContentSecurityPolicy,
    },
    /// A development server's URL.
    Url(String),
    /// Inline HTML.
    Html(String),
}

/// Everything the helper needs to build the editor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenEditor {
    /// Embedded in the host's window, or floating.
    pub window: EditorWindow,
    /// The WebView's width in physical pixels.
    pub width: u32,
    /// The WebView's height in physical pixels.
    pub height: u32,
    /// The page's zoom (physical pixels per logical point) until [`ToHelper::SetScale`].
    pub scale: f64,
    /// Opaque RGB painted before the page draws; `None` leaves GTK's and WebKit's default.
    pub background: Option<(u8, u8, u8)>,
    /// Whether the WebKit inspector is available.
    pub devtools: bool,
    /// What to load.
    pub page: Page,
    /// The URLs the page may navigate to.
    pub navigation: NavigationPolicy,
    /// The only origin whose IPC is passed on.
    pub ipc_origin: String,
    /// Scripts run before the page's own, in order, on every navigation.
    pub init_scripts: Vec<String>,
    /// Custom schemes the plugin answers (signals, wxp's channel).
    pub forwarded_schemes: Vec<String>,
    /// Where key events and accelerators go at first.
    pub keyboard_routing: KeyboardRouting,
    /// Whether the window starts shown.
    pub visible: bool,
    /// The WebView's data folder (cache, local storage).
    pub data_directory: PathBuf,
}

/// Sends `message`, with `payload` and `fds`.
///
/// # Errors
///
/// - `message` can't be serialized.
/// - [`io::ErrorKind::InvalidInput`] when the header or payload is over the channel's size
///   limit, or there are too many `fds`.
/// - The channel is broken by an earlier partial send, or the socket write fails (the
///   helper has gone).
pub fn send<T: Serialize>(
    channel: &mut Channel,
    message: &T,
    payload: &[u8],
    fds: &[RawFd],
) -> io::Result<()> {
    channel.send(&encode(message)?, payload, fds)
}

/// `message` as a JSON header.
///
/// # Errors
///
/// Fails if `message` can't be serialized to JSON.
pub fn encode<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    serde_json::to_vec(message).map_err(io::Error::other)
}

/// The message in `frame`'s header.
///
/// # Errors
///
/// [`io::ErrorKind::InvalidData`] when the header isn't JSON for a `T`.
pub fn decode<T: for<'de> Deserialize<'de>>(frame: &Frame) -> io::Result<T> {
    serde_json::from_slice(&frame.header)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wxp::keyboard::{AcceleratorDestination, KeyEventDestination, WebViewAcceleratorDelivery};

    #[test]
    fn messages_survive_the_channel() {
        let (mut plugin, mut helper) = Channel::pair().unwrap();
        let open = ToHelper::Open(Box::new(OpenEditor {
            window: EditorWindow::Embedded { parent: 0x40_0001 },
            width: 800,
            height: 600,
            scale: 1.5,
            background: Some((21, 22, 28)),
            devtools: false,
            page: Page::Assets {
                len: 1024,
                csp: ContentSecurityPolicy::default(),
            },
            navigation: NavigationPolicy::new("nova-plugin://localhost", &[]),
            ipc_origin: "nova-plugin://localhost".into(),
            init_scripts: vec!["window.x = 1;".into()],
            forwarded_schemes: vec!["nova-signal".into()],
            keyboard_routing: KeyboardRouting::new(
                KeyEventDestination::Parent,
                AcceleratorDestination::WebView(WebViewAcceleratorDelivery::PlatformDefault),
            ),
            visible: true,
            data_directory: "/home/user/.local/share/gain/webview".into(),
        }));
        send(&mut plugin, &open, &[], &[]).unwrap();
        let frame = helper.recv(None).unwrap();
        assert_eq!(decode::<ToHelper>(&frame).unwrap(), open);

        let request = FromHelper::SchemeRequest {
            id: 7,
            scheme: "wxp-channel".into(),
            method: "GET".into(),
            path: "/fetch".into(),
            headers: vec![("X-Channel-Data-Id".into(), "3".into())],
        };
        send(&mut helper, &request, b"", &[]).unwrap();
        assert_eq!(
            decode::<FromHelper>(&plugin.recv(None).unwrap()).unwrap(),
            request
        );
    }
}
