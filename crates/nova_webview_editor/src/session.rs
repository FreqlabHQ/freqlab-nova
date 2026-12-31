//! The editor's WebView session. Release bundles are served by the asset server under a
//! content security policy; navigation and new windows are restricted; WebView data lives
//! in the per-user local data folder. The session supervises the WebView: a page that
//! doesn't load gets a fallback page, a WebView that can't be created or keeps dying gets a
//! native notice with a Reload Editor button, and a WebView2 browser process that exits is
//! replaced by a new WebView.

use std::rc::Rc;
use std::time::{Duration, Instant};

use nova_plugin_api::{GuiSize, GuiSizeUnit, PluginError, PluginResult};
#[cfg(not(target_os = "linux"))]
use nova_webview::WryBackend;
use nova_webview::{
    ASSET_SCHEME, AssetServer, AssetSource, ContentSecurityPolicy, FileDialogs, KeyboardRouting,
    NavigationPolicy, PageLoadMonitor, PageLoadState, PageSource, RestartBudget, SchemeHandler,
    WebView, WebViewBackend, WebViewConfig, WebViewDispatch, WebViewEvent, WebViewEvents,
    fallback_page, scheme_origin, url_origin,
};
use wxp::{WxpCommandHandler, dpi::LogicalSize};

use crate::bounds;
use crate::notice::{EditorProblem, NativeNotices, Notice, NoticeFactory};
use crate::quirks;
use nova_gui_host::{DpiConverter, GuiWindow};
use nova_plugin_api::GuiApi;
use nova_webview::FloatingWindow;
use nova_webview::raw_window_handle::HasWindowHandle;

mod data_dir;
mod dev_server;

use data_dir::webview_data_dir;
use dev_server::{ProbeOutcome, dev_server_waiting_html, probe_frontend_url};

const URL_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
/// How long the editor page may take to finish loading before the fallback page replaces it.
pub const DEFAULT_PAGE_LOAD_TIMEOUT: Duration = Duration::from_secs(8);

/// What the WebView loads. Release builds embed the bundle (`Bundle`), served from the
/// `nova-plugin` scheme; debug builds may load a local development server (`Url`).
#[non_exhaustive]
pub enum FrontendSource {
    /// Inline HTML, loaded as `about:blank`.
    Html {
        /// The whole page.
        html: &'static str,
    },
    /// A development server. Probed first: while nothing answers there, a waiting page
    /// shows and navigates to it once it does.
    Url {
        /// The server's URL.
        url: &'static str,
    },
    /// A zip of the built UI (`src-gui/dist`), embedded with `include_bytes!`.
    Bundle {
        /// The zip's bytes.
        bytes: &'static [u8],
    },
}

impl std::fmt::Debug for FrontendSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Html { html } => f.debug_struct("Html").field("len", &html.len()).finish(),
            Self::Url { url } => f.debug_struct("Url").field("url", url).finish(),
            Self::Bundle { bytes } => f.debug_struct("Bundle").field("len", &bytes.len()).finish(),
        }
    }
}

/// What a [`WebViewSession`] is created from.
///
/// On Windows, browser storage is further isolated by DPI awareness, so it must not hold
/// state shared across hosts. Sizes arrive already within the editor's limits: the
/// controller's layout applies them (at the host's and the user's scale).
pub struct WebViewSessionConfig {
    /// The plugin's reverse-DNS ID, as in its descriptor; names its WebView data folder.
    pub plugin_id: &'static str,
    /// The editor's size, in `host_size_unit`.
    pub initial_size: GuiSize,
    /// Whether the host counts physical pixels or logical points.
    pub host_size_unit: GuiSizeUnit,
    /// Where the editor goes: the host's view, or a window of its own (floating).
    pub window: GuiWindow,
    /// What the WebView loads.
    pub frontend: FrontendSource,
    /// Whether the web inspector is available (debug builds).
    pub devtools: bool,
    /// Shown in the fallback page and logs.
    pub product_name: &'static str,
    /// Release builds pass `false`: the context menu then appears only on
    /// editable fields.
    pub context_menu: bool,
    /// Extra origins the page may connect to or navigate to.
    pub allowed_origins: Vec<String>,
    /// Extra origins the page may load images from (`img-src`).
    pub image_origins: Vec<String>,
    /// Extra custom schemes, such as the signal fetch store.
    pub schemes: Vec<(String, SchemeHandler)>,
    /// Initial native keyboard routing.
    pub keyboard_routing: KeyboardRouting,
    /// The WebView's background before the page draws (no white flash).
    pub background: Option<(u8, u8, u8)>,
    /// What the page's first frame shows: read each time the WebView is built, and set as
    /// `window.__novaInitialData` before the page's own scripts run, on pages from the
    /// editor's own origin only, so an allowed external page never sees the plugin's state.
    /// `None` sets nothing.
    pub initial_data: Option<InitialData>,
}

