//! Freqlab Nova WebView layer: the [`WebViewBackend`] trait, its backends, and the embedded
//! asset server.
//!
//! The WebView editor (`nova_webview_editor`) talks only to this trait, so replacing the
//! patched wry with another WebView library means writing one new backend, not
//! changing the host. Two backends exist: [`WryBackend`], the WebView in the plugin's own
//! process (WKWebView on macOS, WebView2 on Windows), and [`remote::HelperBackend`], the
//! WebView in a helper process (WebKitGTK on Linux, where the plugin links no GTK or
//! WebKit). The command and channel layer (vendored wxp) is shared by both.

pub mod assets;
pub mod diagnostics;
mod dialogs;
mod events;
#[cfg(unix)]
pub mod remote;
pub mod ui_archive;
#[cfg(not(target_os = "linux"))]
mod wry_backend;

use std::path::PathBuf;
use std::sync::Arc;

pub use assets::{
    ASSET_SCHEME, AssetResponse, AssetServer, AssetSource, ContentSecurityPolicy, NavigationPolicy,
    scheme_origin, url_origin,
};
pub use dialogs::{
    DialogAnswer, FileDialogFilter, FileDialogRequest, FileDialogs, PendingFileDialog,
};
pub use events::{WebViewEvent, WebViewEvents};
#[cfg(not(target_os = "linux"))]
pub use wry_backend::WryBackend;
pub use wxp::keyboard::{
    AcceleratorDestination, KeyEventDestination, KeyboardChord, KeyboardKey, KeyboardModifiers,
    KeyboardRouting, WebViewAcceleratorDelivery,
};
pub use wxp::raw_window_handle;
pub use wxp::{
    Channel, CommandContext, PageLoadMonitor, PageLoadState, WxpCommandHandler as CommandHandler,
};

/// Size of the WebView inside its parent view, at the parent's origin. macOS and Windows
/// take logical sizes; Linux (X11) takes physical pixels. The editor host decides.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WebViewBounds {
    /// Logical points (physical pixels divided by the host's scale).
    Logical {
        /// Width in logical points.
        width: f64,
        /// Height in logical points.
        height: f64,
    },
    /// Physical pixels.
    Physical {
        /// Width in physical pixels.
        width: u32,
        /// Height in physical pixels.
        height: u32,
    },
}

/// What the WebView loads.
#[derive(Clone)]
pub enum PageSource {
    /// The embedded bundle, served from [`ASSET_SCHEME`]. Release builds.
    Assets(AssetServer),
    /// A development server URL (debug builds only).
    Url(String),
    /// Inline HTML, used for the native fallback page.
    Html(String),
    /// A page shown while the development server at `url` isn't answering; it navigates to
    /// `url` once it is, and the editor loaded from there may use IPC (debug builds only).
    WaitingFor {
        /// The development server's URL.
        url: String,
        /// The waiting page.
        html: String,
    },
}

impl std::fmt::Debug for PageSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Assets(server) => f.debug_tuple("Assets").field(server).finish(),
            Self::Url(url) => f.debug_tuple("Url").field(url).finish(),
            Self::Html(html) => f.debug_struct("Html").field("len", &html.len()).finish(),
            Self::WaitingFor { url, html } => f
                .debug_struct("WaitingFor")
                .field("url", url)
                .field("html_len", &html.len())
                .finish(),
        }
    }
}

impl PageSource {
    /// The one origin whose pages may call the plugin (`invoke`). The bridge is injected
    /// on every navigation, so without this a page on an allowed external origin could
    /// call plugin commands.
    pub fn ipc_origin(&self) -> String {
        match self {
            Self::Assets(_) => scheme_origin(ASSET_SCHEME),
            Self::Url(url) | Self::WaitingFor { url, .. } => url.clone(),
            Self::Html(_) => "about:blank".to_string(),
        }
    }
}

/// Handler for an extra custom scheme, such as the signal fetch store.
pub type SchemeHandler = Arc<dyn Fn(&str, &str) -> AssetResponse + Send + Sync>;

