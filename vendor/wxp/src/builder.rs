use crate::initialization::get_initialization_scripts;
use crate::keyboard::{
    AcceleratorDestination, KeyEventDestination, KeyboardRouting, WebViewAcceleratorDelivery,
    apply_keyboard_routing,
};
use crate::page_load::PageLoadMonitor;
use crate::web_context::WebContext;
use crate::webview::WxpWebView;
use crate::wxp_channel::internals::setup_channel_protocol;
use crate::wxp_command::{WxpCommandHandler, setup::setup_invoke_handler_internal};
use crate::wxp_webview::error::Result;
use std::rc::Rc;
use wry::{WebViewBuilder, http::Response};

/// Builder for constructing a WebView instance.
///
/// Used in combination with [`WxpCommandHandler`] to configure bidirectional JavaScript ↔ Rust
/// communication. The Channel API (push notifications from Rust → JS) is always enabled.
///
/// [`build_as_child`](Self::build_as_child) must be called on the **main thread**.
///
/// ## Asset Serving Options
///
/// | Method | Use case |
/// |---|---|
/// | [`with_url`](Self::with_url) | Point directly to a Vite dev server during development |
/// | [`with_custom_scheme`](Self::with_custom_scheme) | Serve pre-built assets from a handler (for release builds) |
///
/// [Freqlab Nova] wxp's `with_serve_dir` and `with_serve_zip` are removed: Nova serves its
/// bundle through `with_custom_scheme` (nova_webview's asset server), so the zip and
/// mime_guess dependencies they needed are gone too.
///
/// # Basic Usage
///
/// ```no_run
/// use wxp::{WxpWebViewBuilder, WxpCommandHandler, WebContext};
/// use std::rc::Rc;
/// # fn example(window: &impl wxp::raw_window_handle::HasWindowHandle) -> Result<(), Box<dyn std::error::Error>> {
///
/// let mut web_context = WebContext::new(std::env::temp_dir().join("my-plugin"));
/// let handler = Rc::new(WxpCommandHandler::new());
/// let webview = WxpWebViewBuilder::new(&mut web_context)
///     .with_command_handler(handler)
///     .with_url("http://localhost:5173/")
///     .build_as_child(&window)?;
/// # Ok(())
/// # }
/// ```
pub struct WxpWebViewBuilder<'a> {
    builder: WebViewBuilder<'a>,
    command_handler: Option<Rc<WxpCommandHandler>>,
    keyboard_routing: KeyboardRouting,
    // [Freqlab Nova] Page origins allowed to send IPC. `None` keeps wxp's behaviour.
    ipc_origins: Option<Vec<String>>,
    // [Freqlab Nova] Called instead of reloading once the content process has ended more
    // often than `ReloadBudget` allows. `None` leaves a dead content process blank.
    on_recovery_exhausted: Option<Rc<dyn Fn()>>,
}

/// [Freqlab Nova] How often a page whose content process ended is reloaded: at most
/// `MAX_RELOADS` within `WINDOW`. Past that the recovery page replaces it, so a page that
/// crashes its process on load doesn't loop, while an editor that lives for days still
/// recovers from the occasional memory-pressure kill.
struct ReloadBudget {
    recent: std::collections::VecDeque<std::time::Instant>,
}

impl ReloadBudget {
    const MAX_RELOADS: usize = 3;
    const WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

    fn new() -> Self {
        Self {
            recent: std::collections::VecDeque::new(),
        }
    }

    /// Records a reload at `now` if the budget allows one.
    fn try_spend(&mut self, now: std::time::Instant) -> bool {
        while self
            .recent
            .front()
            .is_some_and(|at| now.duration_since(*at) >= Self::WINDOW)
        {
            self.recent.pop_front();
        }
        if self.recent.len() >= Self::MAX_RELOADS {
            return false;
        }
        self.recent.push_back(now);
        true
    }
}

