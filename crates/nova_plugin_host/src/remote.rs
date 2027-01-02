//! Out-of-process hosting (Unix and Windows): a plugin in a helper process of its own, so a crash or
//! hang takes down the helper, not the host.
//!
//! - The helper is any program that calls [`helper_main`](crate::helper_main)
//!   first thing (the `nova-plugin-scanner` binary does): started with
//!   [`REMOTE_ARG`], it loads one plugin of any format and serves it.
//! - **Main thread**: parameters, state, port layouts, activation, polling and the editor
//!   are requests over a channel ([`crate::ipc::Channel`]: a Unix socket, or a pair of
//!   named pipes on Windows), each with a time limit.
//! - **Audio**: [`RemoteProcessor`] is a graph node. Each block's audio, events (notes,
//!   MIDI, SysEx, parameter changes) and transport go through shared memory; the audio
//!   thread bumps a counter, wakes the helper's audio thread only if it sleeps, and waits
//!   for the answer (spinning briefly, then a futex-style wait with a deadline: see
//!   [`crate::ipc`]). Nothing allocates, locks or makes a system call in the steady state
//!   but those two wakes. A block the helper doesn't finish by the deadline is silent,
//!   and the next blocks are silent until it catches up (a dropout, never a stall).
//! - **Crashes**: a helper that dies, or doesn't finish a block for
//!   [`RemoteOptions::hang_timeout`], is detected by [`RemotePlugin::poll`] (or the call
//!   that found it). The processor goes silent and `poll` reports
//!   [`HostRequest::Crashed`]; with [`OnCrash::Restart`] a new helper is started with the
//!   last state, parameters, port layouts and activation, on the same shared memory, so
//!   the node in the graph keeps working ([`HostRequest::Restarted`]).
//! - **Editor**: on macOS and Windows the helper opens the plugin's editor in a window of
//!   its own ([`RemotePlugin::open_editor`]): AppKit can't put one process's view inside
//!   another process's window without private API, and on Windows doing so ties the two
//!   processes' input together, so a hung plugin would freeze the host's window. On Linux
//!   it embeds in the host's X11 window ([`RemotePlugin::embed_editor`]).

pub(crate) mod block;
mod budget;
mod cache;
pub(crate) mod child;
mod editor;
mod options;
mod poll;
mod process;
mod processor;
pub(crate) mod protocol;

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use nova_graph::{EventBuffer, Node};

use self::block::{Block, Layout};
pub use self::budget::BlockBudget;
pub use self::options::{OnCrash, RemoteOptions};
use self::process::{Process, io_error};
use self::processor::AudioLink;
pub use self::processor::RemoteProcessor;
use self::protocol::{Reply, Request, recv, recv_if_started_within, send, timed_out};
use crate::error::millis;
use crate::format::HostedPlugin;
use crate::ipc;
use crate::{
    CrashInfo, HostError, HostInfo, HostRequest, ParamInfo, PluginDescription, PortRequest,
    PortShapes,
};

/// The argument that makes a program serve one plugin for a host.
pub const REMOTE_ARG: &str = "--nova-host-plugin";

/// How long a poll waits for a state snapshot's answer: barely, so the main thread isn't
/// held while the helper saves. A later poll, which doesn't wait, reads it. One still
/// unanswered after [`RemoteOptions::call_timeout`] is a hung helper.
const SNAPSHOT_WAIT: Duration = Duration::from_millis(1);

/// A state snapshot that was asked for and whose answer hasn't been read.
struct DueSnapshot {
    /// The parameters set before asking, which that state will hold.
    params: Vec<(u32, f64)>,
    asked: Instant,
}

/// What looking for a due snapshot's answer found.
enum Snapshot {
    Taken,
    /// The helper is still saving.
    StillDue,
    /// The helper was gone; the crash policy has run.
    Lost(CrashInfo),
}

/// What the plugin was activated with, and the latency the node in the graph was made
/// with.
#[derive(Clone, Copy)]
struct Activation {
    sample_rate: f64,
    max_block: u32,
    latency: u32,
}