/// Everything a backend needs to build a WebView. Cloned to build it again (after its
/// browser process died, or when the user asks for a reload).
#[derive(Clone)]
pub struct WebViewConfig {
    /// Writable per-plugin data folder (WebView2 user data on Windows).
    pub data_directory: PathBuf,
    /// The WebView's initial size.
    pub bounds: WebViewBounds,
    /// What it loads.
    pub source: PageSource,
    /// Whether the web inspector is available (debug builds).
    pub devtools: bool,
    /// When false, the browser context menu appears only on editable elements.
    pub context_menu: bool,
    /// The URLs the page may navigate to; everything else is refused.
    pub navigation: NavigationPolicy,
    /// Where key events and accelerators go at first.
    pub keyboard_routing: KeyboardRouting,
    /// The background painted before the page draws, opaque (WebView2 takes only opaque or
    /// fully transparent colours). `None` leaves the WebView's default (white).
    pub background: Option<(u8, u8, u8)>,
    /// Extra schemes (name, handler). Names must not clash with [`ASSET_SCHEME`].
    pub schemes: Vec<(String, SchemeHandler)>,
    /// Scripts run before the page's own scripts on every navigation. They run before the
    /// IPC bridge exists, so they must not call `invoke`.
    pub init_scripts: Vec<String>,
    /// Where the backend reports what the editor host must act on (see [`WebViewEvent`]).
    /// Each content process ending reloads the page; the event comes only when that keeps
    /// happening.
    pub events: WebViewEvents,
}

impl std::fmt::Debug for WebViewConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let schemes: Vec<&str> = self.schemes.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("WebViewConfig")
            .field("data_directory", &self.data_directory)
            .field("bounds", &self.bounds)
            .field("source", &self.source)
            .field("devtools", &self.devtools)
            .field("context_menu", &self.context_menu)
            .field("navigation", &self.navigation)
            .field("keyboard_routing", &self.keyboard_routing)
            .field("background", &self.background)
            .field("schemes", &schemes)
            .field("init_scripts", &self.init_scripts.len())
            .finish_non_exhaustive()
    }
}

/// Why a WebView couldn't be built or an operation on it failed; the message says what the
/// backend reported.
#[derive(Debug)]
#[non_exhaustive]
pub enum WebViewError {
    /// Building the WebView failed.
    Create(String),
    /// An operation on a WebView failed, usually because it is closed.
    Operation(String),
}

impl std::fmt::Display for WebViewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Create(message) => write!(f, "failed to create webview: {message}"),
            Self::Operation(message) => write!(f, "WebView operation failed: {message}"),
        }
    }
}

impl std::error::Error for WebViewError {}

/// The result of a WebView operation.
pub type WebViewResult<T> = Result<T, WebViewError>;

/// A thread-safe handle for posting work to a WebView from any thread. Posting only queues
/// the operation for the WebView's thread; success doesn't mean it has run. Once the
/// WebView is gone, posts fail.
///
/// # Errors
///
/// Each operation fails with [`WebViewError::Operation`] when the WebView is closed (for the
/// Linux helper: its process has gone) or the operation can't be queued.
pub trait WebViewDispatch: Send + Sync {
    /// Runs framework-built JavaScript in the editor page (signal batches, visibility).
    /// Callers must not pass strings that came from the page, the host or the user.
    ///
    /// # Errors
    ///
    /// See the [trait docs](WebViewDispatch#errors).
    fn eval(&self, script: String) -> WebViewResult<()>;
    /// Replaces the page with inline HTML (the native fallback page).
    ///
    /// # Errors
    ///
    /// See the [trait docs](WebViewDispatch#errors).
    fn load_html(&self, html: String) -> WebViewResult<()>;
    /// Gives keyboard focus back to the host's window.
    ///
    /// # Errors
    ///
    /// See the [trait docs](WebViewDispatch#errors).
    fn focus_parent(&self) -> WebViewResult<()>;
    /// Where key events and accelerators go from now on.
    ///
    /// # Errors
    ///
    /// See the [trait docs](WebViewDispatch#errors).
    fn set_keyboard_routing(&self, routing: KeyboardRouting) -> WebViewResult<()>;
    /// A boxed clone, posting to the same WebView (backs `Clone` for the box).
    fn clone_box(&self) -> Box<dyn WebViewDispatch>;
}

impl Clone for Box<dyn WebViewDispatch> {
    fn clone(&self) -> Self {
        self.clone_box()
    }
}

