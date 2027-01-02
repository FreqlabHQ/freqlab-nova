//! The plugin process: loads one plugin, answers the host's requests on its main thread,
//! and processes the host's blocks on an audio thread of its own.

use std::io;
#[cfg(unix)]
use std::os::fd::FromRawFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use nova_graph::{EventBuffer, Node, ProcessContext, Transport};

use super::block::{Block, Layout};
use super::protocol::{self, Reply, Request, recv_if_started_within, send, timed_out};
use crate::HostError;
use crate::format::{HostedPlugin, InProcessPlugin};
use crate::ipc::{self, Channel};

/// The descriptor the host hands its channel down on (Unix).
#[cfg(unix)]
pub(crate) const CHANNEL_FD: i32 = 3;
/// The names of the pipes the host made for the helper (Windows).
#[cfg(windows)]
pub(crate) const PIPES_ENV: &str = "NOVA_REMOTE_PIPES";
/// The host's process ID, which the helper watches to end with it (Windows: a process
/// there has no parent to ask about).
#[cfg(windows)]
pub(crate) const HOST_PROCESS_ENV: &str = "NOVA_REMOTE_HOST";
/// How long the child's main loop waits for a request before running the plugin's own
/// main-thread work (timers, editor events).
const IDLE: Duration = Duration::from_millis(10);
/// How long a request that has started arriving has to arrive whole. The host sends one
/// in a few writes; it is given far longer than a busy machine keeps it from the next.
const MESSAGE_TIME: Duration = Duration::from_secs(30);
/// How often the main loop looks at the size of its stderr file.
const STDERR_CHECK: Duration = Duration::from_secs(1);
/// Polls of the request word before the child's audio thread sleeps in the kernel.
const SPINS: u32 = 2_000;
/// How often the child looks whether the host that started it is still its parent.
#[cfg(unix)]
const HOST_CHECK: Duration = Duration::from_millis(500);
/// How long the main loop has to end by itself once the host is gone, before the process
/// is ended under it.
const ORPHAN_GRACE: Duration = Duration::from_secs(2);

/// The audio thread, while the plugin is active.
struct Audio {
    block: Arc<Block>,
    thread: std::thread::JoinHandle<Box<dyn Node>>,
}

struct Child {
    channel: Channel,
    loaded: Option<InProcessPlugin>,
    /// The node between `Activate` and `Attach`.
    node: Option<(Box<dyn Node>, Layout, f64)>,
    audio: Option<Audio>,
    requests: Vec<crate::HostRequest>,
    /// When the size of the stderr file was last looked at.
    stderr_checked: Instant,
    #[cfg(any(target_os = "macos", windows))]
    editor: Option<crate::editor_window::EditorWindow>,
    /// An editor has been opened: the window system's events are pumped from then on, with or without
    /// an editor open (see [`idle`](Self::idle)).
    #[cfg(any(target_os = "macos", windows))]
    windowed: bool,
    /// The editor is open in the host's window ([`Request::EmbedEditor`]).
    embedded: bool,
    /// The helper's window in the host's that the embedded editor is in (Windows).
    #[cfg(windows)]
    container: Option<super::embed_win::Container>,
}

/// The channel the host handed down: its socket at [`CHANNEL_FD`].
#[cfg(unix)]
fn host_channel() -> Option<Channel> {
    // SAFETY: the host passes its end of a socket pair at this descriptor.
    let stream = unsafe { UnixStream::from_raw_fd(CHANNEL_FD) };
    Channel::from_stream(stream).ok()
}

/// The channel the host made: the pipes [`PIPES_ENV`] names.
#[cfg(windows)]
fn host_channel() -> Option<Channel> {
    let names = std::env::var(PIPES_ENV).ok()?;
    Channel::connect(&names).ok()
}