struct Inner {
    options: RemoteOptions,
    description: PluginDescription,
    host: HostInfo,
    process: Option<Process>,
    name: String,
    has_gui: bool,
    link: Option<Arc<AudioLink>>,
    activation: Option<Activation>,
    /// Offline rendering: told to the helper, kept by each activation's link, and
    /// restored with the rest after a restart.
    offline: bool,
    /// The host's context-menu items, restored after a restart.
    menu: Vec<crate::MenuItem>,
    /// What a restart restores: the port layouts asked for, the last state seen, and
    /// parameters set since.
    ports: Vec<PortRequest>,
    state: Option<Vec<u8>>,
    params_since: Vec<(u32, f64)>,
    state_stale: bool,
    state_read: Option<Instant>,
    snapshot_due: Option<DueSnapshot>,
    /// When the poll whose answer hasn't been read was asked ([`poll`](poll)).
    poll_owed: Option<Instant>,
    /// The parameter list and value texts already asked for.
    cache: cache::ParamCache,
    restarts: u32,
    crashed: Option<CrashInfo>,
    restarting: bool,
    /// The block the helper has been working on, and since when.
    stall: Option<(u32, Instant)>,
    reports: Vec<HostRequest>,
    /// The editor embedded in the host's window, while it is open.
    embedded: Option<editor::Embedded>,
    /// The editor is open in a window it made itself.
    own_window: bool,
}

impl Inner {
    /// Starts a helper process and loads `description` in it.
    fn load(
        description: &PluginDescription,
        host: &HostInfo,
        options: RemoteOptions,
    ) -> Result<Self, HostError> {
        options.check()?;
        ipc::prepare();
        let mut plugin = Self {
            options,
            description: description.clone(),
            host: host.clone(),
            process: None,
            name: description.name.clone(),
            has_gui: false,
            link: None,
            activation: None,
            offline: false,
            menu: Vec::new(),
            ports: Vec::new(),
            state: None,
            params_since: Vec::new(),
            state_stale: false,
            state_read: None,
            snapshot_due: None,
            poll_owed: None,
            cache: cache::ParamCache::default(),
            restarts: 0,
            crashed: None,
            restarting: false,
            stall: None,
            reports: Vec::new(),
            embedded: None,
            own_window: false,
        };
        // A failed first load is the caller's error, not a crash to recover from.
        plugin.restarting = true;
        let started = plugin.start();
        plugin.restarting = false;
        started?;
        Ok(plugin)
    }

    fn start(&mut self) -> Result<(), HostError> {
        // A new helper has no editor open, owes no answer, and is asked afresh.
        self.poll_owed = None;
        self.cache.clear();
        self.embedded = None;
        self.own_window = false;
        self.process = Some(Process::spawn(&self.options)?);
        let reply = self.call_with(
            Request::Load {
                description: Box::new(self.description.clone()),
                host: self.host.clone(),
            },
            &[],
            &[],
            self.options.load_timeout,
        )?;
        if let (Reply::Loaded { name, has_gui }, _) = reply {
            if !name.is_empty() {
                self.name = name;
            }
            self.has_gui = has_gui;
        }
        Ok(())
    }

    /// Activates the plugin in the helper: its audio input and output channels and its
    /// latency, as the helper answers them (unchecked).
    fn call_activate(
        &mut self,
        sample_rate: f64,
        max_block: u32,
    ) -> Result<(u32, u32, u32), HostError> {
        let (reply, _) = self.call(
            Request::Activate {
                sample_rate,
                max_block,
            },
            &[],
        )?;
        match reply {
            Reply::Activated {
                inputs,
                outputs,
                latency,
            } => Ok((inputs, outputs, latency)),
            _ => Err(HostError::Remote("unexpected answer to activate".into())),
        }
    }

    /// Sends a request the helper doesn't answer.
    fn tell(&mut self, request: Request) -> Result<(), HostError> {
        let Some(process) = &mut self.process else {
            return Err(HostError::Crashed(self.crashed.clone().unwrap_or_default()));
        };
        match send(&mut process.channel, &request, &[], &[]) {
            Ok(()) => Ok(()),
            Err(error) => {
                let hung = timed_out(&error);
                let crash = self.lost(hung);
                Err(if hung {
                    HostError::TimedOut {
                        call: request_name(&request).into(),
                        millis: millis(self.options.call_timeout),
                    }
                } else {
                    HostError::Crashed(crash)
                })
            }
        }
    }

