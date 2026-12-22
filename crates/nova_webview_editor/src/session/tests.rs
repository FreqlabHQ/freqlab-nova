#[cfg(unix)]
use super::data_dir::private_folder_in;
use super::data_dir::{host_process_folder, plugin_local_data_dir};
use super::dev_server::{UrlProbeError, dev_server_waiting_html, probe_target};
use super::*;
use nova_gui_host::ParentWindowHandle;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use url::Url;

#[cfg(windows)]
#[test]
fn webview_storage_is_stable_within_and_isolated_between_dpi_modes() {
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE,
        DPI_AWARENESS_CONTEXT_UNAWARE, SetThreadDpiAwarenessContext,
    };

    // A thread of its own, so the DPI changes reach no other test or window. This covers
    // the real Windows query made before creation.
    std::thread::spawn(|| {
        let mut paths = Vec::new();
        for context in [
            DPI_AWARENESS_CONTEXT_UNAWARE,
            DPI_AWARENESS_CONTEXT_SYSTEM_AWARE,
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        ] {
            // SAFETY: Only this test thread's DPI context is changed.
            assert!(!unsafe { SetThreadDpiAwarenessContext(context) }.is_null());
            let path = webview_data_dir("org.example.plugin").unwrap();
            assert_eq!(
                path,
                webview_data_dir("org.example.plugin").unwrap(),
                "reopening an editor must reuse its browser profile"
            );
            assert!(
                !paths.contains(&path),
                "incompatible DPI modes must not share a browser profile"
            );
            paths.push(path);
        }
    })
    .join()
    .unwrap();
}

/// The WebView storage folders are the ones `directories::ProjectDirs` gives, so users keep
/// their editor's local storage.
#[test]
fn plugin_data_folders_match_the_previous_project_dirs_layout() {
    let local = dirs::data_local_dir().unwrap();
    let dir = plugin_local_data_dir("com.Acme Audio.My Plugin").unwrap();
    #[cfg(target_os = "macos")]
    assert_eq!(dir, local.join("com.Acme-Audio.My-Plugin"));
    #[cfg(windows)]
    assert_eq!(dir, local.join("Acme Audio").join("My Plugin").join("data"));
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    assert_eq!(dir, local.join("myplugin"));

    let nested = plugin_local_data_dir("com.acme.suite.gain").unwrap();
    assert!(nested.to_string_lossy().contains("suite-gain"));
    assert_eq!(plugin_local_data_dir("com.acme"), None);
}

use std::cell::RefCell;

/// Notices shown by the session under test, and their Reload Editor buttons.
#[derive(Default)]
struct RecordedNotices {
    shown: RefCell<Vec<String>>,
    reload: Rc<std::cell::Cell<bool>>,
}

struct RecordedNotice(Rc<std::cell::Cell<bool>>);

impl Notice for RecordedNotice {
    fn fit_to_parent(&self) {}
    fn set_visible(&self, _visible: bool) {}
    fn reload_requested(&self) -> bool {
        self.0.replace(false)
    }
}

impl NoticeFactory for RecordedNotices {
    fn show(
        &self,
        _parent: &ParentWindowHandle,
        text: &str,
        reload_button: bool,
    ) -> PluginResult<Box<dyn Notice>> {
        assert!(reload_button, "every notice offers Reload Editor");
        self.shown.borrow_mut().push(text.to_string());
        Ok(Box::new(RecordedNotice(self.reload.clone())))
    }
}

/// A backend that records what it built and hands out fake WebViews whose events and
/// page-load state the test drives.
#[derive(Default)]
struct FakeBackend {
    missing_runtime: std::cell::Cell<bool>,
    built: RefCell<Vec<(WebViewEvents, PageLoadMonitor)>>,
    /// Each WebView's scripts run before the page's own.
    init_scripts: RefCell<Vec<Vec<String>>>,
    /// What the WebViews were asked to do besides showing a page: "detach", "attach".
    moves: Rc<RefCell<Vec<&'static str>>>,
    dropped: Rc<std::cell::Cell<usize>>,
}

struct FakeWebView {
    page_load: PageLoadMonitor,
    dropped: Rc<std::cell::Cell<usize>>,
    moves: Rc<RefCell<Vec<&'static str>>>,
}

impl Drop for FakeWebView {
    fn drop(&mut self) {
        self.dropped.set(self.dropped.get() + 1);
    }
}