/// One live WebView, owned on the UI thread. Dropping it destroys the native view.
///
/// # Errors
///
/// Operations fail with [`WebViewError::Operation`] when the WebView is closed (for the
/// Linux helper: its process has gone) or the WebView library refuses them.
pub trait WebView {
    /// Resizes the WebView, at its parent's origin.
    ///
    /// # Errors
    ///
    /// See the [trait docs](WebView#errors).
    fn set_bounds(&self, bounds: WebViewBounds) -> WebViewResult<()>;
    /// Shows or hides the WebView.
    ///
    /// # Errors
    ///
    /// See the [trait docs](WebView#errors).
    fn set_visible(&self, visible: bool) -> WebViewResult<()>;
    /// The host's scale (physical pixels per logical point). Backends that size the page by
    /// its bounds alone ignore it; the helper zooms the page by it (X11 has no per-window
    /// scale).
    ///
    /// # Errors
    ///
    /// See the [trait docs](WebView#errors); the default never fails.
    fn set_scale(&self, _scale: f64) -> WebViewResult<()> {
        Ok(())
    }
    /// A handle for posting to this WebView from any thread.
    fn dispatch(&self) -> Box<dyn WebViewDispatch>;
    /// Follows the page's loads (started, finished).
    fn page_load(&self) -> PageLoadMonitor;
    /// File dialogs shown by the WebView's process, where the plugin's own can't show them
    /// (the helper's GTK on Linux). `None`: the editor shows its own (macOS, Windows).
    fn file_dialogs(&self) -> Option<std::rc::Rc<dyn FileDialogs>> {
        None
    }
    /// A floating editor's window title.
    ///
    /// # Errors
    ///
    /// See the [trait docs](WebView#errors); the default never fails.
    fn set_title(&self, _title: &str) -> WebViewResult<()> {
        Ok(())
    }
    /// Whether files dragged in from other apps may be dropped on the page (off at first). The
    /// page gets its usual drag events for them, and each drop's paths are reported
    /// ([`WebViewEvent::FilesDropped`]). Links and text from other apps stay refused where
    /// the backend can tell them apart.
    ///
    /// # Errors
    ///
    /// See the [trait docs](WebView#errors); the default (a backend without drops) never
    /// fails.
    fn set_file_drops(&self, _on: bool) -> WebViewResult<()> {
        Ok(())
    }
    /// Starts dragging the files at `paths` out of the page to other apps (a rendered sample
    /// onto a DAW's track), from the mouse press or drag being handled: call it while the
    /// page handles a `pointerdown`, `pointermove` or `dragstart` with the button held.
    ///
    /// # Errors
    ///
    /// [`WebViewError::Operation`] where the backend can't drag files out (the default), or
    /// no mouse button is held.
    fn start_file_drag(&self, _paths: &[std::path::PathBuf]) -> WebViewResult<()> {
        Err(WebViewError::Operation(
            "this WebView can't drag files out".into(),
        ))
    }
    /// Takes the WebView out of its parent view, keeping it and its page running hidden
    /// until [`Self::attach`]. An error where the backend can't (the default).
    ///
    /// # Errors
    ///
    /// [`WebViewError::Operation`] where the backend can't detach (all but macOS), or the
    /// WebView library refuses.
    fn detach(&self) -> WebViewResult<()> {
        Err(WebViewError::Operation(
            "this WebView can't leave its parent view".into(),
        ))
    }
    /// Puts a detached WebView into `parent`. Set its bounds afterwards: they are relative
    /// to the parent.
    ///
    /// # Errors
    ///
    /// [`WebViewError::Operation`] where the backend can't attach (all but macOS), or the
    /// WebView library refuses (`parent` isn't a usable view).
    fn attach(&self, _parent: &dyn raw_window_handle::HasWindowHandle) -> WebViewResult<()> {
        Err(WebViewError::Operation(
            "this WebView can't leave its parent view".into(),
        ))
    }
}

/// Creates WebViews attached to a host-provided parent view.
///
/// Platform behaviour every backend provides: navigation limited to
/// [`WebViewConfig::navigation`], new windows refused, files and links dragged in from other
/// apps refused (they would navigate the editor away; drag and drop inside the page still
/// works), and web storage kept away from other plugins in the same host.
pub trait WebViewBackend {
    /// Why this machine can't show a WebView (no runtime, or one too old), checked before
    /// [`Self::create`] so the editor can explain it natively instead of staying blank.
    fn unavailable(&self) -> Option<RuntimeProblem> {
        None
    }

    /// Builds a WebView inside `parent`, loading [`WebViewConfig::source`]. `commands`
    /// answers the page's `invoke()` calls.
    ///
    /// # Errors
    ///
    /// [`WebViewError::Create`] when `parent` has no usable handle (Linux: not an X11
    /// window), the WebView library or runtime can't be loaded, or the WebView (or the Linux
    /// helper process) can't be built. Some failures come only later, as
    /// [`WebViewEvent`]s.
    fn create(
        &self,
        parent: &dyn raw_window_handle::HasWindowHandle,
        config: WebViewConfig,
        commands: std::rc::Rc<CommandHandler>,
    ) -> WebViewResult<Box<dyn WebView>>;