    fn call(&mut self, request: Request, payload: &[u8]) -> Result<(Reply, Vec<u8>), HostError> {
        let timeout = self.options.call_timeout;
        self.call_with(request, payload, &[], timeout)
    }

    fn call_with(
        &mut self,
        request: Request,
        payload: &[u8],
        passed: &[protocol::Passed],
        timeout: Duration,
    ) -> Result<(Reply, Vec<u8>), HostError> {
        let name = request_name(&request);
        // Answers come in the order of the requests: an owed poll's or a snapshot's comes
        // first.
        if matches!(self.settle_poll(timeout), poll::Owed::Pending) {
            self.poll_owed = None;
            self.lost(true);
            return Err(HostError::TimedOut {
                call: name.into(),
                millis: millis(timeout),
            });
        }
        if self.snapshot_due.is_some() {
            match self.take_snapshot(timeout) {
                Snapshot::Taken => {}
                Snapshot::StillDue => {
                    self.lost(true);
                    return Err(HostError::TimedOut {
                        call: name.into(),
                        millis: millis(timeout),
                    });
                }
                Snapshot::Lost(crash) => return Err(HostError::Crashed(crash)),
            }
        }
        let Some(process) = &mut self.process else {
            return Err(HostError::Crashed(self.crashed.clone().unwrap_or_default()));
        };
        let result = send(&mut process.channel, &request, payload, passed)
            .and_then(|()| recv::<Reply>(&mut process.channel, Some(timeout)));
        match result {
            Ok((Reply::Error(message), _)) => Err(HostError::Remote(message)),
            Ok((reply, frame)) => Ok((reply, frame.payload)),
            Err(error) => {
                // A helper that exited without its channel closing (a handle to it left
                // open elsewhere) crashed; it didn't hang.
                let timed_out = timed_out(&error) && !self.exited();
                let crash = self.lost(timed_out);
                Err(if timed_out {
                    HostError::TimedOut {
                        call: name.into(),
                        millis: millis(timeout),
                    }
                } else {
                    HostError::Crashed(crash)
                })
            }
        }
    }

    /// The helper died or hung: stop it, silence the audio, and restart if allowed.
    fn lost(&mut self, kill: bool) -> CrashInfo {
        if let Some(link) = &self.link {
            link.block.control().ready.store(0, Ordering::Release);
        }
        let info = self
            .process
            .take()
            .map_or_else(CrashInfo::default, |process| process.end(kill));
        log::warn!(target: "nova_plugin_host::remote", "{}: {info}", self.name);
        if self.restarting {
            // The restart's own helper went: the restart fails, and the crash it followed
            // stays the one reported.
            return info;
        }
        self.crashed = Some(info.clone());
        self.stall = None;
        self.poll_owed = None;
        // An answer that will never come: what was set before asking is restored again.
        if let Some(due) = self.snapshot_due.take() {
            let mut before = due.params;
            before.append(&mut self.params_since);
            self.params_since = before;
        }
        self.reports.push(HostRequest::Crashed(info.clone()));
        if let OnCrash::Restart { max_restarts } = self.options.on_crash
            && self.restarts < max_restarts
        {
            self.restarts += 1;
            self.restarting = true;
            let restarted = self.restore();
            self.restarting = false;
            match restarted {
                Ok(latency) => {
                    self.crashed = None;
                    self.reports.push(HostRequest::Restarted);
                    // The graph node keeps the latency it was made with; as with an
                    // in-process plugin, re-activating makes a node with the new one.
                    if latency != self.activation.map(|activation| activation.latency) {
                        self.reports.push(HostRequest::LatencyChanged);
                    }
                }
                Err(error) => {
                    log::warn!(
                        target: "nova_plugin_host::remote",
                        "{}: restart failed: {error}",
                        self.name
                    );
                    if let Some(process) = self.process.take() {
                        process.end(true);
                    }
                }
            }
        }
        info
    }