struct FakeDispatch;

impl WebViewDispatch for FakeDispatch {
    fn eval(&self, _script: String) -> nova_webview::WebViewResult<()> {
        Ok(())
    }
    fn load_html(&self, _html: String) -> nova_webview::WebViewResult<()> {
        Ok(())
    }
    fn focus_parent(&self) -> nova_webview::WebViewResult<()> {
        Ok(())
    }
    fn set_keyboard_routing(&self, _routing: KeyboardRouting) -> nova_webview::WebViewResult<()> {
        Ok(())
    }
    fn clone_box(&self) -> Box<dyn WebViewDispatch> {
        Box::new(FakeDispatch)
    }
}

impl WebView for FakeWebView {
    fn set_bounds(&self, _bounds: nova_webview::WebViewBounds) -> nova_webview::WebViewResult<()> {
        Ok(())
    }
    fn set_visible(&self, _visible: bool) -> nova_webview::WebViewResult<()> {
        Ok(())
    }
    fn dispatch(&self) -> Box<dyn WebViewDispatch> {
        Box::new(FakeDispatch)
    }
    fn page_load(&self) -> PageLoadMonitor {
        self.page_load.clone()
    }
    fn detach(&self) -> nova_webview::WebViewResult<()> {
        self.moves.borrow_mut().push("detach");
        Ok(())
    }
    fn attach(
        &self,
        _parent: &dyn nova_webview::raw_window_handle::HasWindowHandle,
    ) -> nova_webview::WebViewResult<()> {
        self.moves.borrow_mut().push("attach");
        Ok(())
    }
}

impl WebViewBackend for FakeBackend {
    fn unavailable(&self) -> Option<nova_webview::RuntimeProblem> {
        self.missing_runtime
            .get()
            .then_some(nova_webview::RuntimeProblem::Missing)
    }

    fn create(
        &self,
        _parent: &dyn nova_webview::raw_window_handle::HasWindowHandle,
        config: WebViewConfig,
        _commands: Rc<WxpCommandHandler>,
    ) -> nova_webview::WebViewResult<Box<dyn WebView>> {
        let page_load = PageLoadMonitor::new();
        self.init_scripts.borrow_mut().push(config.init_scripts);
        self.built
            .borrow_mut()
            .push((config.events, page_load.clone()));
        Ok(Box::new(FakeWebView {
            page_load,
            dropped: self.dropped.clone(),
            moves: self.moves.clone(),
        }))
    }
}

fn session_on(
    backend: Rc<FakeBackend>,
    notices: Rc<RecordedNotices>,
) -> PluginResult<WebViewSession> {
    session_with(backend, notices, None)
}

fn session_with(
    backend: Rc<FakeBackend>,
    notices: Rc<RecordedNotices>,
    initial_data: Option<InitialData>,
) -> PluginResult<WebViewSession> {
    let size = GuiSize {
        width: 400,
        height: 300,
    };
    let config = WebViewSessionConfig {
        plugin_id: "org.example.plugin",
        initial_size: size,
        host_size_unit: GuiSizeUnit::LogicalPoints,
        window: nova_gui_host::GuiWindow::Embedded(
            ParentWindowHandle::try_from(nova_plugin_api::HostWindow::Cocoa {
                ns_view: std::num::NonZeroUsize::new(0x1000).unwrap(),
            })
            .unwrap(),
        ),
        frontend: FrontendSource::Html { html: "" },
        devtools: false,
        product_name: "Example",
        context_menu: false,
        allowed_origins: Vec::new(),
        image_origins: Vec::new(),
        schemes: Vec::new(),
        keyboard_routing: KeyboardRouting::new(
            nova_webview::KeyEventDestination::Parent,
            nova_webview::AcceleratorDestination::Parent,
        ),
        background: None,
        initial_data,
    };
    WebViewSession::create_with(config, Rc::new(WxpCommandHandler::new()), backend, notices)
}

fn report(backend: &FakeBackend, event: WebViewEvent) {
    backend.built.borrow().last().unwrap().0.report(event);
}