impl<'a> WxpWebViewBuilder<'a> {
    /// Creates a new WebViewBuilder (channel feature is always enabled)
    ///
    /// # Arguments
    ///
    /// * `web_context` - Mutable reference to a wxp WebContext. In a plugin environment, typically
    ///   use `<system temp>/<plugin name>`.
    pub fn new(web_context: &'a mut WebContext) -> Self {
        // In plugin UIs, the first click on an inactive editor should still reach the WebView
        // so controls like knobs can start dragging immediately after window activation.
        let builder = WebViewBuilder::new_with_web_context(web_context.wry_context_mut())
            .with_accept_first_mouse(true)
            // [Freqlab Nova] A two-finger swipe must not navigate a plugin editor back.
            .with_back_forward_navigation_gestures(false);
        let builder = setup_channel_protocol(builder);

        Self {
            builder,
            command_handler: None,
            ipc_origins: None,
            on_recovery_exhausted: None,
            keyboard_routing: KeyboardRouting::new(
                KeyEventDestination::WebView,
                AcceleratorDestination::WebView(WebViewAcceleratorDelivery::PlatformDefault),
            ),
        }
    }

    /// Sets native keyboard routing policy for keys that should bypass the WebView.
    ///
    /// Plugin hosts commonly reserve a few global shortcuts while the WebView still needs normal
    /// key input. Keeping this policy in native code lets the original key event reach the host.
    pub fn with_keyboard_routing(mut self, routing: KeyboardRouting) -> Self {
        self.keyboard_routing = routing;
        self
    }

    /// [Freqlab Nova] Reloads the page when its content process ends (WebKit's WebContent
    /// process or WebView2's render process: crashed, killed for memory, or ended by the
    /// system), instead of leaving the view blank. Past three reloads a minute it calls
    /// `on_exhausted` instead, from the run loop, never from inside WebKit's or WebView2's
    /// callback; a page can't show anything without a content process, so the owner shows a
    /// native message there. The page starts from scratch, so it must fetch its state from
    /// Rust again on load (nova-core's `nova.hello` does).
    pub fn with_content_process_recovery(mut self, on_exhausted: impl Fn() + 'static) -> Self {
        self.on_recovery_exhausted = Some(Rc::new(on_exhausted));
        self
    }

    /// [Freqlab Nova] Windows: called when WebView2's browser process exits (crashed, killed,
    /// or ended by a runtime update or repair). The WebView is then closed for good; the owner
    /// must drop it and build a new one, from the run loop, not from inside the call. No
    /// effect on other platforms, where WebKit has no such process per app.
    pub fn with_on_browser_process_exit(mut self, handler: impl Fn() + 'static) -> Self {
        self.builder = windows_options::on_browser_process_exit(self.builder, handler);
        self
    }

    /// [Freqlab Nova] Windows: called with a description when WebView2 fails to create the
    /// WebView after `build_as_child` returned (after its own retries). Nothing will appear;
    /// the owner can show why. No effect on other platforms, where creation is synchronous
    /// and fails from `build_as_child`.
    pub fn with_on_creation_failed(mut self, handler: impl Fn(String) + 'static) -> Self {
        self.builder = windows_options::on_creation_failed(self.builder, handler);
        self
    }