    /// A new helper with the last state, parameters and activation. Returns the latency
    /// the plugin has in that activation, which the restored state may have changed.
    fn restore(&mut self) -> Result<Option<u32>, HostError> {
        self.start()?;
        if let Some(state) = self.state.clone() {
            self.call(Request::LoadState, &state)?;
        }
        for (id, value) in self.params_since.clone() {
            self.call(Request::SetParam(id, value), &[])?;
        }
        if !self.ports.is_empty() {
            self.call(Request::ConfigurePorts(self.ports.clone()), &[])?;
        }
        if self.offline {
            self.call(Request::SetOffline(true), &[])?;
        }
        if !self.menu.is_empty() {
            self.call(Request::SetMenuItems(self.menu.clone()), &[])?;
        }
        let (Some(activation), Some(link)) = (self.activation, self.link.clone()) else {
            return Ok(None);
        };
        let Activation {
            sample_rate,
            max_block,
            ..
        } = activation;
        let (inputs, outputs, latency) = self.call_activate(sample_rate, max_block)?;
        if Layout::new(inputs as usize, outputs as usize, max_block as usize) != link.block.layout()
        {
            return Err(HostError::Remote(
                "the restarted plugin has other audio ports".into(),
            ));
        }
        // A child that exited by itself left its stop word set; the new one's audio
        // thread would end at once.
        link.block.control().stop.store(0, Ordering::Release);
        let passed = link.block.passed();
        let timeout = self.options.call_timeout;
        self.call_with(Request::Attach, &[], &passed, timeout)?;
        self.wait_ready(&link)?;
        Ok(Some(latency))
    }

    /// Asks for the plugin's state without waiting long for it (see [`SNAPSHOT_WAIT`]).
    fn ask_for_snapshot(&mut self) {
        let Some(process) = &mut self.process else {
            return;
        };
        if let Err(error) = send(&mut process.channel, &Request::SaveState, &[], &[]) {
            // A helper that stopped reading is hung, not gone.
            self.lost(timed_out(&error));
            return;
        }
        let asked = Instant::now();
        self.snapshot_due = Some(DueSnapshot {
            params: std::mem::take(&mut self.params_since),
            asked,
        });
        self.state_stale = false;
        self.state_read = Some(asked);
        self.take_snapshot(SNAPSHOT_WAIT);
    }

    /// Reads the answer to the due snapshot, waiting up to `wait` for it to start.
    fn take_snapshot(&mut self, wait: Duration) -> Snapshot {
        let Some(process) = &mut self.process else {
            return Snapshot::Lost(self.crashed.clone().unwrap_or_default());
        };
        // The wait is for the answer to start; one that has is read whole, or the channel
        // would be left out of step.
        let rest = self.options.call_timeout;
        match recv_if_started_within::<Reply>(&mut process.channel, wait, rest) {
            Ok((reply, frame)) => {
                let before = self
                    .snapshot_due
                    .take()
                    .map_or_else(Vec::new, |due| due.params);
                match reply {
                    Reply::State => self.state = Some(frame.payload),
                    // The plugin gave no state: the parameters stay to be restored.
                    _ => {
                        let since = std::mem::replace(&mut self.params_since, before);
                        self.params_since.extend(since);
                    }
                }
                Snapshot::Taken
            }
            Err(error) if timed_out(&error) && !self.exited() => Snapshot::StillDue,
            Err(_) => Snapshot::Lost(self.lost(false)),
        }
    }

    /// Whether the helper process has ended, whatever its channel says.
    fn exited(&mut self) -> bool {
        self.process
            .as_mut()
            .is_some_and(|process| matches!(process.child.try_wait(), Ok(Some(_))))
    }

    /// Looks for the due snapshot's answer without waiting. True while the helper is
    /// still saving: its main thread takes no other request until it has answered. A
    /// save that outlasts a call's time limit is a hung helper.
    fn snapshot_pending(&mut self) -> bool {
        let Some(asked) = self.snapshot_due.as_ref().map(|due| due.asked) else {
            return false;
        };
        // The shortest wait there is: a channel given none doesn't look at all.
        match self.take_snapshot(Duration::from_micros(1)) {
            Snapshot::Taken | Snapshot::Lost(_) => false,
            Snapshot::StillDue if asked.elapsed() >= self.options.call_timeout => {
                self.lost(true);
                false
            }
            Snapshot::StillDue => true,
        }
    }

