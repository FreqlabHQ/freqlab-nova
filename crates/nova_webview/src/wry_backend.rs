//! [`WebViewBackend`] on the patched wry, through the vendored wxp.

use std::rc::Rc;

use wry::dpi::{LogicalPosition, LogicalSize, PhysicalSize, Size};
use wxp::{WebContext, WxpWebView, WxpWebViewBuilder};

use crate::assets::{ASSET_SCHEME, AssetResponse, scheme_origin};
use crate::{
    CommandHandler, KeyboardRouting, PageLoadMonitor, PageSource, WebView, WebViewBackend,
    WebViewBounds, WebViewConfig, WebViewDispatch, WebViewError, WebViewEvent, WebViewResult,
};

/// Loads WebKit on macOS before the first WebView needs its classes.
///
/// Plugin binaries are linked with `-dead_strip_dylibs` (see `nova_build`), and nothing in
/// them names a WebKit symbol (objc2 looks classes up at run time), so the framework isn't
/// among their load commands: a host scanning or rendering headless never maps WebKit,
/// which took about 1.2 ms of a cold load. The first editor loads it here, once per
/// process; a host that already has it pays nothing. Elsewhere a no-op.
fn load_webkit() -> WebViewResult<()> {
    #[cfg(target_os = "macos")]
    {
        use std::sync::OnceLock;
        static LOADED: OnceLock<bool> = OnceLock::new();
        const RTLD_LAZY: i32 = 0x1;
        const RTLD_GLOBAL: i32 = 0x8;
        unsafe extern "C" {
            fn dlopen(path: *const std::ffi::c_char, mode: i32) -> *mut std::ffi::c_void;
        }
        let loaded = *LOADED.get_or_init(|| {
            // SAFETY: a NUL-terminated path; the handle is kept for the process's lifetime
            // (never dlclosed), as frameworks are.
            !unsafe {
                dlopen(
                    c"/System/Library/Frameworks/WebKit.framework/WebKit".as_ptr(),
                    RTLD_LAZY | RTLD_GLOBAL,
                )
            }
            .is_null()
        });
        if !loaded {
            return Err(WebViewError::Create(
                "WebKit.framework could not be loaded".to_string(),
            ));
        }
    }
    Ok(())
}

/// The in-process backend: WKWebView on macOS, WebView2 on Windows. Linux runs the
/// WebView in a helper process instead (`remote::HelperBackend`).
#[derive(Debug, Default, Clone, Copy)]
pub struct WryBackend;

fn rect(bounds: WebViewBounds) -> wxp::Rect {
    wxp::Rect {
        position: LogicalPosition::new(0, 0).into(),
        size: match bounds {
            WebViewBounds::Logical { width, height } => {
                Size::Logical(LogicalSize::new(width, height))
            }
            WebViewBounds::Physical { width, height } => {
                Size::Physical(PhysicalSize::new(width, height))
            }
        },
    }
}

fn to_parts(
    response: AssetResponse,
) -> (u16, Vec<(String, String)>, std::borrow::Cow<'static, [u8]>) {
    (
        response.status,
        response
            .headers
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect(),
        response.body,
    )
}

impl WebViewBackend for WryBackend {
    #[cfg(windows)]
    fn unavailable(&self) -> Option<crate::RuntimeProblem> {
        // Without a runtime WebView2 fails asynchronously, after `create` returned, and the
        // editor would stay blank; asking the loader first lets the host show why.
        let version = wry::webview_version().ok();
        let problem = crate::RuntimeProblem::check_webview2(version.as_deref());
        if let Some(problem) = &problem {
            log::error!("WebView2 Runtime unusable ({problem:?}); showing the native notice");
        }
        problem
    }