    /// Creates a WebView in a window of its own (CLAP's floating editors). Only the Linux
    /// helper does; elsewhere editors embed.
    ///
    /// # Errors
    ///
    /// [`WebViewError::Create`] where the backend has no floating windows (the default),
    /// and for the same reasons as [`Self::create`].
    fn create_floating(
        &self,
        _window: FloatingWindow<'_>,
        _config: WebViewConfig,
        _commands: std::rc::Rc<CommandHandler>,
    ) -> WebViewResult<Box<dyn WebView>> {
        Err(WebViewError::Create(
            "this WebView can't open a window of its own".into(),
        ))
    }
}

/// A floating editor's window.
pub struct FloatingWindow<'a> {
    /// The window's title.
    pub title: &'a str,
    /// The host's window to stay above, when it gave one.
    pub transient_for: Option<&'a dyn raw_window_handle::HasWindowHandle>,
    /// Linux: the host asked for a Wayland window (CLAP's `wayland` API) rather than X11.
    pub wayland: bool,
}

impl std::fmt::Debug for FloatingWindow<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FloatingWindow")
            .field("title", &self.title)
            .field("transient_for", &self.transient_for.is_some())
            .field("wayland", &self.wayland)
            .finish()
    }
}

/// How often something that keeps dying is restarted without asking: at most `MAX` times
/// within `WINDOW`, so a WebView (or its process) that dies on start doesn't loop, while an
/// editor open for days still recovers from the occasional crash.
#[derive(Debug, Default)]
pub struct RestartBudget {
    recent: Vec<std::time::Instant>,
}

impl RestartBudget {
    /// Restarts allowed within [`Self::WINDOW`].
    pub const MAX: usize = 3;
    /// How far back restarts count against [`Self::MAX`].
    pub const WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

    /// Spends one restart at `now`, if the budget allows one; a refused attempt costs
    /// nothing.
    pub fn try_spend(&mut self, now: std::time::Instant) -> bool {
        self.recent
            .retain(|at| now.saturating_duration_since(*at) < Self::WINDOW);
        if self.recent.len() >= Self::MAX {
            return false;
        }
        self.recent.push(now);
        true
    }

    /// Forgets the restarts spent so far.
    pub fn reset(&mut self) {
        self.recent.clear();
    }
}

/// The oldest WebView2 Runtime the editor runs on: Chromium 97 is the first with
/// `'wasm-unsafe-eval'`, which the editor's content security policy relies on, and it's
/// past the Safari 15 language level editor bundles are built for.
pub const MIN_WEBVIEW2_RUNTIME: &str = "97.0.0.0";

pub use nova_gui_host::{AUDIO_UNAFFECTED, DEFAULT_BACKGROUND};

/// Where the WebView2 Runtime's installers are, for a notice.
pub const WEBVIEW2_DOWNLOAD: &str = "developer.microsoft.com/microsoft-edge/webview2";

/// The WebKitGTK 4.1 package on common Linux distributions, for a notice.
pub const WEBKITGTK_PACKAGES: &str =
    "libwebkit2gtk-4.1-0 on Debian and Ubuntu, webkit2gtk4.1 on Fedora, webkit2gtk-4.1 on Arch";

/// A WebView runtime the editor can't use.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RuntimeProblem {
    /// No runtime is installed (WebView2 on Windows).
    Missing,
    /// The installed runtime is older than the editor needs.
    TooOld {
        /// The installed version.
        found: String,
        /// The oldest version the editor runs on ([`MIN_WEBVIEW2_RUNTIME`]).
        minimum: &'static str,
    },
    /// Linux: the editor helper can't load WebKitGTK 4.1 or GTK 3 (not installed, or a
    /// host's sandbox without them, such as a Flatpak runtime).
    WebKitGtkMissing,
    /// Linux: no X11 display to embed the editor in (`DISPLAY` unset, or the helper
    /// couldn't open it).
    NoDisplay,
    /// Linux: the plugin was built without its editor helper, or it couldn't be started.
    HelperMissing {
        /// What went wrong, for the message.
        detail: String,
    },
}