    /// Waits for the helper's audio thread to say it's ready, which wakes this one.
    fn wait_ready(&mut self, link: &AudioLink) -> Result<(), HostError> {
        let ready = &link.block.control().ready;
        let timeout = self.options.call_timeout;
        let started = Instant::now();
        while ready.load(Ordering::Acquire) == 0 {
            let elapsed = started.elapsed();
            if elapsed >= timeout {
                return Err(HostError::TimedOut {
                    call: "audio thread start".into(),
                    millis: millis(timeout),
                });
            }
            link.block.signals().ready.wait(ready, 0, timeout - elapsed);
        }
        Ok(())
    }

    fn watch(&mut self) {
        if let Some(process) = &mut self.process
            && let Ok(Some(_)) = process.child.try_wait()
        {
            self.lost(false);
            return;
        }
        let Some(link) = self.link.clone() else {
            return;
        };
        if !link.attached.load(Ordering::Acquire) {
            self.link = None;
            self.activation = None;
            let _ = self.call(Request::Deactivate, &[]);
            return;
        }
        let control = link.block.control();
        let (request, done) = (
            control.request.load(Ordering::Acquire),
            control.done.load(Ordering::Acquire),
        );
        if control.ready.load(Ordering::Acquire) == 0 || request == done {
            self.stall = None;
            return;
        }
        match self.stall {
            Some((seen, since)) if seen == request => {
                if since.elapsed() >= self.options.hang_timeout {
                    self.lost(true);
                }
            }
            _ => self.stall = Some((request, Instant::now())),
        }
    }
}

fn request_name(request: &Request) -> &'static str {
    match request {
        Request::Load { .. } => "load",
        Request::Params => "params",
        Request::ParamValue(_) => "param_value",
        Request::SetParam(..) => "set_param",
        Request::ParamToText(..) => "param_to_text",
        Request::SaveState => "save_state",
        Request::LoadState => "load_state",
        Request::ConfigurePorts(_) => "configure_ports",
        Request::PortShapes => "port_shapes",
        Request::SetOffline(_) => "set_offline",
        Request::Activate { .. } => "activate",
        Request::Attach => "attach",
        Request::Deactivate => "deactivate",
        Request::Poll => "poll",
        Request::OpenEditor { .. } => "open_editor",
        Request::CloseEditor => "close_editor",
        Request::PlaceEditor { .. } => "place_editor",
        Request::MoveEditor { .. } => "move_editor",
        Request::EditorPosition => "editor_position",
        Request::EmbedEditor { .. } => "embed_editor",
        Request::SetEditorSize { .. } => "set_editor_size",
        Request::AdjustEditorSize { .. } => "adjust_editor_size",
        Request::Presets => "presets",
        Request::LoadPreset(_) => "load_preset",
        Request::SetMenuItems(_) => "set_context_menu_items",
        Request::PopupMenu(_) => "popup_menu",
        Request::ChooseMenuItem(..) => "choose_context_menu_item",
    }
}

/// A plugin hosted in a helper process: the main-thread half. Implements
/// [`HostedPlugin`], so it can stand in for an in-process instance.
///
/// Every call is a request to the helper, answered within
/// [`RemoteOptions::call_timeout`]; one that isn't answered stops the helper
/// ([`HostError::TimedOut`]), one that finds it dead returns [`HostError::Crashed`], and
/// either way the crash policy runs (a restart happens inside the failing call).
pub struct RemotePlugin {
    // Requests need the channel mutably, also from `HostedPlugin`'s `&self` getters.
    // Boxed, so the value is a pointer wide: hosts keep it in an enum beside a boxed
    // in-process instance.
    inner: Box<RefCell<Inner>>,
}

// A host may load one on a thread of its own and hand it to its main thread.
const _: fn() = || {
    fn send<T: Send>() {}
    send::<RemotePlugin>();
};

impl RemotePlugin {
    /// Starts a helper process and loads `description` in it.
    ///
    /// # Errors
    ///
    /// - [`HostError::InvalidArgument`] if [`RemoteOptions::deadline`] isn't a positive
    ///   number.
    /// - [`HostError::Remote`] if the helper can't be started, or reports that loading
    ///   failed (its [`HostError`] as text).
    /// - [`HostError::TimedOut`] or [`HostError::Crashed`] if it doesn't answer within
    ///   [`RemoteOptions::load_timeout`] or dies while loading.
    pub fn load(
        description: &PluginDescription,
        host: &HostInfo,
        options: RemoteOptions,
    ) -> Result<Self, HostError> {
        Ok(Self {
            inner: Box::new(RefCell::new(Inner::load(description, host, options)?)),
        })
    }