impl std::fmt::Debug for WebViewSessionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let schemes: Vec<&str> = self.schemes.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("WebViewSessionConfig")
            .field("plugin_id", &self.plugin_id)
            .field("initial_size", &self.initial_size)
            .field("host_size_unit", &self.host_size_unit)
            .field("window", &self.window)
            .field("frontend", &self.frontend)
            .field("devtools", &self.devtools)
            .field("product_name", &self.product_name)
            .field("context_menu", &self.context_menu)
            .field("allowed_origins", &self.allowed_origins)
            .field("image_origins", &self.image_origins)
            .field("schemes", &schemes)
            .field("keyboard_routing", &self.keyboard_routing)
            .field("background", &self.background)
            .field("initial_data", &self.initial_data.is_some())
            .finish()
    }
}

/// Reads the page's initial data (see [`WebViewSessionConfig::initial_data`]).
pub type InitialData = Box<dyn Fn() -> serde_json::Value>;

/// An editor's WebView, held by a product runtime.
///
/// It owns the native WebView, its bounds at the host's scale, showing and hiding, the
/// WebContext's drop order, and the WebView's supervision ([`Self::poll`]). Timers, state
/// sync, command registration and parameter notification stay with the product runtime, so
/// each editor picks its own sync strategy.
pub struct WebViewSession {
    // The backend's WebView owns its context and tears both down in order.
    web_view: Option<Box<dyn WebView>>,
    /// Shown instead of the WebView when it can't show anything.
    notice: Option<Box<dyn Notice>>,
    page_load: Option<PageLoadMonitor>,
    supervision: Supervision,
    backend: Rc<dyn WebViewBackend>,
    notices: Rc<dyn NoticeFactory>,
    /// Where the editor is: the host's view or a window of its own; `None` while detached
    /// ([`Self::detach`]), when the host's view may be gone.
    window: Option<GuiWindow>,
    /// Called when the user closes a floating editor's window.
    on_window_closed: Option<Box<dyn Fn()>>,
    /// Files from other apps may be dropped on the page (`set_file_drops`), kept for a
    /// rebuilt WebView.
    file_drops: bool,
    on_files_dropped: Option<Box<dyn Fn(Vec<std::path::PathBuf>)>>,
    /// What the WebView is built from, again after its browser process died or on Reload.
    webview_config: WebViewConfig,
    initial_data: Option<InitialData>,
    /// The origin the editor page loads from (`url_origin` form).
    page_origin: String,
    events: WebViewEvents,
    product_name: &'static str,
    command_handler: Rc<WxpCommandHandler>,
    visible: bool,
    host_size: GuiSize,
    logical_size: LogicalSize<f64>,
    dpi_converter: DpiConverter,
}

impl std::fmt::Debug for WebViewSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebViewSession")
            .field("product_name", &self.product_name)
            .field("has_web_view", &self.web_view.is_some())
            .field("has_notice", &self.notice.is_some())
            .field("window", &self.window)
            .field("page_origin", &self.page_origin)
            .field("visible", &self.visible)
            .field("host_size", &self.host_size)
            .field("logical_size", &self.logical_size)
            .field("dpi_converter", &self.dpi_converter)
            .finish_non_exhaustive()
    }
}

