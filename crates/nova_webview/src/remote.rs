//! The WebView in a helper process: [`HelperBackend`] (Linux).
//!
//! The plugin keeps everything but the WebView: its commands, signals and parameter sync
//! run here through wxp's command handler, whose WebView handle posts to the helper
//! ([`wxp::WebViewDispatch::remote`]). The helper (`nova-webview-helper`, started through
//! `nova_gui_host::helper`) builds a WebKitGTK WebView inside the host's window and sends
//! back what the page does: `invoke()` messages, fetches from the schemes the plugin serves
//! (answered on the reader thread, without the host's GUI thread), page loads and dialogs.
//! The editor bundle goes over once, in shared memory, and the helper serves it itself.

pub mod protocol;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use nova_gui_host::helper::{
    HelperEnvironment, HelperEvents, HelperExit, HelperProcess, HelperProgram, HelperSender,
    HelperWindowSystem, MAX_QUEUED_MESSAGES,
};
use nova_ipc::{Frame, SharedMemory};
use novonotes_run_loop::RunLoop;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use wxp::WebViewOperation;

use self::protocol::{
    EditorWindow, FromHelper, OpenEditor, PROTOCOL_ARG, PROTOCOL_VERSION, Page, ToHelper, exit,
};
use crate::{
    CommandHandler, DialogAnswer, FileDialogRequest, FileDialogs, FloatingWindow, KeyboardRouting,
    PageLoadMonitor, PageLoadState, PageSource, PendingFileDialog, RuntimeProblem, SchemeHandler,
    WebView, WebViewBackend, WebViewBounds, WebViewConfig, WebViewDispatch, WebViewError,
    WebViewEvent, WebViewEvents, WebViewResult,
};

/// Runs each WebView in its own helper process.
#[derive(Debug)]
pub struct HelperBackend {
    program: HelperProgram,
}

impl HelperBackend {
    /// A backend starting `program` for each WebView.
    pub fn new(program: HelperProgram) -> Self {
        Self { program }
    }
}

impl WebViewBackend for HelperBackend {
    fn unavailable(&self) -> Option<RuntimeProblem> {
        // A display the helper can't open is reported when it exits (`exit::NO_DISPLAY`):
        // which one it needs (X11 or Wayland) depends on the window.
        (!self.program.is_present()).then(|| RuntimeProblem::HelperMissing {
            detail: "it was built without its editor helper".into(),
        })
    }

    fn create(
        &self,
        parent: &dyn HasWindowHandle,
        config: WebViewConfig,
        commands: Rc<CommandHandler>,
    ) -> WebViewResult<Box<dyn WebView>> {
        let parent = x11_window(parent)?;
        RemoteWebView::open(
            &self.program,
            EditorWindow::Embedded { parent },
            HelperWindowSystem::X11,
            config,
            commands,
        )
        .map(|webview| Box::new(webview) as Box<dyn WebView>)
    }

    fn create_floating(
        &self,
        window: FloatingWindow<'_>,
        config: WebViewConfig,
        commands: Rc<CommandHandler>,
    ) -> WebViewResult<Box<dyn WebView>> {
        let transient_for = window.transient_for.map(x11_window).transpose()?;
        let window_system = if window.wayland {
            HelperWindowSystem::Wayland
        } else {
            HelperWindowSystem::X11
        };
        RemoteWebView::open(
            &self.program,
            EditorWindow::Floating {
                title: window.title.to_string(),
                transient_for,
            },
            window_system,
            config,
            commands,
        )
        .map(|webview| Box::new(webview) as Box<dyn WebView>)
    }
}

/// The X11 window id behind a parent handle.
fn x11_window(parent: &dyn HasWindowHandle) -> WebViewResult<u64> {
    let handle = parent
        .window_handle()
        .map_err(|error| WebViewError::Create(format!("no parent window: {error}")))?;
    match handle.as_raw() {
        RawWindowHandle::Xcb(handle) => Ok(u64::from(handle.window.get())),
        RawWindowHandle::Xlib(handle) => Ok(handle.window),
        other => Err(WebViewError::Create(format!(
            "the editor helper embeds in X11 windows, not {other:?}"
        ))),
    }
}