    /// [Freqlab Nova] Whether files, links and text dragged in from other apps may be dropped
    /// on the page. Refusing keeps a dropped file or link from navigating the WebView away;
    /// drag and drop within the page works either way.
    // [Freqlab Nova] `mut` is unused where the builder has no external-drop setting (Linux).
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(unused_mut))]
    pub fn with_external_drops(mut self, allowed: bool) -> Self {
        #[cfg(target_os = "macos")]
        {
            use wry::WebViewBuilderExtMacos;
            self.builder = self.builder.with_external_drops(allowed);
        }
        #[cfg(windows)]
        {
            use wry::WebViewBuilderExtWindows;
            self.builder = self.builder.with_external_drops(allowed);
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        let _ = allowed;
        self
    }

    /// [Freqlab Nova] macOS: keeps the page's web storage (localStorage, IndexedDB, cookies,
    /// caches) in memory for this WebView only. WebKit otherwise stores it per host app, so
    /// every plug-in WebView in a DAW would share one store, partitioned only by origin. No
    /// effect elsewhere: WebView2 already keeps it in the WebView's own data folder.
    pub fn with_ephemeral_storage(mut self) -> Self {
        if cfg!(target_os = "macos") {
            self.builder = self.builder.with_incognito(true);
        }
        self
    }

    /// [Freqlab Nova] Windows: sends keyboard and mouse input through the host's message loop
    /// before WebView2 gets it, as a native child window's input would, so the host's
    /// accelerators see keys typed in the page. No effect on other platforms.
    pub fn with_host_input_processing(mut self, enabled: bool) -> Self {
        self.builder = windows_options::host_input_processing(self.builder, enabled);
        self
    }

    /// [Freqlab Nova] Windows: turns WebView2's browser shortcuts (F5 and Ctrl+R reload,
    /// Ctrl+F find, Ctrl+P print, caret browsing) on or off. Editing shortcuts (copy, paste,
    /// undo) keep working either way. No effect on other platforms.
    pub fn with_browser_accelerator_keys(mut self, enabled: bool) -> Self {
        self.builder = windows_options::browser_accelerator_keys(self.builder, enabled);
        self
    }

    /// [Freqlab Nova] Registers a custom scheme answered by `handler(method, path)`, which
    /// returns `(status, headers, body)`. The caller owns path resolution, MIME types and security
    /// headers.
    pub fn with_custom_scheme<F>(mut self, scheme: impl Into<String>, handler: F) -> Self
    where
        F: Fn(&str, &str) -> (u16, Vec<(String, String)>, std::borrow::Cow<'static, [u8]>)
            + 'static,
    {
        self.builder =
            self.builder
                .with_custom_protocol(scheme.into(), move |_webview, request| {
                    let (status, headers, body) =
                        handler(request.method().as_str(), request.uri().path());
                    let mut response = Response::builder().status(status);
                    for (name, value) in headers {
                        response = response.header(name, value);
                    }
                    response.body(body).unwrap_or_else(|_| {
                        Response::builder()
                            .status(500)
                            .body(std::borrow::Cow::Borrowed(&b""[..]))
                            .unwrap()
                    })
                });
        self
    }

    /// [Freqlab Nova] Accepts IPC (`invoke`) only from pages on these origins
    /// (`scheme://host[:port]`). Call before [`Self::with_command_handler`]. Without it, any
    /// page the WebView navigates to could call commands, because the IPC bridge is injected
    /// on every navigation.
    pub fn with_ipc_origins(mut self, origins: Vec<String>) -> Self {
        self.ipc_origins = Some(
            origins
                .iter()
                .map(|origin| crate::wxp_command::setup::origin_of(origin))
                .collect(),
        );
        self
    }

    /// [Freqlab Nova] Decides whether each top-level navigation may proceed.
    pub fn with_navigation_handler(mut self, handler: impl Fn(String) -> bool + 'static) -> Self {
        self.builder = self.builder.with_navigation_handler(handler);
        self
    }

    /// [Freqlab Nova] Refuses every request to open a new window (`window.open`,
    /// `target="_blank"`). Plugin editors have no window of their own to open.
    /// [Freqlab Nova] macOS: sees each drag from another app that is allowed in (see
    /// [`Self::with_external_drops`]) before the page does; returning false leaves it to the
    /// page. Not on Windows, where it would replace WebView2's own drop target and the
    /// page's drag and drop with it.
    #[cfg(target_os = "macos")]
    pub fn with_drag_drop_handler(
        mut self,
        handler: impl Fn(wry::DragDropEvent) -> bool + 'static,
    ) -> Self {
        self.builder = self.builder.with_drag_drop_handler(handler);
        self
    }

    /// [Freqlab Nova] Windows: called with the source URL and the paths of the files a message
    /// from the page carries (`chrome.webview.postMessageWithAdditionalObjects`, a drop's
    /// `File`s); such messages don't reach the command handler.
    #[cfg(windows)]
    pub fn with_message_files_handler(
        mut self,
        handler: impl Fn(String, Vec<std::path::PathBuf>) + 'static,
    ) -> Self {
        use wry::WebViewBuilderExtWindows;
        self.builder = self.builder.with_message_files_handler(handler);
        self
    }

    pub fn with_new_windows_blocked(mut self) -> Self {
        self.builder = self.builder.with_new_window_req_handler(|url, _| {
            log::warn!("blocked a new-window request for {url}");
            wry::NewWindowResponse::Deny
        });
        self
    }

    /// [Freqlab Nova] Adds a script that runs before the page's own scripts on every
    /// navigation. It runs before wxp's IPC scripts (added at build time), so it must not
    /// use `invoke` or `Channel`.
    pub fn with_initialization_script(mut self, script: impl Into<String>) -> Self {
        self.builder = self.builder.with_initialization_script(script.into());
        self
    }

    /// Sets the command handler.
    ///
    /// Used to register commands that can be called via `invoke()` from JavaScript.
    /// Register commands in advance with `WxpCommandHandler::register_sync` / `register_async`,
    /// then pass the handler to the builder with this method.
    pub fn with_command_handler(mut self, handler: Rc<WxpCommandHandler>) -> Self {
        // [Freqlab Nova] Passes the IPC origin allowlist, if any.
        let builder =
            setup_invoke_handler_internal(self.builder, handler.clone(), self.ipc_origins.clone());
        self.command_handler = Some(handler);
        Self {
            builder,
            command_handler: self.command_handler,
            keyboard_routing: self.keyboard_routing,
            ipc_origins: self.ipc_origins,
            on_recovery_exhausted: self.on_recovery_exhausted,
        }
    }

    /// Sets the URL for the WebView to load.
    ///
    /// In debug builds, specify the Vite dev server (e.g. `http://localhost:5173/`).
    /// In release builds, use this in combination with
    /// [`with_custom_scheme`](Self::with_custom_scheme) and specify a custom protocol URL
    /// (e.g. `my-plugin://localhost/`).
    pub fn with_url(self, url: impl Into<String>) -> Self {
        Self {
            builder: self.builder.with_url(url.into()),
            command_handler: self.command_handler,
            keyboard_routing: self.keyboard_routing,
            ipc_origins: self.ipc_origins,
            on_recovery_exhausted: self.on_recovery_exhausted,
        }
    }

    /// Directly sets the HTML to be displayed in the WebView.
    ///
    /// Use this when passing an HTML string directly instead of specifying a URL.
    /// Use [`with_url`](Self::with_url) to load from a URL.
    pub fn with_html(self, html: impl Into<String>) -> Self {
        Self {
            builder: self.builder.with_html(html.into()),
            command_handler: self.command_handler,
            keyboard_routing: self.keyboard_routing,
            ipc_origins: self.ipc_origins,
            on_recovery_exhausted: self.on_recovery_exhausted,
        }
    }

    /// Enables or disables the browser DevTools.
    ///
    /// In debug builds, setting this to `true` allows opening DevTools via right-click → "Inspect".
    pub fn with_devtools(self, devtools: bool) -> Self {
        Self {
            builder: self.builder.with_devtools(devtools),
            command_handler: self.command_handler,
            keyboard_routing: self.keyboard_routing,
            ipc_origins: self.ipc_origins,
            on_recovery_exhausted: self.on_recovery_exhausted,
        }
    }

    /// [Freqlab Nova] The background drawn before the page paints (RGBA; WebView2 takes
    /// only opaque or fully transparent colours).
    pub fn with_background_color(self, color: (u8, u8, u8, u8)) -> Self {
        Self {
            builder: self.builder.with_background_color(color),
            command_handler: self.command_handler,
            keyboard_routing: self.keyboard_routing,
            ipc_origins: self.ipc_origins,
            on_recovery_exhausted: self.on_recovery_exhausted,
        }
    }

    /// Sets the initial visibility of the WebView.
    ///
    /// Specifying `false` creates the WebView in a hidden state. To show it later,
    /// operate via [`WebViewDispatch`](crate::WebViewDispatch).
    pub fn with_visible(self, visible: bool) -> Self {
        Self {
            builder: self.builder.with_visible(visible),
            command_handler: self.command_handler,
            keyboard_routing: self.keyboard_routing,
            ipc_origins: self.ipc_origins,
            on_recovery_exhausted: self.on_recovery_exhausted,
        }
    }

    /// Sets the initial size and position of the WebView.
    ///
    /// Host or wrapper integrations should convert their native GUI size into a DPI-aware
    /// [`Rect`](crate::Rect) before passing it here.
    pub fn with_bounds(self, bounds: crate::Rect) -> Self {
        Self {
            builder: self.builder.with_bounds(bounds.into()),
            command_handler: self.command_handler,
            keyboard_routing: self.keyboard_routing,
            ipc_origins: self.ipc_origins,
            on_recovery_exhausted: self.on_recovery_exhausted,
        }
    }

    /// Builds the WebView as a child window
    ///
    /// # Lifetime Management
    ///
    /// The returned `WxpWebView` must be kept alive.
    /// When it is dropped, the WebView content disappears.
    pub fn build_as_child<W>(self, window: &W) -> Result<WxpWebView>
    where
        W: crate::raw_window_handle::HasWindowHandle,
    {
        // Apply initialization scripts
        let has_command_handler = self.command_handler.is_some();
        let initialization_script = get_initialization_scripts(has_command_handler);
        let page_load = PageLoadMonitor::new();
        let builder = self
            .builder
            .with_initialization_script(&initialization_script)
            .with_on_page_load_handler({
                let page_load = page_load.clone();
                move |event, _url| page_load.record(event)
            });
        // Filled once the WebView exists; the termination handler is registered before.
        let recovery_target = Rc::new(std::cell::RefCell::new(None::<crate::WebViewDispatch>));
        let builder = match self.on_recovery_exhausted {
            Some(on_exhausted) => with_content_process_handler(
                builder,
                content_process_recovery(recovery_target.clone(), on_exhausted),
            ),
            None => builder,
        };

        let webview = builder.build_as_child(window)?;
        let webview = WxpWebView::new(webview, page_load)?;
        recovery_target.replace(Some(webview.dispatch()));
        apply_keyboard_routing(&webview, self.keyboard_routing)?;
        let dispatch = webview.dispatch();

        if let Some(handler) = self.command_handler {
            // The handler gets a non-owning dispatch handle so command routing follows this WebView
            // without making the handler a hidden lifetime owner.
            handler.set_webview(dispatch);
        }

        Ok(webview)
    }
}

/// [Freqlab Nova] The handler run each time the page's content process ends: a reload, or
/// `on_exhausted` once the reloads are used up.
fn content_process_recovery(
    target: Rc<std::cell::RefCell<Option<crate::WebViewDispatch>>>,
    on_exhausted: Rc<dyn Fn()>,
) -> impl Fn() + 'static {
    let budget = std::cell::RefCell::new(ReloadBudget::new());
    move || {
        let Some(dispatch) = target.borrow().clone() else {
            return;
        };
        if !budget.borrow_mut().try_spend(std::time::Instant::now()) {
            log::error!("the editor's web content process keeps ending; giving up on reloads");
            // The owner decides what to show; it runs on this thread, so it may act at once
            // or defer. Not called once the editor has closed.
            if dispatch.is_alive() {
                on_exhausted();
            }
            return;
        }
        log::error!("the editor's web content process ended; reloading the page");
        // Deferred out of the termination callback: rebuilding from inside WebKit's or
        // WebView2's own callback can stall (Wails #6002). A dispatch handle refuses work
        // once the editor has closed, so a recovery racing teardown does nothing.
        let posted = novonotes_run_loop::RunLoop::post(move |_| {
            if let Err(error) = dispatch.post_reload() {
                log::warn!("couldn't reload the editor page: {error}");
            }
        });
        if posted.is_err() {
            log::warn!("couldn't schedule the editor page's reload");
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn with_content_process_handler<'a>(
    builder: WebViewBuilder<'a>,
    handler: impl Fn() + 'static,
) -> WebViewBuilder<'a> {
    use wry::WebViewBuilderExtDarwin;
    builder.with_on_web_content_process_terminate_handler(handler)
}

#[cfg(windows)]
fn with_content_process_handler<'a>(
    builder: WebViewBuilder<'a>,
    handler: impl Fn() + 'static,
) -> WebViewBuilder<'a> {
    use wry::WebViewBuilderExtWindows;
    builder.with_on_render_process_terminate_handler(handler)
}