#[test]
fn each_webview_gets_the_initial_data_as_it_is_when_built() {
    let backend = Rc::new(FakeBackend::default());
    let notices = Rc::new(RecordedNotices::default());
    let builds = std::cell::Cell::new(0);
    let data: InitialData = Box::new(move || {
        builds.set(builds.get() + 1);
        serde_json::json!({ "build": builds.get() })
    });
    let mut session = session_with(backend.clone(), notices, Some(data)).unwrap();
    report(&backend, WebViewEvent::BrowserProcessExited);
    session.poll();

    let scripts = backend.init_scripts.borrow();
    assert_eq!(
        *scripts,
        [1, 2].map(|build| {
            vec![format!(
                r#"if (location.origin === "about:blank") window.__novaInitialData = {{"build":{build}}};"#
            )]
        })
    );
}

#[test]
fn initial_data_is_only_for_the_editors_own_origin_and_stays_one_statement() {
    let data = serde_json::json!({ "text": "\"; alert(1); //" });
    assert_eq!(
        initial_data_script("nova-plugin://localhost", &data),
        r#"if (location.origin === "nova-plugin://localhost") window.__novaInitialData = {"text":"\"; alert(1); //"};"#
    );
}

fn embedded_at(address: usize) -> nova_gui_host::GuiWindow {
    nova_gui_host::GuiWindow::Embedded(
        ParentWindowHandle::try_from(nova_plugin_api::HostWindow::Cocoa {
            ns_view: std::num::NonZeroUsize::new(address).unwrap(),
        })
        .unwrap(),
    )
}

#[test]
fn a_detached_editor_keeps_its_webview_and_goes_into_the_next_view() {
    let backend = Rc::new(FakeBackend::default());
    let notices = Rc::new(RecordedNotices::default());
    let mut session = session_on(backend.clone(), notices).unwrap();

    session.detach().unwrap();
    assert!(session.window.is_none(), "the host's view is forgotten");
    assert!(session.detach().is_err(), "detached once");
    session.attach(embedded_at(0x2000)).unwrap();
    assert!(
        session.attach(embedded_at(0x3000)).is_err(),
        "attached once"
    );

    assert_eq!(*backend.moves.borrow(), ["detach", "attach"]);
    assert_eq!(backend.built.borrow().len(), 1, "the same WebView");
    assert_eq!(backend.dropped.get(), 0);
    assert_eq!(
        format!("{:?}", session.window),
        format!("{:?}", Some(embedded_at(0x2000)))
    );
}

#[test]
fn an_editor_showing_a_notice_is_not_detached() {
    let backend = Rc::new(FakeBackend::default());
    let notices = Rc::new(RecordedNotices::default());
    let mut session = session_on(backend.clone(), notices).unwrap();
    report(&backend, WebViewEvent::CreationFailed("no".into()));
    session.poll();

    assert!(session.detach().is_err());
    assert!(backend.moves.borrow().is_empty());
}

#[test]
fn a_missing_runtime_is_explained_and_rechecked_on_reload() {
    let backend = Rc::new(FakeBackend::default());
    backend.missing_runtime.set(true);
    let notices = Rc::new(RecordedNotices::default());
    let mut session = session_on(backend.clone(), notices.clone()).unwrap();
    assert!(
        backend.built.borrow().is_empty(),
        "no WebView without a runtime"
    );
    assert!(
        notices.shown.borrow()[0].starts_with("Example needs the Microsoft Edge WebView2 Runtime")
    );

    // Installed meanwhile: Reload Editor builds the WebView.
    backend.missing_runtime.set(false);
    notices.reload.set(true);
    session.poll();
    assert_eq!(backend.built.borrow().len(), 1);
    assert!(session.notice.is_none() && session.web_view.is_some());
}

#[test]
fn a_dead_browser_process_gets_a_new_webview_then_a_reload_notice() {
    let backend = Rc::new(FakeBackend::default());
    let notices = Rc::new(RecordedNotices::default());
    let mut session = session_on(backend.clone(), notices.clone()).unwrap();
    for rebuild in 1..=3 {
        report(&backend, WebViewEvent::BrowserProcessExited);
        assert_eq!(backend.built.borrow().len(), rebuild, "not until polled");
        session.poll();
        assert_eq!(
            backend.built.borrow().len(),
            rebuild + 1,
            "rebuilt from the poll"
        );
        assert_eq!(
            backend.dropped.get(),
            rebuild,
            "the dead WebView went first"
        );
    }
    // A fourth exit within the minute: the notice instead of a loop.
    report(&backend, WebViewEvent::BrowserProcessExited);
    session.poll();
    assert_eq!(backend.built.borrow().len(), 4);
    assert!(session.web_view.is_none());
    assert!(
        notices
            .shown
            .borrow()
            .last()
            .unwrap()
            .contains("stopped several times")
    );

    // Reload Editor builds it again, with a fresh budget.
    notices.reload.set(true);
    session.poll();
    assert_eq!(backend.built.borrow().len(), 5);
    assert!(session.notice.is_none());
    report(&backend, WebViewEvent::BrowserProcessExited);
    session.poll();
    assert_eq!(backend.built.borrow().len(), 6);
}