thread_local! {
    /// The open editors, on the GUI thread, by id. The reader threads know only ids and
    /// post to the GUI thread, which finds the editor here (or doesn't, once it closed).
    static EDITORS: RefCell<HashMap<u64, Weak<EditorState>>> = RefCell::new(HashMap::new());
}

static NEXT_EDITOR: AtomicU64 = AtomicU64::new(1);

/// One editor in a helper. Dropping it closes the helper (see `nova_gui_host::helper`).
pub struct RemoteWebView {
    id: u64,
    state: Rc<EditorState>,
    // Last: its drop waits for the helper's threads, after the editor is unregistered.
    _process: HelperProcess,
}

/// The editor's GUI-thread side.
struct EditorState {
    target: Arc<Target>,
    page_load: PageLoadMonitor,
    events: WebViewEvents,
    commands: Rc<CommandHandler>,
    /// Whether the helper has said it is up. Nothing here waits for that: a helper that
    /// never gets so far starts no page load, which the editor's session gives up on
    /// (`nova_webview_editor`'s `CREATION_TIMEOUT`), closing this WebView and the helper.
    ready: Cell<bool>,
    dialogs: RefCell<HashMap<u64, DialogAnswer>>,
    next_dialog: Cell<u64>,
}

/// Where operations for the helper go, from any thread.
struct Target {
    sender: HelperSender,
    alive: AtomicBool,
}

impl RemoteWebView {
    fn open(
        program: &HelperProgram,
        window: EditorWindow,
        window_system: HelperWindowSystem,
        config: WebViewConfig,
        commands: Rc<CommandHandler>,
    ) -> WebViewResult<Self> {
        let (page, archive) = page(&config.source)?;
        let (width, height) = match config.bounds {
            WebViewBounds::Physical { width, height } => (width, height),
            WebViewBounds::Logical { width, height } => {
                (width.round() as u32, height.round() as u32)
            }
        };
        let mut init_scripts = vec![wxp::initialization_script(true)];
        init_scripts.extend(crate::page_init_scripts(
            config.context_menu,
            config.init_scripts,
        ));
        let mut forwarded_schemes: Vec<String> = config
            .schemes
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        forwarded_schemes.push(wxp::CHANNEL_SCHEME.to_string());
        let open = OpenEditor {
            window,
            width,
            height,
            scale: 1.0,
            background: config.background,
            devtools: config.devtools,
            ipc_origin: config.source.ipc_origin(),
            page,
            navigation: config.navigation,
            init_scripts,
            forwarded_schemes,
            keyboard_routing: config.keyboard_routing,
            visible: true,
            data_directory: config.data_directory,
        };

        let id = NEXT_EDITOR.fetch_add(1, Ordering::Relaxed);
        let (process, target) = start_helper(program, window_system, id, config.schemes)?;
        let state = Rc::new(EditorState {
            target: target.clone(),
            page_load: PageLoadMonitor::new(),
            events: config.events,
            commands: commands.clone(),
            ready: Cell::new(false),
            dialogs: RefCell::new(HashMap::new()),
            next_dialog: Cell::new(1),
        });
        EDITORS.with(|editors| editors.borrow_mut().insert(id, Rc::downgrade(&state)));
        // From here a failure drops `webview`, which unregisters the editor and closes
        // the helper.
        let webview = Self {
            id,
            state,
            _process: process,
        };

        let fds = archive
            .map(|memory| {
                // SAFETY: the region's descriptor is open for as long as `memory` lives; the
                // duplicate carries the region to the helper after `memory` is dropped.
                unsafe { BorrowedFd::borrow_raw(memory.fd()) }.try_clone_to_owned()
            })
            .transpose()
            .map_err(|error| {
                WebViewError::Create(format!("can't share the editor bundle: {error}"))
            })?;
        target
            .send(
                &ToHelper::Open(Box::new(open)),
                Vec::new(),
                fds.into_iter().collect(),
            )
            .map_err(|error| {
                WebViewError::Create(format!("the editor helper went away: {error}"))
            })?;
        commands.set_webview(wxp::WebViewDispatch::remote(target));
        Ok(webview)
    }
}

