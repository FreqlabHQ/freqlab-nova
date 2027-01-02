#[cfg(feature = "webview")]
use novonotes_run_loop::{RunLoop, RunLoopGuard};
#[cfg(feature = "webview")]
use send_wrapper::SendWrapper;
#[cfg(feature = "webview")]
use std::cell::RefCell;
#[cfg(feature = "webview")]
use std::marker::PhantomData;
#[cfg(feature = "webview")]
use std::rc::Rc;
use std::sync::Arc;
#[cfg(feature = "webview")]
use std::sync::Weak;
#[cfg(feature = "webview")]
use wry::WebView;

#[cfg(feature = "webview")]
use crate::Error;
use crate::keyboard::KeyboardRouting;
#[cfg(feature = "webview")]
use crate::page_load::PageLoadMonitor;
use crate::{Rect, Result};

/// UI-thread owner of a native WebView.
///
/// `WxpWebView` owns the native WebView lifetime and is intentionally `!Send + !Sync`.
/// Cloneable, cross-thread operations are exposed through [`WebViewDispatch`].
#[cfg(feature = "webview")]
pub struct WxpWebView {
    // The native WebView still lives behind SendWrapper because WebViewDispatch must be able to
    // carry a weak handle across threads. Direct access remains confined to this module.
    inner: Arc<SendWrapper<RefCell<WebView>>>,
    page_load: PageLoadMonitor,
    // Keep the process-wide run loop bound while the native WebView exists. Field order is
    // intentional: `inner` must be dropped before this guard releases the run loop binding.
    _run_loop_guard: RunLoopGuard,
    // Keep the owner !Send + !Sync so native WebView lifetime never moves away from the UI thread.
    _not_send_sync: PhantomData<Rc<()>>,
}

/// Thread-safe handle for posting operations to a [`WxpWebView`], or to a
/// [`RemoteWebView`].
///
/// This handle does not keep the WebView alive. If the owner has been dropped, post methods return
/// [`Error::WebViewClosed`]. A successful post means the operation was accepted for dispatch, not
/// that the native WebView operation has completed. The native WebView stays private so callers can
/// keep this handle across threads without gaining direct access to the UI-thread-only object.
///
/// The API is intentionally post/enqueue based instead of blocking for completion. Plugin hosts can
/// call plugin code while also waiting on their UI thread, so a send-and-wait WebView API would make
/// host-driven deadlocks easy to create.
#[derive(Clone)]
pub struct WebViewDispatch {
    target: Target,
}

#[derive(Clone)]
enum Target {
    // Weak ownership keeps this handle Send + Sync without making it a hidden lifetime owner.
    #[cfg(feature = "webview")]
    Native(Weak<SendWrapper<RefCell<WebView>>>),
    Remote(Arc<dyn RemoteWebView>),
}

/// [Freqlab Nova] A WebView that lives elsewhere (Linux's editor helper process): the
/// operations a [`WebViewDispatch`] posts go to it as [`WebViewOperation`]s. It must not
/// keep the WebView alive either: once it's closed, [`Self::post`] fails with
/// [`Error::WebViewClosed`](crate::Error::WebViewClosed) and [`Self::is_alive`] is false.
pub trait RemoteWebView: Send + Sync {
    fn post(&self, operation: WebViewOperation) -> Result<()>;
    fn is_alive(&self) -> bool;
}

/// [Freqlab Nova] What a [`WebViewDispatch`] asks of a [`RemoteWebView`].
#[derive(Debug, Clone, PartialEq)]
pub enum WebViewOperation {
    EvaluateScript(String),
    LoadHtml(String),
    Reload,
    SetBounds(Rect),
    SetVisible(bool),
    FocusParent,
    SetKeyboardRouting(KeyboardRouting),
}

#[cfg(feature = "webview")]
struct AbandonedPostCleanup<C: FnOnce() + Send + 'static> {
    callback: Option<C>,
}

#[cfg(feature = "webview")]
impl<C: FnOnce() + Send + 'static> AbandonedPostCleanup<C> {
    fn new(callback: C) -> Self {
        Self {
            callback: Some(callback),
        }
    }

    fn run(&mut self) {
        if let Some(callback) = self.callback.take() {
            callback();
        }
    }

    fn disarm(&mut self) {
        self.callback = None;
    }
}

#[cfg(feature = "webview")]
impl<C: FnOnce() + Send + 'static> Drop for AbandonedPostCleanup<C> {
    fn drop(&mut self) {
        self.run();
    }
}

const _: () = {
    fn assert_send_sync<T: Send + Sync>() {}
    let _ = assert_send_sync::<WebViewDispatch>;
};

#[cfg(feature = "webview")]
impl std::fmt::Debug for WxpWebView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WxpWebView").finish()
    }
}

impl std::fmt::Debug for WebViewDispatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebViewDispatch").finish()
    }
}