impl RuntimeProblem {
    /// Checks a WebView2 Runtime version string (`None` or empty when none is installed).
    pub fn check_webview2(version: Option<&str>) -> Option<Self> {
        let Some(found) = version.map(str::trim).filter(|found| !found.is_empty()) else {
            return Some(Self::Missing);
        };
        version_is_older(found, MIN_WEBVIEW2_RUNTIME).then(|| Self::TooOld {
            found: found.to_string(),
            minimum: MIN_WEBVIEW2_RUNTIME,
        })
    }

    /// The text shown in the editor's place, for people who may be offline: what's wrong,
    /// how to fix it without a network installer, and that the audio isn't affected.
    pub fn message(&self, product: &str) -> String {
        let webview2_fix = format!(
            "Install or update it from Microsoft ({WEBVIEW2_DOWNLOAD}). \
On a computer without internet access, use the Evergreen Standalone Installer, \
which needs no download while it installs. Then close and reopen this editor."
        );
        match self {
            Self::Missing => format!(
                "{product} needs the Microsoft Edge WebView2 Runtime to show its editor, and it isn't installed.\n\n{webview2_fix}\n\n{AUDIO_UNAFFECTED}"
            ),
            Self::TooOld { found, minimum } => format!(
                "{product} needs the Microsoft Edge WebView2 Runtime {minimum} or newer to show its editor; this computer has {found}.\n\n{webview2_fix}\n\n{AUDIO_UNAFFECTED}"
            ),
            Self::WebKitGtkMissing => format!(
                "{product} needs WebKitGTK 4.1 and GTK 3 to show its editor, and they couldn't be loaded.\n\n\
Install them with your distribution's package manager: {WEBKITGTK_PACKAGES}. A host installed as a Flatpak (Bitwig Studio from \
Flathub, for one) runs plug-ins without them; use the host's .deb or .tar.gz build instead. Then \
close and reopen this editor.\n\n{AUDIO_UNAFFECTED}"
            ),
            Self::NoDisplay => format!(
                "{product} can show its editor only on an X11 display, and this host has none (DISPLAY isn't set). \
On a Wayland desktop, run the host under XWayland.\n\n{AUDIO_UNAFFECTED}"
            ),
            Self::HelperMissing { detail } => format!(
                "{product}'s editor couldn't start ({detail}).\n\n\
The plug-in may be damaged: reinstall it. Then close and reopen this editor.\n\n{AUDIO_UNAFFECTED}"
            ),
        }
    }
}

/// Whether dotted version `found` is older than `minimum`, comparing numbers field by
/// field. A field that isn't a number counts as 0.
fn version_is_older(found: &str, minimum: &str) -> bool {
    let fields = |version: &str| -> Vec<u64> {
        version
            .split('.')
            .map(|field| field.trim().parse().unwrap_or(0))
            .collect()
    };
    let (found, minimum) = (fields(found), fields(minimum));
    let length = found.len().max(minimum.len());
    let at = |fields: &[u64], index: usize| fields.get(index).copied().unwrap_or(0);
    (0..length)
        .map(|index| at(&found, index).cmp(&at(&minimum, index)))
        .find(|order| order.is_ne())
        .is_some_and(|order| order.is_lt())
}

/// The scripts every editor page runs before its own, in order: the service-worker guard,
/// the context-menu guard where the menu is off, then the plugin's.
pub(crate) fn page_init_scripts(context_menu: bool, plugin: Vec<String>) -> Vec<String> {
    let mut scripts = vec![SERVICE_WORKER_GUARD_SCRIPT.to_string()];
    if !context_menu {
        scripts.push(CONTEXT_MENU_GUARD_SCRIPT.to_string());
    }
    scripts.extend(plugin);
    scripts
}

/// Script that blocks the context menu outside editable fields (release builds).
const CONTEXT_MENU_GUARD_SCRIPT: &str = r#"(function(){
  window.addEventListener("contextmenu", function (event) {
    var t = event.target;
    if (t && t.closest && t.closest("input, textarea, [contenteditable=''], [contenteditable='true']")) return;
    event.preventDefault();
  }, { capture: true });
})();"#;

/// Script that refuses service worker registration. A service worker would outlive the
/// editor in the WebView's data folder and could serve a stale UI after the plugin updates;
/// the editor's assets are already served from the plugin binary, offline.
const SERVICE_WORKER_GUARD_SCRIPT: &str = r#"(function(){
  var container = navigator.serviceWorker;
  if (!container) return;
  try {
    Object.defineProperty(container, "register", {
      value: function () {
        return Promise.reject(new DOMException("Service workers are disabled in plugin editors.", "SecurityError"));
      },
    });
  } catch (_) {}
})();"#;