impl std::fmt::Debug for RemoteWebView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteWebView")
            .field("id", &self.id)
            .field("ready", &self.state.ready.get())
            .field("alive", &self.state.target.alive.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Drop for RemoteWebView {
    fn drop(&mut self) {
        self.state.target.alive.store(false, Ordering::Release);
        EDITORS.with(|editors| editors.borrow_mut().remove(&self.id));
        self.state.cancel_dialogs();
    }
}

/// What the WebView loads, and the bundle's shared memory for [`Page::Assets`].
fn page(source: &PageSource) -> WebViewResult<(Page, Option<SharedMemory>)> {
    Ok(match source {
        PageSource::Assets(server) => {
            let archive = server.archive().ok_or_else(|| {
                WebViewError::Create("the editor bundle isn't an embedded archive".into())
            })?;
            let memory = SharedMemory::create(archive.len().max(1)).map_err(|error| {
                WebViewError::Create(format!("can't share the editor bundle: {error}"))
            })?;
            // SAFETY: a fresh mapping of at least `archive.len()` bytes that nothing else
            // writes.
            unsafe {
                std::ptr::copy_nonoverlapping(archive.as_ptr(), memory.as_ptr(), archive.len());
            }
            (
                Page::Assets {
                    len: archive.len(),
                    csp: server.content_security_policy().clone(),
                },
                Some(memory),
            )
        }
        PageSource::Url(url) => (Page::Url(url.clone()), None),
        PageSource::Html(html) | PageSource::WaitingFor { html, .. } => {
            (Page::Html(html.clone()), None)
        }
    })
}

fn start_helper(
    program: &HelperProgram,
    window_system: HelperWindowSystem,
    id: u64,
    schemes: Vec<(String, SchemeHandler)>,
) -> WebViewResult<(HelperProcess, Arc<Target>)> {
    // The helper's sender exists only once it has started, but its reader thread needs it
    // to answer scheme requests: it gets the target through this slot, filled below.
    let slot: Arc<std::sync::OnceLock<Arc<Target>>> = Arc::new(std::sync::OnceLock::new());
    let process = HelperProcess::spawn(
        program,
        &[
            OsString::from(PROTOCOL_ARG),
            OsString::from(PROTOCOL_VERSION.to_string()),
        ],
        &HelperEnvironment::from_host(window_system),
        Inbound {
            id,
            schemes,
            target: slot.clone(),
            pending: Arc::new(Pending::default()),
        },
    )
    .map_err(|error| WebViewError::Create(format!("the editor helper didn't start: {error}")))?;
    let target = Arc::new(Target {
        sender: process.sender(),
        alive: AtomicBool::new(true),
    });
    let _ = slot.set(target.clone());
    Ok((process, target))
}

/// The state a message to the helper sets, for messages a newer value makes pointless
/// (`HelperSender::send_latest`): while the helper is slow to read, the newest of a run
/// of these replaces the one before it. Everything else is delivered, in order: scripts
/// (each carries its own data), page loads, focus changes, scheme responses and dialogs.
fn latest_wins(message: &ToHelper) -> Option<u32> {
    match message {
        ToHelper::SetSize { .. } => Some(0),
        ToHelper::SetScale(_) => Some(1),
        ToHelper::SetVisible(_) => Some(2),
        ToHelper::SetKeyboardRouting(_) => Some(3),
        ToHelper::SetTitle(_) => Some(4),
        ToHelper::SetFileDrops(_) => Some(5),
        ToHelper::Open(_)
        | ToHelper::EvaluateScript(_)
        | ToHelper::LoadHtml(_)
        | ToHelper::Reload
        | ToHelper::FocusParent
        | ToHelper::SchemeResponse { .. }
        | ToHelper::ShowFileDialog { .. }
        | ToHelper::StartFileDrag(_) => None,
    }
}

impl Target {
    fn send(&self, message: &ToHelper, payload: Vec<u8>, fds: Vec<OwnedFd>) -> std::io::Result<()> {
        if !self.alive.load(Ordering::Acquire) {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        let header = protocol::encode(message)?;
        match latest_wins(message) {
            Some(state) if fds.is_empty() => self.sender.send_latest(state, header, payload),
            _ => self.sender.send(header, payload, fds),
        }
    }

    fn post(&self, message: ToHelper) -> WebViewResult<()> {
        self.send(&message, Vec::new(), Vec::new())
            .map_err(|error| WebViewError::Operation(error.to_string()))
    }
}

impl wxp::RemoteWebView for Target {
    fn post(&self, operation: WebViewOperation) -> wxp::Result<()> {
        let message = match operation {
            WebViewOperation::EvaluateScript(script) => ToHelper::EvaluateScript(script),
            WebViewOperation::LoadHtml(html) => ToHelper::LoadHtml(html),
            WebViewOperation::Reload => ToHelper::Reload,
            WebViewOperation::SetBounds(bounds) => {
                let (width, height, logical) = match bounds.size {
                    wxp::dpi::Size::Logical(size) => (size.width, size.height, true),
                    wxp::dpi::Size::Physical(size) => {
                        (f64::from(size.width), f64::from(size.height), false)
                    }
                };
                ToHelper::SetSize {
                    width,
                    height,
                    logical,
                }
            }
            WebViewOperation::SetVisible(visible) => ToHelper::SetVisible(visible),
            WebViewOperation::FocusParent => ToHelper::FocusParent,
            WebViewOperation::SetKeyboardRouting(routing) => ToHelper::SetKeyboardRouting(routing),
        };
        self.send(&message, Vec::new(), Vec::new())
            .map_err(|_| wxp::Error::WebViewClosed)
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }
}

#[derive(Clone)]
struct RemoteDispatch(Arc<Target>);

impl WebViewDispatch for RemoteDispatch {
    fn eval(&self, script: String) -> WebViewResult<()> {
        self.0.post(ToHelper::EvaluateScript(script))
    }

    fn load_html(&self, html: String) -> WebViewResult<()> {
        self.0.post(ToHelper::LoadHtml(html))
    }

    fn focus_parent(&self) -> WebViewResult<()> {
        self.0.post(ToHelper::FocusParent)
    }

    fn set_keyboard_routing(&self, routing: KeyboardRouting) -> WebViewResult<()> {
        self.0.post(ToHelper::SetKeyboardRouting(routing))
    }

    fn clone_box(&self) -> Box<dyn WebViewDispatch> {
        Box::new(self.clone())
    }
}

impl WebView for RemoteWebView {
    fn set_bounds(&self, bounds: WebViewBounds) -> WebViewResult<()> {
        let (width, height, logical) = match bounds {
            WebViewBounds::Physical { width, height } => {
                (f64::from(width), f64::from(height), false)
            }
            WebViewBounds::Logical { width, height } => (width, height, true),
        };
        self.state.target.post(ToHelper::SetSize {
            width,
            height,
            logical,
        })
    }

    fn set_visible(&self, visible: bool) -> WebViewResult<()> {
        self.state.target.post(ToHelper::SetVisible(visible))
    }

    fn set_scale(&self, scale: f64) -> WebViewResult<()> {
        self.state.target.post(ToHelper::SetScale(scale))
    }

    fn dispatch(&self) -> Box<dyn WebViewDispatch> {
        Box::new(RemoteDispatch(self.state.target.clone()))
    }

    fn page_load(&self) -> PageLoadMonitor {
        self.state.page_load.clone()
    }

    fn file_dialogs(&self) -> Option<Rc<dyn FileDialogs>> {
        Some(self.state.clone())
    }

    fn set_title(&self, title: &str) -> WebViewResult<()> {
        self.state
            .target
            .post(ToHelper::SetTitle(title.to_string()))
    }

    fn set_file_drops(&self, on: bool) -> WebViewResult<()> {
        self.state.target.post(ToHelper::SetFileDrops(on))
    }

    fn start_file_drag(&self, paths: &[std::path::PathBuf]) -> WebViewResult<()> {
        let paths = paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        self.state.target.post(ToHelper::StartFileDrag(paths))
    }
}

impl FileDialogs for EditorState {
    fn show(&self, request: FileDialogRequest) -> PendingFileDialog {
        let id = self.next_dialog.get();
        self.next_dialog.set(id + 1);
        let (pending, answer) = PendingFileDialog::new();
        if let Err(error) = self.target.post(ToHelper::ShowFileDialog { id, request }) {
            log::warn!("editor helper: can't show a file dialog: {error}");
            return pending;
        }
        self.dialogs.borrow_mut().insert(id, answer);
        pending
    }
}

impl EditorState {
    /// Open dialogs resolve as cancelled.
    fn cancel_dialogs(&self) {
        // Taken out first: a dialog's answer wakes whoever awaits it, which may show
        // another.
        let open = std::mem::take(&mut *self.dialogs.borrow_mut());
        drop(open);
    }

    fn handle(&self, message: FromHelper) {
        match message {
            FromHelper::Ready { webkit_version } => {
                log::info!("editor helper ready (WebKitGTK {webkit_version})");
                self.ready.set(true);
            }
            FromHelper::PageLoadStarted => self.page_load.set(PageLoadState::Started),
            FromHelper::PageLoadFinished => self.page_load.set(PageLoadState::Finished),
            FromHelper::Ipc(body) => wxp::receive_ipc(&self.commands, body),
            FromHelper::ContentProcessGaveUp => {
                self.events.report(WebViewEvent::ContentProcessGaveUp);
            }
            FromHelper::FileDialogResult { id, paths } => {
                // Answering wakes whoever awaits the dialog, which may show another.
                let answer = self.dialogs.borrow_mut().remove(&id);
                if let Some(answer) = answer {
                    answer.answer(paths);
                }
            }
            FromHelper::WindowClosed => self.events.report(WebViewEvent::WindowClosed),
            FromHelper::FilesDropped(paths) => self.events.report(WebViewEvent::FilesDropped(
                paths.into_iter().map(std::path::PathBuf::from).collect(),
            )),
            FromHelper::Log { level, message } => {
                log::log!(level.into(), "editor helper: {message}");
            }
            // Answered on the reader thread.
            FromHelper::SchemeRequest { .. } => {}
        }
    }

    fn helper_exited(&self, exit: Option<HelperExit>) {
        self.target.alive.store(false, Ordering::Release);
        self.cancel_dialogs();
        let event = match exit {
            Some(HelperExit::Code(HelperExit::LIBRARY_MISSING)) if !self.ready.get() => {
                WebViewEvent::RuntimeUnavailable(RuntimeProblem::WebKitGtkMissing)
            }
            Some(HelperExit::Code(exit::NO_DISPLAY)) => {
                WebViewEvent::RuntimeUnavailable(RuntimeProblem::NoDisplay)
            }
            Some(HelperExit::Code(exit::PROTOCOL_MISMATCH)) => WebViewEvent::CreationFailed(
                "the editor helper is from another version of the plug-in".into(),
            ),
            Some(HelperExit::Code(exit::BAD_OPEN)) => {
                WebViewEvent::CreationFailed("the editor helper refused the editor".into())
            }
            _ => {
                log::error!(
                    "the editor helper ended ({})",
                    exit.map_or_else(|| "unknown".to_string(), |exit| exit.to_string())
                );
                WebViewEvent::BrowserProcessExited
            }
        };
        self.events.report(event);
    }
}

/// The helper's messages, on its reader thread.
struct Inbound {
    id: u64,
    schemes: Vec<(String, SchemeHandler)>,
    target: Arc<std::sync::OnceLock<Arc<Target>>>,
    pending: Arc<Pending>,
}

/// The helper's messages posted to the GUI thread and not yet taken by it. The run loop's
/// queue has no bound of its own: a page that sends without pause while the GUI thread is
/// held up would grow the host's memory for as long as that lasts. Past
/// [`MAX_QUEUED_MESSAGES`], the bound on the queue the other way, messages are dropped.
#[derive(Default)]
struct Pending {
    count: AtomicUsize,
    /// Messages are being dropped, which the log already says.
    dropping: AtomicBool,
}

/// One message's place among the [`Pending`], given back when the GUI thread has taken
/// the message or will never get it.
struct PendingSlot(Arc<Pending>);

impl Pending {
    /// A place for one more message, or `None` when the GUI thread is too far behind.
    fn admit(self: &Arc<Self>) -> Option<PendingSlot> {
        if self.count.load(Ordering::Acquire) >= MAX_QUEUED_MESSAGES {
            if !self.dropping.swap(true, Ordering::AcqRel) {
                log::warn!(
                    "editor helper: the GUI thread has {MAX_QUEUED_MESSAGES} of its messages \
                     waiting; dropping what the page sends until it catches up"
                );
            }
            return None;
        }
        self.dropping.store(false, Ordering::Release);
        self.count.fetch_add(1, Ordering::AcqRel);
        Some(PendingSlot(self.clone()))
    }
}

impl Drop for PendingSlot {
    fn drop(&mut self) {
        self.0.count.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Inbound {
    fn answer(
        &self,
        id: u64,
        scheme: &str,
        method: &str,
        path: &str,
        headers: &[(String, String)],
    ) {
        let (status, headers, body) = if scheme == wxp::CHANNEL_SCHEME {
            let channel_id = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(wxp::CHANNEL_ID_HEADER))
                .map(|(_, value)| value.as_str());
            let response = wxp::respond_to_channel_fetch(method, path, channel_id);
            (response.status, response.headers, response.body)
        } else if let Some((_, handler)) = self.schemes.iter().find(|(name, _)| name == scheme) {
            let response = handler(method, path);
            (
                response.status,
                response.headers,
                response.body.into_owned(),
            )
        } else {
            (404, Vec::new(), Vec::new())
        };
        let headers = headers
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect();
        if let Some(target) = self.target.get() {
            let _ = target.send(
                &ToHelper::SchemeResponse {
                    id,
                    status,
                    headers,
                },
                body,
                Vec::new(),
            );
        }
    }
}

impl HelperEvents for Inbound {
    fn message(&mut self, frame: Frame) {
        let message = match protocol::decode::<FromHelper>(&frame) {
            Ok(message) => message,
            Err(error) => {
                log::warn!("editor helper: unreadable message: {error}");
                return;
            }
        };
        if let FromHelper::SchemeRequest {
            id,
            scheme,
            method,
            path,
            headers,
        } = &message
        {
            self.answer(*id, scheme, method, path, headers);
            return;
        }
        let Some(slot) = self.pending.admit() else {
            return;
        };
        post_to_editor(self.id, move |editor| {
            // Given back once the message is handled, or when the closure is dropped
            // unrun (no run loop, or the editor closed).
            let _slot = slot;
            editor.handle(message);
        });
    }

    fn exited(&mut self, exit: Option<HelperExit>) {
        if let Some(target) = self.target.get() {
            target.alive.store(false, Ordering::Release);
        }
        post_to_editor(self.id, move |editor| editor.helper_exited(exit));
    }
}

/// Runs `f` on the GUI thread with editor `id`, if it is still open then.
fn post_to_editor(id: u64, f: impl FnOnce(&EditorState) + Send + 'static) {
    let posted = RunLoop::post(move |_| {
        let editor = EDITORS.with(|editors| editors.borrow().get(&id).and_then(Weak::upgrade));
        if let Some(editor) = editor {
            f(&editor);
        }
    });
    if posted.is_err() {
        log::warn!("editor helper: no run loop to deliver its message to");
    }
}

#[cfg(test)]
mod tests;