/// Runs the plugin process on the channel the host handed down until the host closes it.
/// Returns the exit code.
pub(crate) fn run() -> i32 {
    ipc::prepare();
    crate::lv2::allow_toolkit_uis();
    #[cfg(windows)]
    no_crash_dialogs();
    #[cfg(windows)]
    per_monitor_dpi();
    exit_when_orphaned();
    let Some(channel) = host_channel() else {
        return 1;
    };
    let mut child = Child {
        channel,
        loaded: None,
        node: None,
        audio: None,
        requests: Vec::new(),
        stderr_checked: Instant::now(),
        #[cfg(any(target_os = "macos", windows))]
        editor: None,
        #[cfg(any(target_os = "macos", windows))]
        windowed: false,
        embedded: false,
        #[cfg(windows)]
        container: None,
    };
    let mut idled = Instant::now();
    loop {
        match next_request(&mut child.channel) {
            Ok(Some((request, frame))) => {
                let answered = request.is_answered();
                let (reply, payload) = child.handle(request, frame);
                // No limit: the host reads every answer it asked for, or ends this
                // process.
                if answered && send(&mut child.channel, &reply, &payload, &[]).is_err() {
                    break;
                }
                // Requests that follow one another are answered one after another: the
                // host waits on each, and the plugin's own work (its editor's drawing
                // above all) waits its turn, at most `IDLE`.
                if idled.elapsed() < IDLE {
                    continue;
                }
            }
            Ok(None) => {}
            // The host is gone (or sent garbage): nothing left to serve.
            Err(_) => break,
        }
        child.idle();
        idled = Instant::now();
    }
    child.stop_audio();
    // The plugin goes first, then the modules it came from, as a host quitting unloads.
    drop(child);
    #[cfg(feature = "vst3")]
    crate::vst3::unload_modules();
    0
}

/// Ends this process once the host that started it is gone, from a thread of its own.
///
/// The main loop ends at the end of the host's stream, and a host that stops normally
/// kills a child that doesn't. A host that crashed can't, and a main thread stuck in the
/// plugin never reads the stream (nor does `stop_audio` return while the audio thread is
/// stuck in `process`): without this the child would outlive its host for good.
#[cfg(unix)]
fn exit_when_orphaned() {
    // SAFETY: `getppid` takes nothing and can't fail.
    let parent = || unsafe { libc::getppid() };
    let host = parent();
    let watch = move || {
        while parent() == host {
            std::thread::sleep(HOST_CHECK);
        }
        std::thread::sleep(ORPHAN_GRACE);
        // SAFETY: `_exit` ends the process without running the plugin's exit handlers,
        // which a stuck plugin could hang in too.
        unsafe { libc::_exit(1) }
    };
    // Without the thread the child still serves; it only can't end itself.
    if let Err(error) = std::thread::Builder::new()
        .name("nova-host-watch".into())
        .spawn(watch)
    {
        log::warn!(target: "nova_plugin_host::remote", "no host watch thread: {error}");
    }
}

/// Windows: a plugin that crashes ends the helper at once, with no error dialog or
/// reporting keeping the dying process (and its end of the pipes) open, so the host sees
/// the crash and restarts it.
#[cfg(windows)]
fn no_crash_dialogs() {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
    };
    // SAFETY: sets this process's error mode; no pointers.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX)
    };
}

/// Windows: editors draw at each monitor's own scale, as in a per-monitor DPI aware host
/// (DAWs are), and window positions are physical pixels, which the host measures in too.
/// Before any plugin loads: a plugin reads the scale it is given as it starts.
#[cfg(windows)]
fn per_monitor_dpi() {
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    // SAFETY: one of the system's awareness contexts. Refused once the awareness is set
    // (by a manifest), which keeps that one.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// The host's process ID, as it passed it.
#[cfg(windows)]
fn host_process() -> Option<u32> {
    std::env::var(HOST_PROCESS_ENV).ok()?.parse().ok()
}

/// As on Unix, watching the host's process ([`HOST_PROCESS_ENV`]) instead of the parent:
/// its handle is signalled when it ends, and this process then ends without running the
/// plugin's exit handlers.
#[cfg(windows)]
fn exit_when_orphaned() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, TerminateProcess,
        WaitForSingleObject,
    };
    let Some(host) = host_process() else {
        return;
    };
    // SAFETY: opening a process by ID for waiting only.
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, host) };
    if process.is_null() {
        log::warn!(target: "nova_plugin_host::remote", "can't watch the host: {}", io::Error::last_os_error());
        return;
    }
    let process = process as usize;
    let watch = move || {
        // SAFETY: the process handle opened above, owned by this thread.
        unsafe {
            WaitForSingleObject(process as windows_sys::Win32::Foundation::HANDLE, INFINITE);
            CloseHandle(process as windows_sys::Win32::Foundation::HANDLE);
        }
        std::thread::sleep(ORPHAN_GRACE);
        // SAFETY: ends this process at once, without the plugin's exit handlers.
        unsafe { TerminateProcess(GetCurrentProcess(), 1) };
    };
    // Without the thread the child still serves; it only can't end itself.
    if let Err(error) = std::thread::Builder::new()
        .name("nova-host-watch".into())
        .spawn(watch)
    {
        log::warn!(target: "nova_plugin_host::remote", "no host watch thread: {error}");
    }
}