    /// The helper's process ID (while it runs).
    pub fn process_id(&self) -> Option<u32> {
        self.inner.borrow().process_id()
    }

    /// Whether the plugin has an editor (opened in the helper's own window).
    pub fn has_gui(&self) -> bool {
        self.inner.borrow().has_gui
    }

    /// Whether a restart would bring back the plugin as it is now: no change since the
    /// last state the host read, and none still being read. [`poll`](HostedPlugin::poll)
    /// keeps it so, about once a second.
    pub fn state_is_current(&self) -> bool {
        let inner = self.inner.borrow();
        !inner.state_stale && inner.snapshot_due.is_none()
    }

    /// How the last process ended, while the plugin is down.
    pub fn crash(&self) -> Option<CrashInfo> {
        self.inner.borrow().crashed.clone()
    }

    /// Blocks the helper answered late, and blocks skipped while it caught up or was down,
    /// in the current activation.
    pub fn dropouts(&self) -> (u32, u32) {
        self.inner.borrow().dropouts()
    }

    /// Offline or realtime rendering, from now on: the plugin is told (as
    /// [`HostedPlugin::set_offline`]), and offline the audio thread waits for every block
    /// (up to the hang timeout) instead of dropping late ones. Kept across activations and
    /// restarts.
    ///
    /// # Errors
    ///
    /// The plugin's refusal, [`HostError::TimedOut`] if the helper doesn't answer within
    /// [`RemoteOptions::call_timeout`], or [`HostError::Crashed`] if it dies.
    pub fn set_offline(&mut self, offline: bool) -> Result<(), HostError> {
        self.inner.get_mut().set_offline(offline)
    }

    /// Ends the helper as a crash would (to try an application's crash handling).
    pub fn kill(&mut self) {
        self.inner.get_mut().kill();
    }

    /// Asks the helper something [`HostedPlugin`] has no error for: `None` without an
    /// answer. A helper that died or hung is logged and reported by `poll` already; any
    /// other failure is logged here.
    fn ask<T>(&self, request: Request, answer: impl FnOnce(Reply) -> Option<T>) -> Option<T> {
        let mut inner = self.inner.borrow_mut();
        let name = request_name(&request);
        match inner.call(request, &[]) {
            Ok((reply, _)) => {
                let answered = answer(reply);
                if answered.is_none() {
                    log::warn!(
                        target: "nova_plugin_host::remote",
                        "{}: unexpected answer to {name}",
                        inner.name
                    );
                }
                answered
            }
            Err(HostError::Crashed(_) | HostError::TimedOut { .. }) => None,
            Err(error) => {
                log::warn!(target: "nova_plugin_host::remote", "{}: {name}: {error}", inner.name);
                None
            }
        }
    }
}

impl std::fmt::Debug for RemotePlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("RemotePlugin");
        // A `Debug` call made while a request holds the state shows less, not a panic.
        if let Ok(inner) = self.inner.try_borrow() {
            debug
                .field("id", &inner.description.id)
                .field("name", &inner.name)
                .field("process_id", &inner.process_id())
                .field("active", &inner.activation.is_some())
                .field("restarts", &inner.restarts)
                .field("crashed", &inner.crashed);
        }
        debug.finish_non_exhaustive()
    }
}

impl HostedPlugin for RemotePlugin {
    fn format(&self) -> crate::PluginFormat {
        self.inner.borrow().description.format
    }

    fn name(&self) -> String {
        self.inner.borrow().name.clone()
    }

    fn params(&self) -> Vec<ParamInfo> {
        if let Some(params) = self.inner.borrow().cache.params() {
            return params;
        }
        let Some(params) = self.ask(Request::Params, |reply| match reply {
            Reply::Params(params) => Some(params),
            _ => None,
        }) else {
            return Vec::new();
        };
        self.inner.borrow_mut().cache.keep_params(&params);
        params
    }

    fn param_value(&self, id: u32) -> Option<f64> {
        self.ask(Request::ParamValue(id), |reply| match reply {
            Reply::Value(value) => Some(value),
            _ => None,
        })
        .flatten()
    }