/// How long WebView2 may take to create the WebView (it continues asynchronously after
/// `create` returns) before the editor says it didn't start. A cold start is a second or
/// two; ten is well past that.
pub const CREATION_TIMEOUT: Duration = Duration::from_secs(10);

/// The state behind [`WebViewSession::poll`].
struct Supervision {
    created_at: Instant,
    /// The page-load watch is over for this WebView (loaded, or the fallback was shown).
    load_settled: bool,
    /// Some page has finished loading since this WebView was created.
    ever_loaded: bool,
    rebuilds: RestartBudget,
    page_load_timeout: Duration,
}

impl WebViewSession {
    /// Creates the session on the in-process WebView (macOS, Windows). On Linux the WebView
    /// runs in a helper: [`Self::create_with_backend`] with `nova_webview`'s
    /// `remote::HelperBackend`.
    ///
    /// # Errors
    ///
    /// See [`Self::create_with_backend`].
    #[cfg(not(target_os = "linux"))]
    pub fn create(
        config: WebViewSessionConfig,
        command_handler: Rc<WxpCommandHandler>,
    ) -> PluginResult<Self> {
        Self::create_with_backend(config, command_handler, Rc::new(WryBackend))
    }

    /// Creates the session on a specific [`WebViewBackend`]. A runtime the backend reports
    /// unusable gets a native notice in the host's view instead of the WebView.
    ///
    /// # Errors
    ///
    /// [`PluginError::Message`] when:
    /// - the WebView data folder can't be found or created (on Linux, a shared
    ///   temporary folder that isn't this user's alone);
    /// - a [`FrontendSource::Bundle`] isn't a readable archive;
    /// - the backend can't build the WebView;
    /// - the runtime is unusable and the notice can't be shown (a floating editor has no
    ///   host view to show it in).
    pub fn create_with_backend(
        config: WebViewSessionConfig,
        command_handler: Rc<WxpCommandHandler>,
        backend: Rc<dyn WebViewBackend>,
    ) -> PluginResult<Self> {
        Self::create_with(config, command_handler, backend, Rc::new(NativeNotices))
    }

    fn create_with(
        config: WebViewSessionConfig,
        command_handler: Rc<WxpCommandHandler>,
        backend: Rc<dyn WebViewBackend>,
        notices: Rc<dyn NoticeFactory>,
    ) -> PluginResult<Self> {
        log::debug!(
            "creating {}'s WebView session at {}x{}",
            config.plugin_id,
            config.initial_size.width,
            config.initial_size.height
        );

        let dpi_converter = DpiConverter::with_host_size_unit(1.0, config.host_size_unit);
        // Convert initial bounds here so product runtimes never need host- or
        // platform-specific DPI branches.
        let host_size = config.initial_size;
        let logical_size = dpi_converter.gui_size_to_logical(host_size);
        let bounds = bounds::webview_bounds(&dpi_converter, logical_size);

        let data_dir = webview_data_dir(config.plugin_id)?;
        std::fs::create_dir_all(&data_dir).map_err(|error| {
            PluginError::Message(
                format!(
                    "failed to create GUI data directory {}: {error}",
                    data_dir.display()
                )
                .into(),
            )
        })?;
        log::debug!("using GUI data directory: {}", data_dir.display());

        let csp = ContentSecurityPolicy {
            allowed_origins: config.allowed_origins.clone(),
            image_origins: config.image_origins.clone(),
        };
        let (source, page_origin) = frontend_source(
            config.frontend,
            &csp,
            config.product_name,
            config.background,
        )?;
        let events = WebViewEvents::default();
        let webview_config = WebViewConfig {
            data_directory: data_dir,
            bounds,
            source,
            devtools: config.devtools,
            context_menu: config.context_menu,
            navigation: NavigationPolicy::new(&page_origin, &config.allowed_origins),
            keyboard_routing: config.keyboard_routing,
            background: config.background,
            schemes: config.schemes,
            // Made by `build_webview`, from `initial_data` at that moment.
            init_scripts: Vec::new(),
            events: events.clone(),
        };

        let mut session = Self {
            web_view: None,
            notice: None,
            page_load: None,
            supervision: Supervision {
                created_at: Instant::now(),
                load_settled: false,
                ever_loaded: false,
                rebuilds: RestartBudget::default(),
                page_load_timeout: DEFAULT_PAGE_LOAD_TIMEOUT,
            },
            backend,
            notices,
            window: Some(config.window),
            on_window_closed: None,
            file_drops: false,
            on_files_dropped: None,
            webview_config,
            initial_data: config.initial_data,
            page_origin: url_origin(&page_origin),
            events,
            product_name: config.product_name,
            command_handler,
            visible: true,
            host_size,
            logical_size,
            dpi_converter,
        };
        session.start()?;
        Ok(session)
    }