#[cfg(test)]
mod reload_budget_tests {
    use super::ReloadBudget;
    use std::time::{Duration, Instant};

    #[test]
    fn three_reloads_a_minute_then_the_recovery_page() {
        let start = Instant::now();
        let mut budget = ReloadBudget::new();
        for second in [0, 1, 2] {
            assert!(budget.try_spend(start + Duration::from_secs(second)));
        }
        assert!(!budget.try_spend(start + Duration::from_secs(3)));
        assert!(
            !budget.try_spend(start + Duration::from_secs(59)),
            "a refused attempt doesn't count"
        );
        // A minute after the first, one reload is allowed again.
        assert!(budget.try_spend(start + Duration::from_secs(60)));
        assert!(!budget.try_spend(start + Duration::from_secs(60)));
    }
}

#[cfg(not(any(target_os = "macos", target_os = "ios", windows)))]
fn with_content_process_handler<'a>(
    builder: WebViewBuilder<'a>,
    _handler: impl Fn() + 'static,
) -> WebViewBuilder<'a> {
    builder
}

/// [Freqlab Nova] WebView2-only builder options; elsewhere they leave the builder alone.
mod windows_options {
    use wry::WebViewBuilder;

    #[cfg(windows)]
    pub(super) fn host_input_processing(
        builder: WebViewBuilder<'_>,
        enabled: bool,
    ) -> WebViewBuilder<'_> {
        use wry::WebViewBuilderExtWindows;
        builder.with_host_input_processing(enabled)
    }

    #[cfg(windows)]
    pub(super) fn on_browser_process_exit(
        builder: WebViewBuilder<'_>,
        handler: impl Fn() + 'static,
    ) -> WebViewBuilder<'_> {
        use wry::WebViewBuilderExtWindows;
        builder.with_on_browser_process_exit_handler(handler)
    }

    #[cfg(windows)]
    pub(super) fn on_creation_failed(
        builder: WebViewBuilder<'_>,
        handler: impl Fn(String) + 'static,
    ) -> WebViewBuilder<'_> {
        use wry::WebViewBuilderExtWindows;
        builder.with_on_creation_failed(handler)
    }

    #[cfg(not(windows))]
    pub(super) fn on_browser_process_exit(
        builder: WebViewBuilder<'_>,
        _handler: impl Fn() + 'static,
    ) -> WebViewBuilder<'_> {
        builder
    }

    #[cfg(not(windows))]
    pub(super) fn on_creation_failed(
        builder: WebViewBuilder<'_>,
        _handler: impl Fn(String) + 'static,
    ) -> WebViewBuilder<'_> {
        builder
    }

    #[cfg(windows)]
    pub(super) fn browser_accelerator_keys(
        builder: WebViewBuilder<'_>,
        enabled: bool,
    ) -> WebViewBuilder<'_> {
        use wry::WebViewBuilderExtWindows;
        builder.with_browser_accelerator_keys(enabled)
    }

    #[cfg(not(windows))]
    pub(super) fn host_input_processing(
        builder: WebViewBuilder<'_>,
        _enabled: bool,
    ) -> WebViewBuilder<'_> {
        builder
    }

    #[cfg(not(windows))]
    pub(super) fn browser_accelerator_keys(
        builder: WebViewBuilder<'_>,
        _enabled: bool,
    ) -> WebViewBuilder<'_> {
        builder
    }
}