/// Escapes text for an HTML element body or a quoted attribute value.
pub fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

/// The native fallback page shown when the editor bundle never loads. Both inputs are
/// HTML-escaped here.
pub fn fallback_page(product: &str, detail: &str) -> String {
    format!(
        "<!doctype html><meta charset=utf-8><title>{product}</title>\
<body style=\"margin:0;display:grid;place-items:center;height:100vh;background:#{red:02x}{green:02x}{blue:02x};\
color:#d8d9e3;font:13px -apple-system,system-ui,sans-serif\"><div style=\"max-width:80%\">\
<p style=\"font-weight:600\">{product}: the editor couldn't load.</p>\
<p style=\"color:#8a8ea6\">{AUDIO_UNAFFECTED} \
Close and reopen the editor to try again.</p>\
<pre style=\"white-space:pre-wrap;color:#8a8ea6;font-size:11px\">{detail}</pre></div>",
        product = escape_html(product),
        detail = escape_html(detail),
        red = DEFAULT_BACKGROUND.0,
        green = DEFAULT_BACKGROUND.1,
        blue = DEFAULT_BACKGROUND.2,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webview2_runtime_versions_are_checked_against_the_minimum() {
        assert_eq!(
            RuntimeProblem::check_webview2(None),
            Some(RuntimeProblem::Missing)
        );
        assert_eq!(
            RuntimeProblem::check_webview2(Some("  ")),
            Some(RuntimeProblem::Missing),
            "the loader reports an empty version when nothing is installed"
        );
        assert_eq!(RuntimeProblem::check_webview2(Some("131.0.2903.70")), None);
        assert_eq!(RuntimeProblem::check_webview2(Some("97.0.1072.54")), None);
        assert_eq!(
            RuntimeProblem::check_webview2(Some("96.0.1054.62")),
            Some(RuntimeProblem::TooOld {
                found: "96.0.1054.62".into(),
                minimum: MIN_WEBVIEW2_RUNTIME
            })
        );
    }

    #[test]
    fn restarts_are_limited_per_minute() {
        let start = std::time::Instant::now();
        let mut budget = RestartBudget::default();
        for second in [0, 1, 2] {
            assert!(budget.try_spend(start + std::time::Duration::from_secs(second)));
        }
        assert!(!budget.try_spend(start + std::time::Duration::from_secs(30)));
        assert!(budget.try_spend(start + std::time::Duration::from_secs(60)));
    }

    #[test]
    fn versions_compare_field_by_field() {
        assert!(version_is_older("96.0.1054.62", "97.0.0.0"));
        assert!(version_is_older("97.0.1072", "97.0.1072.1"));
        assert!(!version_is_older("97.0.1072.0", "97.0.1072"));
        assert!(
            !version_is_older("100.0.0.0", "97.0.0.0"),
            "numeric, not lexical"
        );
        assert!(!version_is_older("97.0.0.0", "97.0.0.0"));
    }

    #[test]
    fn the_runtime_message_explains_an_offline_fix() {
        let message = RuntimeProblem::Missing.message("Nova Gain");
        assert!(message.starts_with("Nova Gain needs the Microsoft Edge WebView2 Runtime"));
        for problem in [
            RuntimeProblem::WebKitGtkMissing,
            RuntimeProblem::NoDisplay,
            RuntimeProblem::HelperMissing {
                detail: "no such file".into(),
            },
        ] {
            let message = problem.message("Nova Gain");
            assert!(message.starts_with("Nova Gain"), "{message}");
            assert!(message.ends_with("unaffected."), "{message}");
        }
        assert!(
            RuntimeProblem::WebKitGtkMissing
                .message("Nova Gain")
                .contains("libwebkit2gtk-4.1-0")
        );
        assert!(message.contains("Evergreen Standalone Installer"));
        assert!(message.contains("unaffected"));
        let old = RuntimeProblem::TooOld {
            found: "90.0.818.66".into(),
            minimum: MIN_WEBVIEW2_RUNTIME,
        }
        .message("Nova Gain");
        assert!(old.contains("97.0.0.0 or newer") && old.contains("90.0.818.66"));
    }

    #[test]
    fn fallback_page_escapes_its_inputs() {
        let page = fallback_page("<Gain>", "error: <script>alert(1)</script>");
        assert!(page.contains("&lt;Gain&gt;"));
        assert!(!page.contains("<script>alert"));
    }
}