    /// Builds the WebView, or shows why it can't be. Fails only when not even a notice can
    /// be shown.
    fn start(&mut self) -> PluginResult<()> {
        if let Some(problem) = self.backend.unavailable() {
            log::error!(
                "{}: no usable WebView runtime ({problem:?})\n{}",
                self.product_name,
                self.diagnostics()
            );
            return self.show_notice(&problem.message(self.product_name));
        }
        self.build_webview()
    }

    fn build_webview(&mut self) -> PluginResult<()> {
        let Some(window) = &self.window else {
            return Err(PluginError::Message("the editor is detached".into()));
        };
        // The old WebView goes first: its controller closes and its environment is released
        // before the new one asks for one.
        self.web_view = None;
        self.page_load = None;
        self.events.take();
        let mut config = self.webview_config.clone();
        config.bounds = bounds::webview_bounds(&self.dpi_converter, self.logical_size);
        config.init_scripts.extend(
            self.initial_data
                .as_ref()
                .map(|data| initial_data_script(&self.page_origin, &data())),
        );
        let commands = self.command_handler.clone();
        let webview = match window {
            GuiWindow::Embedded(parent) => self.backend.create(parent, config, commands),
            GuiWindow::Floating {
                title,
                transient_for,
                api,
            } => self.backend.create_floating(
                FloatingWindow {
                    title,
                    transient_for: transient_for
                        .as_ref()
                        .map(|window| window as &dyn HasWindowHandle),
                    wayland: *api == GuiApi::Wayland,
                },
                config,
                commands,
            ),
        }
        .map_err(|error| {
            log::error!("failed to build the WebView: {error}");
            PluginError::Message("failed to build the WebView".into())
        })?;
        if !self.visible
            && let Err(error) = webview.set_visible(false)
        {
            // It still works; it shows before the host asks.
            log::warn!("the new WebView refused to hide: {error}");
        }
        if self.file_drops
            && let Err(error) = webview.set_file_drops(true)
        {
            log::warn!("the new WebView refused file drops: {error}");
        }
        self.page_load = Some(webview.page_load());
        self.web_view = Some(webview);
        self.notice = None;
        self.supervision.created_at = Instant::now();
        self.supervision.load_settled = false;
        self.supervision.ever_loaded = false;
        Ok(())
    }

    /// Replaces the WebView with a native notice saying why, with a Reload Editor button.
    fn show_problem(&mut self, problem: EditorProblem) {
        self.replace_with_notice(&problem.message(self.product_name));
    }

    fn replace_with_notice(&mut self, text: &str) {
        self.web_view = None;
        self.page_load = None;
        if let Err(error) = self.show_notice(text) {
            log::error!(
                "{}: couldn't show the editor notice: {error}",
                self.product_name
            );
        }
    }

    fn show_notice(&mut self, text: &str) -> PluginResult<()> {
        self.notice = None;
        // A floating editor has no window of the host's to show it in; its log says why.
        let Some(GuiWindow::Embedded(parent)) = &self.window else {
            return Err(PluginError::Message(text.to_string().into()));
        };
        let notice = self.notices.show(parent, text, true)?;
        notice.set_visible(self.visible);
        self.notice = Some(notice);
        Ok(())
    }

    /// The WebView diagnostics report for this editor's data folder.
    fn diagnostics(&self) -> String {
        nova_webview::diagnostics::Report::collect(Some(&self.webview_config.data_directory))
            .render()
    }