#[test]
fn a_closed_editor_never_rebuilds() {
    let backend = Rc::new(FakeBackend::default());
    let notices = Rc::new(RecordedNotices::default());
    let session = session_on(backend.clone(), notices).unwrap();
    let events = backend.built.borrow()[0].0.clone();
    drop(session);
    events.report(WebViewEvent::BrowserProcessExited);
    assert_eq!(backend.built.borrow().len(), 1);
    assert_eq!(
        backend.dropped.get(),
        1,
        "the WebView closed with the editor"
    );
}

#[test]
fn a_failed_creation_shows_the_repair_steps() {
    let backend = Rc::new(FakeBackend::default());
    let notices = Rc::new(RecordedNotices::default());
    let mut session = session_on(backend.clone(), notices.clone()).unwrap();
    report(
        &backend,
        WebViewEvent::CreationFailed("WebView2 controller creation failed: 0x80004005".into()),
    );
    session.poll();
    assert!(session.web_view.is_none());
    let shown = notices.shown.borrow();
    let repair = if cfg!(target_os = "linux") {
        "Reinstall WebKitGTK"
    } else if cfg!(target_os = "macos") {
        "Restart the host"
    } else {
        "Repair the Microsoft Edge WebView2 Runtime"
    };
    assert!(shown[0].contains("0x80004005") && shown[0].contains(repair));
}

#[test]
fn a_content_process_that_never_loads_names_the_host_on_macos() {
    let backend = Rc::new(FakeBackend::default());
    let notices = Rc::new(RecordedNotices::default());
    let mut session = session_on(backend.clone(), notices.clone()).unwrap();
    report(&backend, WebViewEvent::ContentProcessGaveUp);
    session.poll();
    let expected = if cfg!(target_os = "macos") {
        "can't start inside"
    } else {
        "stopped several times"
    };
    assert!(notices.shown.borrow()[0].contains(expected));

    // After a page has loaded, the same event is a crash loop, not a sandbox.
    notices.reload.set(true);
    session.poll();
    backend
        .built
        .borrow()
        .last()
        .unwrap()
        .1
        .set(PageLoadState::Finished);
    session.poll();
    report(&backend, WebViewEvent::ContentProcessGaveUp);
    session.poll();
    assert!(notices.shown.borrow()[1].contains("stopped several times"));
}

#[test]
fn a_page_that_loads_ends_the_watch() {
    let backend = Rc::new(FakeBackend::default());
    let notices = Rc::new(RecordedNotices::default());
    let mut session = session_on(backend.clone(), notices.clone()).unwrap();
    backend.built.borrow()[0].1.set(PageLoadState::Finished);
    session.poll();
    assert!(session.supervision.load_settled && session.supervision.ever_loaded);
    // Long after: nothing replaces a loaded page.
    session.supervision.created_at -= CREATION_TIMEOUT * 2;
    session.poll();
    assert!(notices.shown.borrow().is_empty() && session.web_view.is_some());
}

#[test]
fn a_webview_that_never_starts_times_out_where_creation_is_asynchronous() {
    let backend = Rc::new(FakeBackend::default());
    let notices = Rc::new(RecordedNotices::default());
    let mut session = session_on(backend, notices.clone()).unwrap();
    session.supervision.created_at -= CREATION_TIMEOUT;
    session.poll();
    if CREATION_IS_ASYNCHRONOUS {
        assert!(notices.shown.borrow()[0].contains("didn't start within 10 seconds"));
        assert!(session.web_view.is_none());
    } else {
        // WebKit's view exists at once: the fallback page, not a notice.
        assert!(notices.shown.borrow().is_empty());
        assert!(session.supervision.load_settled);
    }
}