    fn create(
        &self,
        parent: &dyn wxp::raw_window_handle::HasWindowHandle,
        config: WebViewConfig,
        commands: Rc<CommandHandler>,
    ) -> WebViewResult<Box<dyn WebView>> {
        let ipc_origin = config.source.ipc_origin();
        #[cfg(windows)]
        let files_origin = ipc_origin.clone();
        load_webkit()?;
        let mut context = WebContext::new(config.data_directory);
        let events = config.events;
        #[cfg(any(target_os = "macos", windows))]
        let drops = events.clone();
        let mut builder = WxpWebViewBuilder::new(&mut context)
            .with_ipc_origins(vec![ipc_origin])
            .with_command_handler(commands)
            .with_devtools(config.devtools)
            .with_visible(true)
            .with_bounds(rect(config.bounds))
            .with_keyboard_routing(config.keyboard_routing)
            .with_new_windows_blocked()
            // Refused until the page takes dropped files (`set_file_drops`); the page's own
            // drag and drop is unaffected. A dropped link can't navigate the editor away
            // either way: the navigation policy refuses it.
            .with_external_drops(false)
            // macOS: WebKit keeps web storage per host app, shared by every plugin's WebView.
            // Nova's editors keep their state in the plugin, so nothing is lost in memory.
            .with_ephemeral_storage()
            .with_content_process_recovery({
                let events = events.clone();
                move || events.report(WebViewEvent::ContentProcessGaveUp)
            })
            .with_on_browser_process_exit({
                let events = events.clone();
                move || events.report(WebViewEvent::BrowserProcessExited)
            })
            .with_on_creation_failed(move |detail| {
                events.report(WebViewEvent::CreationFailed(detail));
            })
            // Windows: the host sees keys typed in the editor before WebView2 does, as with a
            // native editor (Space, computer-keyboard MIDI), and F5/Ctrl+F/Ctrl+P don't act
            // as browser shortcuts in release builds.
            .with_host_input_processing(true)
            .with_browser_accelerator_keys(config.devtools);
        if let Some((r, g, b)) = config.background {
            builder = builder.with_background_color((r, g, b, 255));
        }
        // Windows: the page posts a drop's files to the host, which reads their paths;
        // only the editor's own page may.
        #[cfg(windows)]
        {
            builder = builder.with_message_files_handler(move |source, paths| {
                // The origin exactly: the next character starts the path, query or fragment.
                let origin = files_origin.trim_end_matches('/');
                let same_origin = source
                    .strip_prefix(origin)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']));
                if same_origin {
                    drops.report(WebViewEvent::FilesDropped(paths));
                }
            });
        }
        // macOS: the paths of files dropped while drops are on; WebKit then gives the page
        // its own drag events for them.
        #[cfg(target_os = "macos")]
        {
            builder = builder.with_drag_drop_handler(move |event| {
                if let wry::DragDropEvent::Drop { paths, .. } = event
                    && !paths.is_empty()
                {
                    drops.report(WebViewEvent::FilesDropped(paths));
                }
                false
            });
        }
        for script in crate::page_init_scripts(config.context_menu, config.init_scripts) {
            builder = builder.with_initialization_script(script);
        }
        let navigation = config.navigation;
        builder = builder.with_navigation_handler(move |url| navigation.permits(&url));
        for (scheme, handler) in config.schemes {
            builder = builder
                .with_custom_scheme(scheme, move |method, path| to_parts(handler(method, path)));
        }
        builder = match config.source {
            PageSource::Assets(server) => builder
                .with_custom_scheme(ASSET_SCHEME, move |method, path| {
                    to_parts(server.respond(method, path))
                })
                .with_url(format!("{}/", scheme_origin(ASSET_SCHEME))),
            PageSource::Url(url) => builder.with_url(url),
            PageSource::Html(html) | PageSource::WaitingFor { html, .. } => builder.with_html(html),
        };

        let webview = builder
            .build_as_child(&ParentRef(parent))
            .map_err(|error| WebViewError::Create(error.to_string()))?;
        Ok(Box::new(WryWebView {
            webview,
            _context: context,
        }))
    }
}

/// Adapts a `&dyn HasWindowHandle` to the sized type wxp's builder takes.
struct ParentRef<'a>(&'a dyn wxp::raw_window_handle::HasWindowHandle);

impl wxp::raw_window_handle::HasWindowHandle for ParentRef<'_> {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        self.0.window_handle()
    }
}

struct WryWebView {
    // Fields drop in declaration order: the WebView before the context it was created with.
    webview: WxpWebView,
    _context: WebContext,
}

impl WebView for WryWebView {
    fn set_bounds(&self, bounds: WebViewBounds) -> WebViewResult<()> {
        self.webview
            .dispatch()
            .post_set_bounds(rect(bounds))
            .map_err(|e| WebViewError::Operation(e.to_string()))
    }

    fn set_visible(&self, visible: bool) -> WebViewResult<()> {
        self.webview
            .dispatch()
            .post_set_visible(visible)
            .map_err(|e| WebViewError::Operation(e.to_string()))
    }

    #[cfg(any(target_os = "macos", windows))]
    fn start_file_drag(&self, paths: &[std::path::PathBuf]) -> WebViewResult<()> {
        self.webview
            .start_file_drag(paths)
            .map_err(|e| WebViewError::Operation(e.to_string()))
    }

    fn set_file_drops(&self, on: bool) -> WebViewResult<()> {
        #[cfg(any(target_os = "macos", windows))]
        return self
            .webview
            .set_external_drops(on)
            .map_err(|e| WebViewError::Operation(e.to_string()));
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = on;
            Ok(())
        }
    }

    fn dispatch(&self) -> Box<dyn WebViewDispatch> {
        Box::new(WryDispatch(self.webview.dispatch()))
    }

    fn page_load(&self) -> PageLoadMonitor {
        self.webview.page_load_monitor()
    }

    #[cfg(target_os = "macos")]
    fn detach(&self) -> WebViewResult<()> {
        self.webview
            .detach()
            .map_err(|e| WebViewError::Operation(e.to_string()))
    }

    #[cfg(target_os = "macos")]
    fn attach(&self, parent: &dyn wxp::raw_window_handle::HasWindowHandle) -> WebViewResult<()> {
        self.webview
            .attach(&ParentRef(parent))
            .map_err(|e| WebViewError::Operation(e.to_string()))
    }
}

#[derive(Clone)]
struct WryDispatch(wxp::WebViewDispatch);

impl WebViewDispatch for WryDispatch {
    fn eval(&self, script: String) -> WebViewResult<()> {
        self.0
            .post_eval_script(script)
            .map_err(|e| WebViewError::Operation(e.to_string()))
    }

    fn load_html(&self, html: String) -> WebViewResult<()> {
        self.0
            .post_load_html(html)
            .map_err(|e| WebViewError::Operation(e.to_string()))
    }

    fn focus_parent(&self) -> WebViewResult<()> {
        self.0
            .post_focus_parent()
            .map_err(|e| WebViewError::Operation(e.to_string()))
    }

    fn set_keyboard_routing(&self, routing: KeyboardRouting) -> WebViewResult<()> {
        self.0
            .post_set_keyboard_routing(routing)
            .map_err(|e| WebViewError::Operation(e.to_string()))
    }

    fn clone_box(&self) -> Box<dyn WebViewDispatch> {
        Box::new(self.clone())
    }
}