    /// Supervises the WebView; call it from a UI-thread timer while the editor is shown. It
    /// acts on what the backend reported (never from inside the backend's own callbacks),
    /// watches the page load, and handles the notice's Reload Editor button.
    pub fn poll(&mut self) {
        let now = Instant::now();
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| notice.reload_requested())
        {
            log::info!("{}: reloading the editor on request", self.product_name);
            self.supervision.rebuilds.reset();
            if let Err(error) = self.start() {
                log::error!("{}: the editor didn't reload: {error}", self.product_name);
                self.show_problem(EditorProblem::CreationFailed {
                    detail: error.to_string(),
                });
            }
            return;
        }

        for event in self.events.take() {
            if self.web_view.is_none() {
                break;
            }
            self.handle(event, now);
        }
        self.watch_page_load(now);
    }

    fn handle(&mut self, event: WebViewEvent, now: Instant) {
        match event {
            WebViewEvent::BrowserProcessExited => {
                if self.supervision.rebuilds.try_spend(now) {
                    log::warn!(
                        "{}: the WebView's browser process exited; building a new WebView",
                        self.product_name
                    );
                    if let Err(error) = self.build_webview() {
                        self.show_problem(EditorProblem::CreationFailed {
                            detail: error.to_string(),
                        });
                    }
                } else {
                    log::error!(
                        "{}: the WebView's browser process keeps exiting; showing the reload notice",
                        self.product_name
                    );
                    self.show_problem(EditorProblem::KeepsStopping);
                }
            }
            WebViewEvent::ContentProcessGaveUp => {
                let problem = if cfg!(target_os = "macos") && !self.supervision.ever_loaded {
                    EditorProblem::ContentProcessCantStart { host: host_name() }
                } else {
                    EditorProblem::KeepsStopping
                };
                log::error!("{}: {problem:?}", self.product_name);
                self.show_problem(problem);
            }
            WebViewEvent::CreationFailed(detail) => {
                log::error!("{}: {detail}\n{}", self.product_name, self.diagnostics());
                self.show_problem(EditorProblem::CreationFailed { detail });
            }
            WebViewEvent::WindowClosed => {
                if let Some(closed) = &self.on_window_closed {
                    closed();
                }
            }
            WebViewEvent::FilesDropped(paths) => {
                if let Some(dropped) = &self.on_files_dropped {
                    dropped(paths);
                }
            }
            WebViewEvent::RuntimeUnavailable(problem) => {
                log::error!(
                    "{}: no usable WebView runtime ({problem:?})\n{}",
                    self.product_name,
                    self.diagnostics()
                );
                self.replace_with_notice(&problem.message(self.product_name));
            }
            // `WebViewEvent` may gain events; one this session doesn't know asks nothing
            // of it.
            other => log::debug!("{}: unhandled WebView event {other:?}", self.product_name),
        }
    }

    /// The page-load watch. A page that started but didn't finish within the page-load
    /// timeout gets the fallback page. Where the backend creates the WebView after `create`
    /// returned (WebView2), a page that never even started means the WebView never came up:
    /// past [`CREATION_TIMEOUT`] that gets the native notice, since no page can show.
    fn watch_page_load(&mut self, now: Instant) {
        if self.supervision.load_settled {
            return;
        }
        let Some(state) = self.page_load.as_ref().map(PageLoadMonitor::state) else {
            return;
        };
        let elapsed = now.saturating_duration_since(self.supervision.created_at);
        match state {
            PageLoadState::Finished => {
                self.supervision.load_settled = true;
                self.supervision.ever_loaded = true;
            }
            PageLoadState::NotStarted if CREATION_IS_ASYNCHRONOUS => {
                if elapsed >= CREATION_TIMEOUT {
                    self.supervision.load_settled = true;
                    log::error!(
                        "{}: the WebView wasn't created within {}s\n{}",
                        self.product_name,
                        CREATION_TIMEOUT.as_secs(),
                        self.diagnostics()
                    );
                    self.show_problem(EditorProblem::CreationTimedOut);
                }
            }
            _ if elapsed >= self.supervision.page_load_timeout => {
                self.supervision.load_settled = true;
                let detail = format!("The editor page didn't finish loading (state: {state:?}).");
                log::error!("{}: {detail} Showing the fallback page.", self.product_name);
                if let Some(dispatch) = self.dispatch()
                    && let Err(error) =
                        dispatch.load_html(fallback_page(self.product_name, &detail))
                {
                    log::error!("failed to show the fallback page: {error}");
                }
            }
            _ => {}
        }
    }

    /// Thread-safe handle for posting work to this WebView.
    pub fn dispatch(&self) -> Option<Box<dyn WebViewDispatch>> {
        self.web_view.as_ref().map(|webview| webview.dispatch())
    }

    /// Called when the user closes a floating editor's window (the host should hear it:
    /// CLAP `gui.closed`).
    pub fn on_window_closed(&mut self, closed: impl Fn() + 'static) {
        self.on_window_closed = Some(Box::new(closed));
    }

    /// Called with the paths of the files dropped on the page from other apps, while drops
    /// are on ([`Self::set_file_drops`]).
    pub fn on_files_dropped(&mut self, dropped: impl Fn(Vec<std::path::PathBuf>) + 'static) {
        self.on_files_dropped = Some(Box::new(dropped));
    }

    /// Starts dragging the files at `paths` out of the page to other apps, from the mouse
    /// button held now.
    ///
    /// # Errors
    ///
    /// [`PluginError::Message`] when there's no WebView, the backend can't drag files out, or
    /// no button is held.
    pub fn start_file_drag(&self, paths: &[std::path::PathBuf]) -> PluginResult<()> {
        let web_view = self
            .web_view
            .as_ref()
            .ok_or_else(|| PluginError::Message("no WebView to drag from".into()))?;
        web_view
            .start_file_drag(paths)
            .map_err(|error| PluginError::Message(format!("can't drag the files: {error}").into()))
    }

    /// Whether files dragged in from other apps may be dropped on the page (off at first),
    /// for this WebView and any built after it.
    ///
    /// # Errors
    ///
    /// [`PluginError::Message`] when the WebView refuses (it is closed).
    pub fn set_file_drops(&mut self, on: bool) -> PluginResult<()> {
        self.file_drops = on;
        match &self.web_view {
            Some(web_view) => web_view.set_file_drops(on).map_err(|error| {
                PluginError::Message(format!("failed to set file drops: {error}").into())
            }),
            None => Ok(()),
        }
    }

    /// A floating editor's window title.
    ///
    /// # Errors
    ///
    /// [`PluginError::Message`] when the WebView refuses it (it is closed).
    pub fn set_title(&mut self, title: &str) -> PluginResult<()> {
        if let Some(web_view) = &self.web_view {
            web_view.set_title(title).map_err(|error| {
                PluginError::Message(format!("failed to set the window title: {error}").into())
            })?;
        }
        Ok(())
    }

    /// File dialogs shown by the WebView's process (`None` where the editor shows its own).
    pub fn file_dialogs(&self) -> Option<Rc<dyn FileDialogs>> {
        self.web_view
            .as_ref()
            .and_then(|webview| webview.file_dialogs())
    }

    /// The host's scale (physical pixels per logical point); the WebView's bounds are
    /// reapplied at it.
    ///
    /// # Errors
    ///
    /// [`PluginError::Message`] when the WebView refuses the scale or the new bounds (it is
    /// closed).
    pub fn set_scale(&mut self, scale: f64) -> PluginResult<()> {
        log::debug!("the WebView's scale is now {scale}");
        self.dpi_converter.set_scale(scale);
        if let Some(web_view) = &self.web_view {
            web_view.set_scale(scale).map_err(|error| {
                PluginError::Message(format!("failed to scale webview: {error}").into())
            })?;
        }
        // Hosts may not send set_size after a scale change, so the bounds are reapplied
        // here at the new scale (physical on Linux, logical elsewhere).
        self.logical_size = self.dpi_converter.gui_size_to_logical(self.host_size);
        self.apply_bounds()
    }

    /// The host resized the editor to `size`, in the host's unit; the notice is refitted
    /// and the WebView resized.
    ///
    /// # Errors
    ///
    /// [`PluginError::Message`] when the WebView refuses the bounds (it is closed).
    pub fn set_size(&mut self, size: GuiSize) -> PluginResult<()> {
        self.host_size = size;
        self.logical_size = self.dpi_converter.gui_size_to_logical(self.host_size);
        log::debug!(
            "the WebView's size is now {}x{} ({}x{} logical)",
            size.width,
            size.height,
            self.logical_size.width,
            self.logical_size.height
        );
        self.apply_bounds()
    }

    /// Returns a handle for reading how far the page has loaded (`None` without a WebView).
    pub fn page_load_monitor(&self) -> Option<PageLoadMonitor> {
        self.page_load.clone()
    }

    /// Takes the editor out of the host's view and keeps its page running, hidden, for
    /// [`Self::attach`]: the host closed the editor and the plugin keeps it. Fails, leaving
    /// it where it is, for a floating editor, one showing a notice instead of its page,
    /// and where the WebView can't leave its parent (Windows and Linux).
    ///
    /// # Errors
    ///
    /// [`PluginError::Message`] in the cases above, or when the WebView library refuses.
    pub fn detach(&mut self) -> PluginResult<()> {
        let (Some(GuiWindow::Embedded(_)), Some(web_view)) = (&self.window, &self.web_view) else {
            return Err(PluginError::Message(
                "only an embedded editor showing its page can be detached".into(),
            ));
        };
        web_view.detach().map_err(|error| {
            PluginError::Message(format!("failed to detach the WebView: {error}").into())
        })?;
        // The host may free its view as soon as its call returns.
        self.window = None;
        Ok(())
    }

    /// Puts a detached editor into the host's view `window`, at the session's bounds.
    ///
    /// # Errors
    ///
    /// [`PluginError::Message`] when the editor isn't detached, `window` isn't an embedding
    /// view, or the WebView can't go into it or take its bounds.
    pub fn attach(&mut self, window: GuiWindow) -> PluginResult<()> {
        let (None, GuiWindow::Embedded(parent), Some(web_view)) =
            (&self.window, &window, &self.web_view)
        else {
            return Err(PluginError::Message(
                "only a detached editor can be attached, to an embedding view".into(),
            ));
        };
        web_view.attach(parent).map_err(|error| {
            PluginError::Message(format!("failed to attach the WebView: {error}").into())
        })?;
        self.window = Some(window);
        self.apply_bounds()
    }

    /// Shows the WebView, or the notice in its place.
    ///
    /// # Errors
    ///
    /// [`PluginError::Message`] when the WebView refuses (it is closed).
    pub fn show(&mut self) -> PluginResult<()> {
        self.visible = true;
        if let Some(notice) = &self.notice {
            notice.set_visible(true);
        }
        if let Some(web_view) = &self.web_view {
            web_view.set_visible(true).map_err(|error| {
                PluginError::Message(format!("failed to show webview: {error}").into())
            })?;
        }
        Ok(())
    }

    /// Hides the WebView and the notice; the page keeps running.
    ///
    /// # Errors
    ///
    /// [`PluginError::Message`] when the WebView refuses (it is closed).
    pub fn hide(&mut self) -> PluginResult<()> {
        self.visible = false;
        if let Some(notice) = &self.notice {
            notice.set_visible(false);
        }
        if let Some(web_view) = &self.web_view {
            web_view.set_visible(false).map_err(|error| {
                PluginError::Message(format!("failed to hide webview: {error}").into())
            })?;
        }
        Ok(())
    }

    fn apply_bounds(&self) -> PluginResult<()> {
        if let Some(notice) = &self.notice {
            notice.fit_to_parent();
        }
        if let Some(web_view) = &self.web_view {
            // `set_bounds` posts through the WebView's dispatch, the path command handlers and
            // close handling use: direct access could keep a closing WebView's native owner
            // alive.
            web_view
                .set_bounds(bounds::webview_bounds(
                    &self.dpi_converter,
                    self.logical_size,
                ))
                .map_err(|error| {
                    PluginError::Message(format!("failed to resize webview: {error}").into())
                })?;
        }
        Ok(())
    }
}