    fn set_param(&mut self, id: u32, value: f64) -> Result<(), HostError> {
        self.inner.get_mut().set_param(id, value)
    }

    fn param_to_text(&self, id: u32, value: f64) -> Option<String> {
        if let Some(text) = self.inner.borrow().cache.text(id, value) {
            return text;
        }
        let text = self.ask(Request::ParamToText(id, value), |reply| match reply {
            Reply::Text(text) => Some(text),
            _ => None,
        })?;
        self.inner
            .borrow_mut()
            .cache
            .keep_text(id, value, text.clone());
        text
    }

    fn save_state(&self) -> Result<Vec<u8>, HostError> {
        self.inner.borrow_mut().save_state()
    }

    fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        // A value's text may follow other state (a synced time, say).
        let inner = self.inner.get_mut();
        inner.cache.clear();
        inner.load_state(bytes)
    }

    fn is_active(&self) -> bool {
        self.inner.borrow().is_active()
    }

    fn activate(&mut self, sample_rate: f64, max_block: u32) -> Result<Box<dyn Node>, HostError> {
        self.inner.get_mut().activate(sample_rate, max_block)
    }

    fn poll(&mut self) -> Vec<HostRequest> {
        self.inner.get_mut().poll()
    }

    fn configure_ports(&mut self, requests: &[PortRequest]) -> Result<(), HostError> {
        self.inner.get_mut().configure_ports(requests)
    }

    fn port_shapes(&self) -> PortShapes {
        self.ask(Request::PortShapes, |reply| match reply {
            Reply::Shapes(shapes) => Some(shapes),
            _ => None,
        })
        .unwrap_or_default()
    }
    fn set_offline(&mut self, offline: bool) -> Result<(), HostError> {
        RemotePlugin::set_offline(self, offline)
    }
    /// Asked of the helper, which runs the plugin's preset discovery: it may crawl many
    /// files, so it has as long as a load.
    fn presets(&mut self) -> Vec<crate::PluginPreset> {
        let inner = self.inner.get_mut();
        let timeout = inner.options.load_timeout;
        match inner.call_with(Request::Presets, &[], &[], timeout) {
            Ok((Reply::Presets(presets), _)) => presets,
            Ok(_) => Vec::new(),
            Err(error) => {
                log::warn!(target: "nova_plugin_host::remote", "{}: presets: {error}", inner.name);
                Vec::new()
            }
        }
    }
    fn load_preset(&mut self, preset: &crate::PresetRef) -> Result<(), HostError> {
        let inner = self.inner.get_mut();
        inner.cache.clear();
        let timeout = inner.options.load_timeout;
        inner
            .call_with(Request::LoadPreset(preset.clone()), &[], &[], timeout)
            .map(drop)
    }
    fn set_context_menu_items(&mut self, items: &[crate::MenuItem]) {
        self.set_menu_items(items);
    }
    fn popup_menu(&mut self, target: crate::ContextMenuTarget) -> Option<crate::PopupMenu> {
        self.menu(target)
    }
    fn choose_context_menu_item(
        &mut self,
        target: crate::ContextMenuTarget,
        choice: crate::MenuChoice,
    ) -> Result<(), HostError> {
        self.choose(target, choice)
    }
}

impl Inner {
    fn process_id(&self) -> Option<u32> {
        self.process.as_ref().map(|process| process.child.id())
    }

    fn dropouts(&self) -> (u32, u32) {
        self.link.as_ref().map_or((0, 0), |link| {
            (
                link.late.load(Ordering::Relaxed),
                link.skipped.load(Ordering::Relaxed),
            )
        })
    }

    fn set_offline(&mut self, offline: bool) -> Result<(), HostError> {
        self.offline = offline;
        if let Some(link) = &self.link {
            link.offline.store(offline, Ordering::Relaxed);
        }
        // A helper that is down gets it when it is restarted.
        if self.process.is_some() {
            self.call(Request::SetOffline(offline), &[])?;
        }
        Ok(())
    }

    fn kill(&mut self) {
        if let Some(process) = &mut self.process {
            let _ = process.child.kill();
        }
    }