#[cfg(feature = "webview")]
impl WxpWebView {
    /// Creates a new WebView owner.
    pub(crate) fn new(webview: WebView, page_load: PageLoadMonitor) -> Result<Self> {
        if !RunLoop::is_run_loop_thread() {
            return Err(Error::RunLoopNotInitialized);
        }
        let run_loop_guard = RunLoop::init().map_err(|_| Error::RunLoopNotInitialized)?;
        Ok(Self {
            inner: Arc::new(SendWrapper::new(RefCell::new(webview))),
            page_load,
            _run_loop_guard: run_loop_guard,
            _not_send_sync: PhantomData,
        })
    }

    /// Returns a handle for reading how far the page has loaded.
    pub fn page_load_monitor(&self) -> PageLoadMonitor {
        self.page_load.clone()
    }

    /// Returns a thread-safe dispatch handle for this WebView.
    pub fn dispatch(&self) -> WebViewDispatch {
        WebViewDispatch {
            // Dispatch handles intentionally do not prolong the native WebView lifetime.
            target: Target::Native(Arc::downgrade(&self.inner)),
        }
    }

    pub fn set_keyboard_routing(&self, routing: KeyboardRouting) -> Result<()> {
        set_keyboard_routing_for_wry_webview(&self.inner.borrow(), routing).map_err(Into::into)
    }

    /// [Freqlab Nova] macOS: takes a child WebView out of its parent view, keeping it and
    /// its page alive (hidden) until [`Self::attach`].
    #[cfg(target_os = "macos")]
    pub fn detach(&self) -> Result<()> {
        use wry::WebViewExtMacOS;
        self.inner.borrow().detach_child().map_err(Into::into)
    }

    /// [Freqlab Nova] macOS: puts a detached child WebView into `parent`. Set its bounds
    /// afterwards.
    #[cfg(target_os = "macos")]
    pub fn attach(&self, parent: &impl crate::raw_window_handle::HasWindowHandle) -> Result<()> {
        use wry::WebViewExtMacOS;
        self.inner.borrow().attach_child(parent).map_err(Into::into)
    }

    /// [Freqlab Nova] macOS and Windows: whether files dragged in from other apps may be
    /// dropped on the page from now on (see [`crate::WxpWebViewBuilder::with_external_drops`]).
    #[cfg(any(target_os = "macos", windows))]
    pub fn set_external_drops(&self, allowed: bool) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            use wry::WebViewExtMacOS;
            self.inner.borrow().set_external_drops(allowed);
            Ok(())
        }
        #[cfg(windows)]
        {
            use wry::WebViewExtWindows;
            self.inner
                .borrow()
                .set_external_drops(allowed)
                .map_err(Into::into)
        }
    }

    /// [Freqlab Nova] macOS and Windows: starts dragging `paths` out to other apps, from the
    /// mouse button held now (on Windows, returning once they're dropped).
    #[cfg(any(target_os = "macos", windows))]
    pub fn start_file_drag(&self, paths: &[std::path::PathBuf]) -> Result<()> {
        #[cfg(target_os = "macos")]
        use wry::WebViewExtMacOS as _;
        #[cfg(windows)]
        use wry::WebViewExtWindows as _;
        self.inner
            .borrow()
            .start_file_drag(paths)
            .map_err(Into::into)
    }
}

#[cfg(all(feature = "webview", target_os = "macos"))]
fn set_keyboard_routing_for_wry_webview(
    webview: &WebView,
    routing: KeyboardRouting,
) -> std::result::Result<(), wry::Error> {
    use wry::WebViewExtMacOS;

    // Keep raw native access inside this owner so wxp can expose a stable routing policy
    // without leaking wry's platform extension traits through its public API.
    webview.set_keyboard_event_routing(routing.macos_routing())
}

#[cfg(all(feature = "webview", windows))]
fn set_keyboard_routing_for_wry_webview(
    webview: &WebView,
    routing: KeyboardRouting,
) -> std::result::Result<(), wry::Error> {
    use wry::WebViewExtWindows;

    // WebView2 creation can complete after this call, so the wry backend stores the policy
    // and installs it once the controller and child HWNDs exist.
    webview.set_keyboard_event_routing(routing.windows_routing())
}

#[cfg(all(feature = "webview", not(any(target_os = "macos", windows))))]
fn set_keyboard_routing_for_wry_webview(
    _webview: &WebView,
    _routing: KeyboardRouting,
) -> std::result::Result<(), wry::Error> {
    Ok(())
}

impl WebViewDispatch {
    /// [Freqlab Nova] A handle that posts to a WebView in another process.
    pub fn remote(webview: Arc<dyn RemoteWebView>) -> Self {
        Self {
            target: Target::Remote(webview),
        }
    }
}

impl WebViewDispatch {
    /// Posts a keyboard routing update to the WebView's run loop.
    pub fn post_set_keyboard_routing(&self, routing: KeyboardRouting) -> Result<()> {
        self.post(WebViewOperation::SetKeyboardRouting(routing))
    }
}

impl WebViewDispatch {
    /// [Freqlab Nova] Posts a replacement of the page with inline HTML, used for the native
    /// fallback page when the editor bundle never loads.
    pub fn post_load_html(&self, html: impl Into<String>) -> Result<()> {
        self.post(WebViewOperation::LoadHtml(html.into()))
    }