impl Drop for WebViewSession {
    fn drop(&mut self) {
        // Before the notice and the command handler: the WebView's controller closes here,
        // deterministically, and its environment is released with the last editor.
        self.web_view = None;
        self.notice = None;
    }
}

/// Whether the backend creates the native WebView after `create` returns: WebView2 does
/// (wry never pumps messages to wait for it), and so does the Linux helper (it starts GTK
/// and WebKit in its own process); WKWebView doesn't.
const CREATION_IS_ASYNCHRONOUS: bool = cfg!(any(windows, target_os = "linux"));

/// The script that sets `window.__novaInitialData` to `data` before the page's own scripts
/// run, on pages from `origin` only: the editor may navigate to allowed external origins,
/// which must not see the plugin's state.
fn initial_data_script(origin: &str, data: &serde_json::Value) -> String {
    // JSON is a JavaScript expression (ES2019 took in U+2028 and U+2029), and both values
    // are encoded here, so nothing in them can end the statement.
    format!(
        "if (location.origin === {origin}) window.__novaInitialData = {data};",
        origin = serde_json::Value::from(origin),
    )
}

/// What the WebView loads, and the page's origin.
fn frontend_source(
    frontend: FrontendSource,
    csp: &ContentSecurityPolicy,
    product_name: &str,
    background: Option<(u8, u8, u8)>,
) -> PluginResult<(PageSource, String)> {
    Ok(match frontend {
        FrontendSource::Html { html } => (
            PageSource::Html(html.to_string()),
            "about:blank".to_string(),
        ),
        FrontendSource::Url { url } => {
            log::debug!("the editor page loads from {url}");
            // Usually a dev server. Probed before navigating, so a failed connection shows
            // the plugin's own page rather than whatever blank page the host's WebView makes
            // of it.
            match probe_frontend_url(url, URL_PROBE_TIMEOUT) {
                Ok(ProbeOutcome::Reachable) | Ok(ProbeOutcome::Skipped) => {
                    (PageSource::Url(url.to_string()), url.to_string())
                }
                Err(error) => {
                    log::warn!(
                        "nothing answers at {url} yet ({}: {}); the editor waits for it",
                        error.target,
                        error.error
                    );
                    let html = dev_server_waiting_html(url, &error, product_name, background);
                    // The page's origin stays the dev server's, so the navigation it makes
                    // once the server answers is allowed, and so is that editor's IPC.
                    (
                        PageSource::WaitingFor {
                            url: url.to_string(),
                            html,
                        },
                        url.to_string(),
                    )
                }
            }
        }
        FrontendSource::Bundle { bytes } => {
            let server = AssetServer::new(AssetSource::Zip(bytes), csp).map_err(|error| {
                log::error!("editor bundle is unreadable: {error}");
                PluginError::Message("failed to serve GUI assets".into())
            })?;
            (PageSource::Assets(server), scheme_origin(ASSET_SCHEME))
        }
    })
}

/// The WebView diagnostics report (runtime, data folder, policies) for `plugin_id`'s editor
/// in this host, as `nova.webview.diagnostics` returns it.
pub fn webview_diagnostics(plugin_id: &str) -> String {
    let folder = webview_data_dir(plugin_id).ok();
    nova_webview::diagnostics::Report::collect(folder.as_deref()).render()
}

/// The host as people know it, for messages: its executable's name, or the apps behind a
/// hosting process ([`quirks::apps_behind_hosting_process`]).
fn host_name() -> String {
    let stem = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    host_display_name(&stem)
}

fn host_display_name(executable_stem: &str) -> String {
    if let Some(apps) = quirks::apps_behind_hosting_process(executable_stem) {
        apps.to_string()
    } else if executable_stem.is_empty() {
        "this host".to_string()
    } else {
        executable_stem.to_string()
    }
}

#[cfg(test)]
mod tests;