    fn set_param(&mut self, id: u32, value: f64) -> Result<(), HostError> {
        // Another parameter's text may follow this one.
        self.cache.forget_texts();
        if !value.is_finite() {
            return Err(HostError::InvalidArgument(format!(
                "{value} for parameter {id}"
            )));
        }
        self.call(Request::SetParam(id, value), &[])?;
        self.params_since.retain(|(known, _)| *known != id);
        self.params_since.push((id, value));
        Ok(())
    }

    fn save_state(&mut self) -> Result<Vec<u8>, HostError> {
        let (Reply::State, bytes) = self.call(Request::SaveState, &[])? else {
            return Err(HostError::Remote("unexpected answer to save_state".into()));
        };
        self.state = Some(bytes.clone());
        self.params_since.clear();
        self.state_stale = false;
        self.state_read = Some(Instant::now());
        Ok(bytes)
    }

    fn configure_ports(&mut self, requests: &[PortRequest]) -> Result<(), HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        self.call(Request::ConfigurePorts(requests.to_vec()), &[])?;
        // A restart asks again: each port as last asked for.
        for request in requests {
            self.ports.retain(|known| {
                known.is_input != request.is_input || known.port_index != request.port_index
            });
            self.ports.push(request.clone());
        }
        Ok(())
    }

    fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        self.call(Request::LoadState, bytes)?;
        self.state = Some(bytes.to_vec());
        self.params_since.clear();
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.link
            .as_ref()
            .is_some_and(|link| link.attached.load(Ordering::Acquire))
    }

    fn activate(&mut self, sample_rate: f64, max_block: u32) -> Result<Box<dyn Node>, HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        // A value's text may follow the rate (a time in samples).
        self.cache.forget_texts();
        crate::limits::check_format(sample_rate, max_block)?;
        let (inputs, outputs, latency) = self.call_activate(sample_rate, max_block)?;
        // The helper's answer sizes the shared block and the graph's delay lines, and the
        // helper may be compromised: it is held to the limits a plugin in process is.
        let checked = crate::limits::check_channels(true, u64::from(inputs))
            .and_then(|()| crate::limits::check_channels(false, u64::from(outputs)))
            .and_then(|()| crate::limits::check_latency(latency, sample_rate));
        if let Err(error) = checked {
            // Best effort: the plugin is refused whether or not the helper answers.
            let _ = self.call(Request::Deactivate, &[]);
            return Err(error);
        }
        let attached = self.attach(inputs, outputs, max_block);
        if attached.is_err() {
            // The helper activated the plugin; without this it would stay active there
            // and refuse the next activation.
            let _ = self.call(Request::Deactivate, &[]);
        }
        let link = attached?;
        self.link = Some(link.clone());
        self.activation = Some(Activation {
            sample_rate,
            max_block,
            latency,
        });
        Ok(Box::new(RemoteProcessor {
            link,
            inputs,
            outputs,
            latency,
            sample_rate,
            max_block: max_block as usize,
            last: None,
            reset: false,
            name: self.name.clone(),
            chunk_events: EventBuffer::default(),
            mismatched: false,
        }))
    }

    /// Makes the shared block for an activation the helper answered and waits for its
    /// audio thread to serve it.
    fn attach(
        &mut self,
        inputs: u32,
        outputs: u32,
        max_block: u32,
    ) -> Result<Arc<AudioLink>, HostError> {
        let layout = Layout::new(inputs as usize, outputs as usize, max_block as usize);
        let block = Block::create(layout).map_err(io_error)?;
        let passed = block.passed();
        let link = Arc::new(AudioLink {
            block,
            attached: AtomicBool::new(true),
            offline: AtomicBool::new(self.offline),
            hang_timeout: self.options.hang_timeout,
            deadline: self.options.deadline,
            budget: self.options.budget.clone(),
            late: AtomicU32::new(0),
            skipped: AtomicU32::new(0),
            automated: AtomicBool::new(false),
        });
        let timeout = self.options.call_timeout;
        self.call_with(Request::Attach, &[], &passed, timeout)?;
        self.wait_ready(&link)?;
        Ok(link)
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(link) = &self.link {
            link.block.control().ready.store(0, Ordering::Release);
        }
        if let Some(process) = self.process.take() {
            // Closing the socket ends the helper; a stuck one is killed after a moment.
            let _ = process.channel.shutdown();
            process.end(false);
        }
    }
}