    /// [Freqlab Nova] Posts a reload of the current page.
    pub fn post_reload(&self) -> Result<()> {
        self.post(WebViewOperation::Reload)
    }

    /// Posts JavaScript evaluation to the WebView's run loop.
    pub fn post_eval_script(&self, script: impl Into<String>) -> Result<()> {
        self.post(WebViewOperation::EvaluateScript(script.into()))
    }

    /// Posts a bounds update to the WebView's run loop.
    pub fn post_set_bounds(&self, bounds: Rect) -> Result<()> {
        self.post(WebViewOperation::SetBounds(bounds))
    }

    /// Posts a visibility update to the WebView's run loop.
    pub fn post_set_visible(&self, visible: bool) -> Result<()> {
        self.post(WebViewOperation::SetVisible(visible))
    }

    /// Posts a request to move focus back to the parent window.
    pub fn post_focus_parent(&self) -> Result<()> {
        self.post(WebViewOperation::FocusParent)
    }

    pub(crate) fn is_alive(&self) -> bool {
        // This is a gate for stale commands, not a lifetime reservation; posted work must still
        // tolerate the owner disappearing before the run loop executes it.
        match &self.target {
            #[cfg(feature = "webview")]
            Target::Native(inner) => inner.strong_count() > 0,
            Target::Remote(webview) => webview.is_alive(),
        }
    }

    pub(crate) fn post_eval_script_or_else<C>(
        &self,
        script: impl Into<String>,
        on_webview_closed: C,
    ) -> Result<()>
    where
        C: FnOnce() + Send + 'static,
    {
        self.post_or_else(
            WebViewOperation::EvaluateScript(script.into()),
            on_webview_closed,
        )
    }

    fn post(&self, operation: WebViewOperation) -> Result<()> {
        self.post_or_else(operation, || {})
    }

    fn post_or_else<C>(&self, operation: WebViewOperation, on_webview_closed: C) -> Result<()>
    where
        C: FnOnce() + Send + 'static,
    {
        match &self.target {
            #[cfg(feature = "webview")]
            Target::Native(inner) => post_native(inner, operation, on_webview_closed),
            // A page in another process may close before it fetches a large channel payload;
            // the cleanup then runs only if the post itself is refused, so a payload whose
            // fetch never comes stays in the store until the process ends.
            Target::Remote(webview) => webview.post(operation).inspect_err(|_| on_webview_closed()),
        }
    }
}

#[cfg(feature = "webview")]
fn apply(webview: &WebView, operation: WebViewOperation) -> std::result::Result<(), wry::Error> {
    match operation {
        WebViewOperation::EvaluateScript(script) => webview.evaluate_script(&script),
        WebViewOperation::LoadHtml(html) => webview.load_html(&html),
        WebViewOperation::Reload => webview.reload(),
        WebViewOperation::SetBounds(bounds) => webview.set_bounds(bounds.into()),
        WebViewOperation::SetVisible(visible) => webview.set_visible(visible),
        WebViewOperation::FocusParent => webview.focus_parent(),
        WebViewOperation::SetKeyboardRouting(routing) => {
            set_keyboard_routing_for_wry_webview(webview, routing)
        }
    }
}

#[cfg(feature = "webview")]
fn post_native<C>(
    inner: &Weak<SendWrapper<RefCell<WebView>>>,
    operation: WebViewOperation,
    on_webview_closed: C,
) -> Result<()>
where
    C: FnOnce() + Send + 'static,
{
    if inner.strong_count() == 0 {
        // Run cleanup synchronously when the owner is already gone, so callers do not leave
        // side data behind for a post that will never be queued.
        on_webview_closed();
        return Err(Error::WebViewClosed);
    }

    let inner = inner.clone();
    let run = move || {
        let mut cleanup = AbandonedPostCleanup::new(on_webview_closed);
        let Some(webview) = inner.upgrade() else {
            // The owner can be dropped after a cross-thread post was accepted but before the
            // run loop executes it. Let callers clean up side data for that abandoned post.
            cleanup.run();
            return;
        };
        let name = operation.name();
        if let Err(error) = apply(&webview.borrow(), operation) {
            log::error!("wxp WebView {name} failed: {error}");
        }
        cleanup.disarm();
    };

    if RunLoop::is_run_loop_thread() {
        // Running inline preserves same-thread WebView error reporting and avoids queueing work
        // behind the command currently servicing the WebView.
        run();
    } else {
        RunLoop::post(move |_| run()).map_err(|_| Error::RunLoopNotInitialized)?;
    }

    Ok(())
}

impl WebViewOperation {
    #[cfg(feature = "webview")]
    fn name(&self) -> &'static str {
        match self {
            Self::EvaluateScript(_) => "evaluate_script",
            Self::LoadHtml(_) => "load_html",
            Self::Reload => "reload",
            Self::SetBounds(_) => "set_bounds",
            Self::SetVisible(_) => "set_visible",
            Self::FocusParent => "focus_parent",
            Self::SetKeyboardRouting(_) => "set_keyboard_routing",
        }
    }
}