/// The host's next request, or `None` when none starts within [`IDLE`]. A request that
/// has started is read whole however long the host takes between its writes (up to
/// [`MESSAGE_TIME`]): cutting it would put the channel out of step, and the child would
/// take a slow host for a gone one and exit.
fn next_request(channel: &mut Channel) -> io::Result<Option<(Request, ipc::Frame)>> {
    match recv_if_started_within::<Request>(channel, IDLE, MESSAGE_TIME) {
        Ok(request) => Ok(Some(request)),
        Err(error) if timed_out(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

impl Child {
    fn handle(&mut self, request: Request, frame: ipc::Frame) -> (Reply, Vec<u8>) {
        match self.answer(request, frame) {
            Ok(answer) => answer,
            Err(error) => (Reply::Error(error.to_string()), Vec::new()),
        }
    }

    fn plugin(&mut self) -> Result<&mut dyn HostedPlugin, HostError> {
        self.loaded
            .as_mut()
            .map(InProcessPlugin::hosted_mut)
            .ok_or(HostError::InvalidArgument("no plugin loaded".into()))
    }

    fn answer(
        &mut self,
        request: Request,
        frame: ipc::Frame,
    ) -> Result<(Reply, Vec<u8>), HostError> {
        let done = |reply| Ok((reply, Vec::new()));
        match request {
            Request::Load { description, host } => {
                let loaded = InProcessPlugin::load(&description, &host)?;
                let has_gui = loaded.has_editor();
                self.loaded = Some(loaded);
                let name = self.plugin()?.name();
                done(Reply::Loaded { name, has_gui })
            }
            Request::Params => done(Reply::Params(self.plugin()?.params())),
            Request::ParamValue(id) => done(Reply::Value(self.plugin()?.param_value(id))),
            Request::SetParam(id, value) => {
                self.plugin()?.set_param(id, value)?;
                done(Reply::Done)
            }
            Request::SetOffline(offline) => {
                self.plugin()?.set_offline(offline)?;
                done(Reply::Done)
            }
            Request::EmbedEditor { parent } => self.embed_editor(parent),
            Request::SetEditorSize { width, height } => {
                let loaded = self.loaded_mut()?;
                loaded.set_editor_size(width, height)?;
                let (width, height) = loaded.editor_size().unwrap_or((width, height));
                #[cfg(windows)]
                if let Some(container) = &self.container {
                    container.resize(width, height);
                }
                done(Reply::Editor { width, height })
            }
            Request::AdjustEditorSize { width, height } => {
                let (width, height) = self.loaded_mut()?.adjust_editor_size(width, height);
                done(Reply::Editor { width, height })
            }
            Request::Presets => done(Reply::Presets(self.plugin()?.presets())),
            Request::SetMenuItems(items) => {
                self.plugin()?.set_context_menu_items(&items);
                done(Reply::Done)
            }
            Request::PopupMenu(target) => done(Reply::Menu(self.plugin()?.popup_menu(target))),
            Request::ChooseMenuItem(target, choice) => {
                self.plugin()?.choose_context_menu_item(target, choice)?;
                done(Reply::Done)
            }
            Request::LoadPreset(preset) => {
                self.plugin()?.load_preset(&preset)?;
                done(Reply::Done)
            }
            Request::ParamToText(id, value) => {
                done(Reply::Text(self.plugin()?.param_to_text(id, value)))
            }
            Request::TextToParam(id, text) => {
                done(Reply::Value(self.plugin()?.text_to_param(id, &text)))
            }
            Request::Tail(sample_rate) => {
                let plugin = self.plugin()?;
                done(Reply::Tail {
                    tail: plugin.tail(sample_rate),
                    estimate: plugin.tail_is_estimate(),
                })
            }
            Request::RemoteControls => {
                done(Reply::RemoteControls(self.plugin()?.remote_control_pages()))
            }
            Request::NoteNames => done(Reply::NoteNames(self.plugin()?.note_names())),
            Request::VoiceInfo => done(Reply::Voices(self.plugin()?.voice_info())),
            Request::SetTrackInfo(info) => done(Reply::Flag(self.plugin()?.set_track_info(&info))),
            Request::CanSavePresets => done(Reply::Flag(self.plugin()?.can_save_presets())),
            Request::SavePreset(name) => done(Reply::Preset(self.plugin()?.save_preset(&name)?)),
            Request::DeletePreset(preset) => {
                self.plugin()?.delete_preset(&preset)?;
                done(Reply::Done)
            }
            Request::SetEditorScale(scale) => {
                done(Reply::Flag(self.loaded_mut()?.set_editor_scale(scale)))
            }
            Request::SaveState => Ok((Reply::State, self.plugin()?.save_state()?)),
            Request::LoadState => {
                self.plugin()?.load_state(&frame.payload)?;
                done(Reply::Done)
            }
            Request::ConfigurePorts(requests) => {
                self.plugin()?.configure_ports(&requests)?;
                done(Reply::Done)
            }
            Request::PortShapes => done(Reply::Shapes(self.plugin()?.port_shapes())),
            Request::NotePorts => done(Reply::NotePorts(self.plugin()?.note_ports())),
            Request::Activate {
                sample_rate,
                max_block,
            } => {
                self.stop_audio();
                // A node the host never attached (its side of the activation failed)
                // still holds the plugin active.
                self.node = None;
                let node = self.plugin()?.activate(sample_rate, max_block)?;
                let layout = node.layout();
                let latency = node.latency();
                self.node = Some((
                    node,
                    Layout::new(
                        layout.audio_inputs as usize,
                        layout.audio_outputs as usize,
                        max_block as usize,
                    ),
                    sample_rate,
                ));
                done(Reply::Activated {
                    inputs: layout.audio_inputs,
                    outputs: layout.audio_outputs,
                    latency,
                })
            }
            Request::Attach => {
                let (node, layout, sample_rate) = self.node.take().ok_or(HostError::Inactive)?;
                let block = Arc::new(
                    Block::receive(protocol::passed(frame), layout)
                        .map_err(|error| HostError::InvalidArgument(error.to_string()))?,
                );
                let serving = block.clone();
                let thread = std::thread::Builder::new()
                    .name("nova-remote-audio".into())
                    .spawn(move || serve(&serving, node, sample_rate))
                    .map_err(|error| HostError::Remote(format!("no audio thread: {error}")))?;
                self.audio = Some(Audio { block, thread });
                done(Reply::Done)
            }
            Request::Deactivate => {
                self.stop_audio();
                self.node = None;
                done(Reply::Done)
            }
            Request::Poll(ids) => {
                self.poll_plugin();
                let plugin = self.plugin()?;
                let values = ids
                    .into_iter()
                    .map(|id| (id, plugin.param_value(id)))
                    .collect();
                done(Reply::Polled {
                    requests: std::mem::take(&mut self.requests),
                    values,
                })
            }
            Request::OpenEditor { title } => self.open_editor(&title),
            Request::CloseEditor => {
                self.close_editor();
                done(Reply::Done)
            }
            Request::PlaceEditor { x, y, focus } => {
                self.place_editor(x, y, focus);
                done(Reply::Done)
            }
            Request::MoveEditor { x, y } => {
                self.place_editor(x, y, false);
                done(Reply::Done)
            }
            Request::EditorPosition => {
                #[cfg(any(target_os = "macos", windows))]
                let at = self.editor.as_ref().map(|window| window.top_left());
                #[cfg(not(any(target_os = "macos", windows)))]
                let at = None;
                done(Reply::Position(at))
            }
        }
    }

    #[cfg(any(target_os = "macos", windows))]
    fn open_editor(&mut self, title: &str) -> Result<(Reply, Vec<u8>), HostError> {
        self.close_editor();
        let loaded = self
            .loaded
            .as_mut()
            .ok_or(HostError::InvalidArgument("no plugin loaded".into()))?;
        crate::editor_window::become_accessory_app()?;
        self.windowed = true;
        let window = crate::editor_window::EditorWindow::new(title)?;
        let (width, height) = loaded.open_editor(window.parent())?;
        if loaded.editor_has_own_window() {
            // The editor made a window of its own: the helper's goes unshown.
            window.close();
            self.embedded = true;
            return Ok((Reply::OwnWindow, Vec::new()));
        }
        window.set_floating(true);
        #[cfg(windows)]
        if let Some(host) = host_process() {
            window.float_with(host);
        }
        window.show(width, height);
        self.editor = Some(window);
        Ok((Reply::Editor { width, height }, Vec::new()))
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    fn open_editor(&mut self, _title: &str) -> Result<(Reply, Vec<u8>), HostError> {
        Err(HostError::Unsupported("remote editors on this platform"))
    }

    /// Moves the editor's window to `x`, `y`, bringing it to the front when `focus`.
    fn place_editor(&self, x: f64, y: f64, focus: bool) {
        #[cfg(any(target_os = "macos", windows))]
        if let Some(window) = &self.editor {
            window.place(x, y, focus);
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        let _ = (x, y, focus);
    }

    /// The loaded plugin, for the editor's calls.
    fn loaded_mut(&mut self) -> Result<&mut InProcessPlugin, HostError> {
        self.loaded
            .as_mut()
            .ok_or(HostError::InvalidArgument("no plugin loaded".into()))
    }

    /// Opens the editor in the host's X11 window `parent`: an X11 window can be the child
    /// of another process's, so the plugin takes it as its parent as it would its own.
    #[cfg(target_os = "linux")]
    fn embed_editor(&mut self, parent: u64) -> Result<(Reply, Vec<u8>), HostError> {
        self.close_editor();
        let handle = raw_window_handle::RawWindowHandle::Xlib(
            raw_window_handle::XlibWindowHandle::new(parent as std::ffi::c_ulong),
        );
        let loaded = self.loaded_mut()?;
        let (width, height) = loaded.open_editor(handle)?;
        let hints = loaded.editor_resize_hints();
        let own_window = loaded.editor_has_own_window();
        self.embedded = true;
        if own_window {
            return Ok((Reply::OwnWindow, Vec::new()));
        }
        Ok((
            Reply::Embedded {
                width,
                height,
                hints,
            },
            Vec::new(),
        ))
    }

    /// Opens the editor in a window of the helper's made a child of the host's HWND
    /// `parent` (see [`embed_win`](super::embed_win)).
    #[cfg(windows)]
    fn embed_editor(&mut self, parent: u64) -> Result<(Reply, Vec<u8>), HostError> {
        self.close_editor();
        let container = super::embed_win::Container::new(parent)?;
        let loaded = self.loaded_mut()?;
        let (width, height) = loaded.open_editor(container.parent())?;
        let hints = loaded.editor_resize_hints();
        let own_window = loaded.editor_has_own_window();
        self.embedded = true;
        // Its windows are this thread's: their messages are handled between requests.
        self.windowed = true;
        if own_window {
            return Ok((Reply::OwnWindow, Vec::new()));
        }
        container.resize(width, height);
        self.container = Some(container);
        Ok((
            Reply::Embedded {
                width,
                height,
                hints,
            },
            Vec::new(),
        ))
    }

    /// Elsewhere another process's window can't be an editor's parent.
    #[cfg(not(any(target_os = "linux", windows)))]
    fn embed_editor(&mut self, _parent: u64) -> Result<(Reply, Vec<u8>), HostError> {
        Err(HostError::Unsupported(
            "embedding a remote editor on this platform",
        ))
    }

    fn close_editor(&mut self) {
        if std::mem::take(&mut self.embedded)
            && let Some(loaded) = &mut self.loaded
        {
            loaded.close_editor();
        }
        // The editor is gone from it: the container goes.
        #[cfg(windows)]
        drop(self.container.take());
        #[cfg(any(target_os = "macos", windows))]
        if let Some(window) = self.editor.take() {
            if let Some(loaded) = &mut self.loaded {
                loaded.close_editor();
            }
            window.close();
        }
    }

    /// The plugin's main-thread work; an editor asking to resize gets its window resized
    /// (the request still goes to the host, which may follow it).
    fn poll_plugin(&mut self) {
        let Some(loaded) = &mut self.loaded else {
            return;
        };
        let requests = loaded.hosted_mut().poll();
        // An embedded editor's container follows the size the editor asked for.
        #[cfg(windows)]
        if let Some(container) = &self.container {
            for request in &requests {
                if let crate::HostRequest::GuiResize { width, height } = request {
                    container.resize(*width, *height);
                }
            }
        }
        #[cfg(any(target_os = "macos", windows))]
        if let Some(window) = &self.editor {
            for request in &requests {
                if let crate::HostRequest::GuiResize { width, height } = request {
                    if let Err(error) = loaded.set_editor_size(*width, *height) {
                        log::debug!(
                            target: "nova_plugin_host::remote",
                            "the editor refused the size it asked for: {error}"
                        );
                    }
                    window.resize(*width, *height);
                }
            }
        }
        self.requests.extend(requests);
    }

    /// Between requests: the plugin's own main-thread work and the editor's events.
    fn idle(&mut self) {
        self.poll_plugin();
        if self.stderr_checked.elapsed() >= STDERR_CHECK {
            self.stderr_checked = Instant::now();
            crate::files::trim_own_stderr();
        }
        // Still after the editor closed: closing its window is only drawn at the next pump,
        // and a process that stops pumping leaves the window on screen, unresponsive.
        #[cfg(any(target_os = "macos", windows))]
        if self.windowed {
            crate::editor_window::pump();
        }
        #[cfg(windows)]
        if let Some(window) = &self.editor {
            window.restack();
        }
        #[cfg(any(target_os = "macos", windows))]
        if self.editor.as_ref().is_some_and(|window| !window.is_open()) {
            self.close_editor();
            self.requests
                .push(crate::HostRequest::GuiClosed { destroyed: true });
        }
    }

    fn stop_audio(&mut self) {
        if let Some(audio) = self.audio.take() {
            let control = audio.block.control();
            control.stop.store(1, Ordering::SeqCst);
            audio.block.signals().request.wake(&control.request);
            // Dropped here, on the main thread: deactivating is a main-thread call.
            drop(audio.thread.join());
        }
    }
}

/// The child's audio thread: waits for each block the host asks for, runs the plugin's
/// node on it and hands it back. Returns the node when the host stops it.
fn serve(block: &Block, mut node: Box<dyn Node>, sample_rate: f64) -> Box<dyn Node> {
    let layout = block.layout();
    realtime::promote(Duration::from_secs_f64(
        layout.max_block as f64 / sample_rate,
    ));
    let control = block.control();
    let signals = block.signals();
    let mut inputs = vec![vec![0.0_f32; layout.max_block]; layout.inputs];
    let mut outputs = vec![vec![0.0_f32; layout.max_block]; layout.outputs];
    let (mut events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
    let mut transport: Option<Transport> = None;
    // A restarted child picks up where the host's counter is.
    let mut last = control.request.load(Ordering::Acquire);
    control.done.store(last, Ordering::Release);
    control.ready.store(1, Ordering::Release);
    // The host's main thread waits for it after attaching.
    signals.ready.wake(&control.ready);
    loop {
        if control.stop.load(Ordering::Acquire) != 0 {
            break;
        }
        let request = control.request.load(Ordering::Acquire);
        if request == last {
            let mut spins = 0;
            while spins < SPINS && control.request.load(Ordering::Acquire) == last {
                std::hint::spin_loop();
                spins += 1;
            }
            if spins == SPINS {
                control.child_sleeping.store(1, Ordering::SeqCst);
                if control.request.load(Ordering::SeqCst) == last
                    && control.stop.load(Ordering::SeqCst) == 0
                {
                    signals
                        .request
                        .wait(&control.request, last, Duration::from_millis(100));
                }
                control.child_sleeping.store(0, Ordering::SeqCst);
            }
            continue;
        }
        let (frames, reset) = block.read_request(&mut inputs, &mut events_in, &mut transport);
        if reset {
            node.reset();
        }
        for output in &mut outputs {
            output[..frames].fill(0.0);
        }
        events_out.clear();
        let mut context = ProcessContext::new(
            frames,
            &inputs,
            &mut outputs,
            &events_in,
            &mut events_out,
            transport.as_ref(),
        );
        node.process(&mut context);
        block.write_reply(frames, &outputs, &events_out);
        control.done.store(request, Ordering::SeqCst);
        if control.host_sleeping.load(Ordering::SeqCst) != 0 {
            signals.done.wake(&control.done);
        }
        last = request;
    }
    control.ready.store(0, Ordering::Release);
    node
}

mod realtime {
    use std::time::Duration;

    /// Asks the scheduler to treat this thread as an audio thread with `period` between
    /// blocks (best effort: a failure leaves it a normal thread).
    #[cfg(target_os = "macos")]
    #[expect(
        deprecated,
        reason = "libc points at the mach2 crate for these; the calls are stable"
    )]
    pub(super) fn promote(period: Duration) {
        let mut timebase = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: an out-struct.
        if unsafe { libc::mach_timebase_info(&mut timebase) } != 0 || timebase.numer == 0 {
            return;
        }
        let ticks = |time: Duration| {
            (time.as_nanos() as u64 * u64::from(timebase.denom) / u64::from(timebase.numer))
                .min(u64::from(u32::MAX)) as u32
        };
        // Set up like CoreAudio's own IO threads: computation up to half the period, and
        // the whole period as the constraint.
        let period = period.clamp(Duration::from_micros(500), Duration::from_millis(100));
        let mut policy = libc::thread_time_constraint_policy {
            period: ticks(period),
            computation: ticks(period / 2),
            constraint: ticks(period),
            preemptible: 1,
        };
        // SAFETY: this thread's own port and a policy of the declared size.
        let result = unsafe {
            libc::thread_policy_set(
                libc::pthread_mach_thread_np(libc::pthread_self()),
                libc::THREAD_TIME_CONSTRAINT_POLICY as libc::thread_policy_flavor_t,
                &mut policy as *mut _ as libc::thread_policy_t,
                libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT,
            )
        };
        if result != 0 {
            log::debug!(
                target: "nova_plugin_host::remote",
                "couldn't make the remote audio thread real-time ({result})"
            );
        }
    }

    /// Windows: the thread joins MMCSS's "Pro Audio" task, as audio drivers' threads do
    /// (best effort: without it, it stays a normal thread). The registration lasts as long
    /// as the thread.
    #[cfg(windows)]
    pub(super) fn promote(_period: Duration) {
        use windows_sys::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
        let task: Vec<u16> = "Pro Audio".encode_utf16().chain(Some(0)).collect();
        let mut index = 0;
        // SAFETY: a NUL-terminated task name and an out-value.
        let registered = unsafe { AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index) };
        if registered.is_null() {
            log::debug!(
                target: "nova_plugin_host::remote",
                "couldn't make the remote audio thread real-time ({})",
                std::io::Error::last_os_error()
            );
        }
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    pub(super) fn promote(_period: Duration) {
        let param = libc::sched_param { sched_priority: 70 };
        // SAFETY: this thread; refused without the privilege (rtkit or limits), which
        // leaves it a normal thread.
        let result =
            unsafe { libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param) };
        if result != 0 {
            log::debug!(
                target: "nova_plugin_host::remote",
                "couldn't make the remote audio thread real-time ({result})"
            );
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    /// `request` as the host puts it on the wire.
    fn wire_bytes(request: &Request) -> Vec<u8> {
        let (mut encoder, decoder) = Channel::pair().unwrap();
        send(&mut encoder, request, &[], &[]).unwrap();
        drop(encoder);
        let mut bytes = Vec::new();
        decoder.stream().read_to_end(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn a_request_the_host_is_held_up_in_is_read_whole_and_the_next_one_follows() {
        let (host, mut child) = Channel::pair().unwrap();
        let first = wire_bytes(&Request::ParamToText(7, 0.5));
        let second = wire_bytes(&Request::Params);
        // A host preempted after a request's first byte, for many times the child's idle
        // wait (a loaded machine does this between the writes of one message).
        host.stream().write_all(&first[..1]).unwrap();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(IDLE * 10);
            host.stream().write_all(&first[1..]).unwrap();
            host.stream().write_all(&second).unwrap();
            host
        });
        let request = next_request(&mut child).unwrap();
        assert!(
            matches!(request, Some((Request::ParamToText(7, 0.5), _))),
            "{request:?}"
        );
        let request = next_request(&mut child).unwrap();
        assert!(
            matches!(request, Some((Request::Params, _))),
            "the channel is still in step: {request:?}"
        );
        drop(writer.join().unwrap());
        // The main loop goes on through idle waits until the stream ends: a process
        // another test forks meanwhile holds a copy of the host's end until it execs, so
        // the end can come after more than one wait.
        let deadline = Instant::now() + Duration::from_secs(10);
        let end = loop {
            match next_request(&mut child) {
                Ok(None) if Instant::now() < deadline => {}
                other => break other,
            }
        };
        assert_eq!(
            end.unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof,
            "a host that is gone ends the child"
        );
    }
}