#[test]
fn each_host_gets_its_own_data_folder() {
    assert_eq!(host_process_folder(Some(Path::new("reaper.exe"))), "reaper");
    assert_eq!(
        host_process_folder(Some(Path::new(
            "/Applications/Ableton Live 12 Suite.app/Contents/MacOS/Live"
        ))),
        "Live"
    );
    assert_eq!(
        host_process_folder(Some(Path::new("Cubase 14.exe"))),
        "Cubase_14",
        "path-safe"
    );
    assert_eq!(host_process_folder(None), "host");
}

#[test]
fn messages_name_the_host_people_know() {
    assert_eq!(
        host_display_name("AUHostingServiceXPC_arrow"),
        "Logic Pro or GarageBand"
    );
    assert_eq!(host_display_name("Live"), "Live");
    assert_eq!(host_display_name(""), "this host");
}

#[cfg(unix)]
#[test]
fn the_fallback_data_folder_is_made_for_its_owner_alone() {
    use std::os::unix::fs::PermissionsExt;

    let shared = std::env::temp_dir().join(format!("nova-private-folder-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&shared);
    std::fs::create_dir_all(&shared).unwrap();

    let folder = private_folder_in(&shared).unwrap();
    let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    assert_eq!(private_folder_in(&shared).unwrap(), folder, "kept on reuse");

    // Opened up to other users: refused, not repaired, as they may have filled it.
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(private_folder_in(&shared).is_err());

    // A link in its place: refused without being followed.
    std::fs::remove_dir(&folder).unwrap();
    let elsewhere = shared.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &folder).unwrap();
    assert!(private_folder_in(&shared).is_err());

    std::fs::remove_dir_all(&shared).unwrap();
}

#[test]
fn resolves_http_probe_targets() {
    let url = Url::parse("http://127.0.0.1:5173/").unwrap();
    let target = probe_target(&url).unwrap().unwrap();
    assert_eq!(target.display, "127.0.0.1:5173");
    assert_eq!(
        target.addresses,
        vec![SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            5173
        )]
    );

    let url = Url::parse("http://localhost:5173/").unwrap();
    let target = probe_target(&url).unwrap().unwrap();
    assert_eq!(target.display, "localhost:5173");
    assert_eq!(
        target.addresses,
        vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5173),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 5173),
        ]
    );

    let url = Url::parse("http://[::1]:5173/").unwrap();
    let target = probe_target(&url).unwrap().unwrap();
    assert_eq!(target.display, "[::1]:5173");
    assert_eq!(
        target.addresses,
        vec![SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 5173)]
    );
}

#[test]
fn skips_domain_probe_targets() {
    let url = Url::parse("https://example.com/path").unwrap();
    assert!(probe_target(&url).unwrap().is_none());
}

#[test]
fn escapes_waiting_page_values() {
    let error = UrlProbeError {
        target: "127.0.0.1:5173".to_string(),
        error: "failed <because> \"quoted\" & 'single'".to_string(),
    };
    let html = dev_server_waiting_html("http://127.0.0.1:5173/?x=\"<&", &error, "<Gain>", None);

    assert!(html.contains("http://127.0.0.1:5173/?x=&quot;&lt;&amp;"));
    assert!(html.contains("failed &lt;because&gt; &quot;quoted&quot; &amp; &#39;single&#39;"));
    assert!(html.contains("&lt;Gain&gt; is a debug build"));
    assert!(html.contains("const url = \"http://127.0.0.1:5173/?x=\\\"\\x3C\\x26\";"));
    assert!(html.contains("await fetch(url, {"));
    assert!(html.contains("window.location.replace(url);"));
}

#[test]
fn the_waiting_page_says_how_to_start_the_server_in_the_editors_colours() {
    let error = UrlProbeError {
        target: "127.0.0.1:5173".to_string(),
        error: "connection refused".to_string(),
    };
    let dark =
        dev_server_waiting_html("http://127.0.0.1:5173/", &error, "Gain", Some((16, 18, 30)));
    assert!(
        dark.contains("background: #10121e"),
        "the plugin's ui.background"
    );
    assert!(
        dark.contains("color: #e6e7ee"),
        "light text on a dark background"
    );
    assert!(dark.contains("<pre>nova dev</pre>"));
    assert!(dark.contains("NOVA_DEV_URL"));
    assert!(
        dark.contains("setTimeout(check, 1000)"),
        "retries until the server is up"
    );
    let light = dev_server_waiting_html(
        "http://127.0.0.1:5173/",
        &error,
        "Gain",
        Some((240, 240, 236)),
    );
    assert!(
        light.contains("color: #16171d"),
        "dark text on a light background"
    );
}
