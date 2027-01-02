//! The plugin's editor, from the instance's side: the one sequence that opens, sizes,
//! scales and closes it, whichever way the UI reaches the instance.
//!
//! - A UI given `instance-access` calls in directly (`crate::ui`), on the main thread.
//! - A UI given no instance sends [`bridge`] messages through the event ports; `run` passes
//!   them to the main thread, which makes the same calls, and the answers go back the
//!   same way. The editor is in this process either way, in the window the UI made.
//!
//! The editor's parameter edits go to the host through the UI ([`WriteBack`]), and its
//! size requests too: the UI resizes its window and asks the host, then gives the editor
//! the size.

pub(crate) mod bridge;
mod write_back;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::thread::ThreadId;

use nova_format_runtime::{
    MAX_BLOCK_EVENTS, MAX_SYSEX_BYTES, Outcome, PLATFORM_GUI_API, attach_editor, create_editor,
    host_scale_is_refused,
};
use nova_plugin_api::{
    EventBuffer, EventLists, GuiApi, GuiConfig, GuiSize, HostWindow, InputEvents, OutputEvents,
    ParamFlushContext, PluginError, PluginGuiExtension, PluginResult,
};
use nova_sync::SpscRing;
use parking_lot::Mutex;

pub(crate) use self::bridge::Message;
pub(crate) use self::write_back::{Edit, WriteBack};
use crate::events::Notify;
use crate::instance::Instance;

/// The most edits waiting for the UI; past it, edits are dropped and counted.
const EDIT_QUEUE: usize = 1024;
/// The most bridge messages waiting either way.
const MESSAGE_QUEUE: usize = 32;

/// What the host said about the editor's window when it made the UI.
#[derive(Debug, Clone, Default)]
pub(crate) struct Opening {
    /// `ui:scaleFactor`.
    pub(crate) scale: Option<f64>,
    /// `ui:windowTitle`, for a floating editor.
    pub(crate) title: Option<String>,
    /// `ui:transientWindowId`, for a floating editor.
    pub(crate) transient: Option<i64>,
}

/// The open editor, on the main thread.
#[derive(Debug, Default)]
struct Session {
    open: bool,
    /// A size the plugin asked for, which the UI is to pass to the host.
    asked: Option<GuiSize>,
    /// A bridged UI's view in this process, which the editor closes with when it goes
    /// (the UI's goodbye may never come).
    view: Option<u64>,
}

/// A UI to run from the main tick, where that is the UI's thread (macOS, Windows): hosts
/// that never call the UI's idle still get its edits and size requests.
struct Pump {
    thread: ThreadId,
    ui: Weak<crate::ui::Ui>,
}

pub(crate) struct Editor {
    gui: Option<Arc<dyn PluginGuiExtension>>,
    /// Edits for the host's ports, queued under the processor lock; taken by the UI, or by
    /// `run` for a bridged UI.
    pub(crate) edits: SpscRing<Edit>,
    /// A UI takes the edits: without one none are queued.
    taking: AtomicBool,
    /// The UI is bridged: `run` sends it the edits and notices.
    bridged: AtomicBool,
    /// Bridge messages `run` read, for the main thread.
    requests: SpscRing<Message>,
    /// Bridge messages from the main thread, for `run` to send. Pushed with
    /// `push_waiting`: the answers and the plugin's own size requests can meet.
    notices: SpscRing<Message>,
    session: Mutex<Session>,
    /// The inactive processor's flush, for edits made while the host isn't running it.
    idle: Mutex<(EventBuffer, WriteBack)>,
    /// The core asked for a parameter flush.
    flush: AtomicBool,
    /// Held while one thread serves the main-thread work ([`serve`](Self::serve)): the
    /// queues above have one consumer each, and the bridge's requests are answered in the
    /// order they came.
    serving: Mutex<()>,
    pump: Mutex<Option<Pump>>,
    pub(crate) urids: bridge::Urids,
}

impl Editor {
    /// The editor of a plugin whose GUI is `gui`, mapping URIs through `map`.
    /// `[non-realtime]`
    pub(crate) fn new(
        gui: Option<Arc<dyn PluginGuiExtension>>,
        map: impl FnMut(&str) -> u32,
    ) -> Self {
        Self {
            gui,
            edits: SpscRing::new(EDIT_QUEUE),
            taking: AtomicBool::new(false),
            bridged: AtomicBool::new(false),
            requests: SpscRing::new(MESSAGE_QUEUE),
            notices: SpscRing::new(MESSAGE_QUEUE),
            session: Mutex::new(Session::default()),
            idle: Mutex::new((
                EventBuffer::with_capacity(MAX_BLOCK_EVENTS, MAX_SYSEX_BYTES),
                WriteBack::new(),
            )),
            flush: AtomicBool::new(false),
            serving: Mutex::new(()),
            pump: Mutex::new(None),
            urids: bridge::Urids::new(map),
        }
    }

    /// Whether the plugin has an editor for this platform's windows.
    pub(crate) fn exists(&self) -> bool {
        self.gui
            .as_ref()
            .is_some_and(|gui| gui.api_support().is_api_supported(PLATFORM_GUI_API, false))
    }

    /// Whether a UI takes the plugin's edits. `[realtime-safe]`
    pub(crate) fn takes_edits(&self) -> bool {
        self.taking.load(Ordering::Acquire)
    }

    /// Opens the editor in `window` and answers its size; `None` when it can't be opened
    /// there. One already open is closed first. `bridged`: the UI is reached through the
    /// event ports. `[main-thread]`
    pub(crate) fn open(
        &self,
        window: HostWindow,
        opening: &Opening,
        bridged: bool,
    ) -> Option<GuiSize> {
        self.close();
        let gui = self.gui.as_deref()?;
        create_editor("lv2", gui).ok()?;
        let main_thread = gui.main_thread();
        if let Some(scale) = opening.scale.filter(|_| !host_scale_is_refused())
            && let Err(error) = main_thread.set_scale(scale)
        {
            log::info!("lv2: the editor takes no scale from the host ({error}); it finds its own");
        }
        if let Some(title) = &opening.title {
            main_thread.suggest_title(title);
        }
        if attach_editor("lv2", gui, window, |query| query.get_size().ok()).is_err() {
            main_thread.destroy();
            return None;
        }
        self.opened(bridged);
        gui.query().get_size().ok()
    }

    /// Opens the editor in a window of its own (a bridged UI's view can't hold it: it is
    /// another process's `NSView`). `[main-thread]`
    fn open_floating(&self, opening: &Opening) -> Option<GuiSize> {
        self.close();
        let gui = self.gui.as_deref()?;
        if !gui.api_support().is_api_supported(PLATFORM_GUI_API, true) {
            log::warn!("lv2: the editor can't open in a window of its own for this host's UI");
            return None;
        }
        let main_thread = gui.main_thread();
        let config = GuiConfig {
            api: PLATFORM_GUI_API,
            is_floating: true,
        };
        if let Err(error) = main_thread.create(config) {
            log::warn!("lv2: creating the editor failed: {error}");
            return None;
        }
        if let Some(title) = &opening.title {
            main_thread.suggest_title(title);
        }
        if let Some(window) = opening.transient.and_then(transient_window)
            && let Err(error) = main_thread.set_transient(window)
        {
            log::info!("lv2: the editor's window can't stay above the host's ({error})");
        }
        if let Err(error) = main_thread.show() {
            log::warn!("lv2: showing the editor failed: {error}");
        }
        self.opened(true);
        gui.query().get_size().ok()
    }

    fn opened(&self, bridged: bool) {
        self.session.lock().open = true;
        self.bridged.store(bridged, Ordering::Release);
        self.taking.store(true, Ordering::Release);
    }

    /// Closes the editor, if open. `[main-thread]`
    pub(crate) fn close(&self) {
        self.taking.store(false, Ordering::Release);
        self.bridged.store(false, Ordering::Release);
        let was_open = std::mem::take(&mut *self.session.lock()).open;
        if was_open && let Some(gui) = &self.gui {
            gui.main_thread().destroy();
        }
        // What the closed UI didn't take.
        while self.edits.pop().is_some() {}
    }

    /// The host gave the editor's window `size`: the editor takes the nearest size it can
    /// be, which is answered. `None` with no editor open. `[main-thread]`
    pub(crate) fn resize(&self, size: GuiSize) -> Option<GuiSize> {
        if !self.session.lock().open {
            return None;
        }
        let gui = self.gui.as_deref()?;
        let query = gui.query();
        if !query.can_resize() {
            return query.get_size().ok();
        }
        let size = query.adjust_size(size).unwrap_or(size);
        if let Err(error) = gui.main_thread().set_size(size) {
            log::warn!(
                "lv2: the editor refused {}x{}: {error}",
                size.width,
                size.height
            );
            return query.get_size().ok();
        }
        Some(size)
    }

    /// The host's scale changed; false when the editor doesn't take it. `[main-thread]`
    pub(crate) fn set_scale(&self, scale: f64) -> bool {
        if host_scale_is_refused() || !(scale.is_finite() && scale > 0.0) {
            return false;
        }
        self.gui
            .as_deref()
            .is_some_and(|gui| gui.main_thread().set_scale(scale).is_ok())
    }

    /// The plugin asks for a new size (`HostGui::request_resize`): the UI passes it to the
    /// host and then gives it to the editor. `[main-thread]`
    pub(crate) fn request_resize(&self, size: GuiSize) -> PluginResult<()> {
        let mut session = self.session.lock();
        if !session.open {
            return Err(PluginError::InvalidState);
        }
        if self.bridged.load(Ordering::Acquire) {
            drop(session);
            if !self.notices.push_waiting(Message::Size(size)) {
                return Err(PluginError::InvalidState);
            }
        } else {
            session.asked = Some(size);
        }
        Ok(())
    }

    /// The size the plugin asked for since the last look, for the UI to pass on.
    pub(crate) fn take_asked(&self) -> Option<GuiSize> {
        self.session.lock().asked.take()
    }

    /// The core asked for a parameter flush: made on the main thread while inactive, so
    /// the editor's edits reach the host then too. `[thread-safe]`
    pub(crate) fn want_flush(&self) {
        self.flush.store(true, Ordering::Release);
    }

    /// Lets the main tick run `ui` when it ticks on `ui`'s thread.
    pub(crate) fn set_pump(&self, ui: Option<(ThreadId, Weak<crate::ui::Ui>)>) {
        *self.pump.lock() = ui.map(|(thread, ui)| Pump { thread, ui });
    }

    /// The main thread's editor work: the bridge's requests, a flush while inactive, and
    /// the UI when the tick runs on its thread. `[main-thread]`
    ///
    /// One thread serves at a time: a call that finds another thread serving (anything
    /// reaching the instance's main-thread work besides the backend's own tick) leaves the
    /// work to it, so no request is answered out of order and no answer is pushed beside
    /// another.
    pub(crate) fn serve(&self, instance: &Instance) {
        let Some(_serving) = self.serving.try_lock() else {
            return;
        };
        while let Some(message) = self.requests.pop() {
            self.answer(message);
        }
        #[cfg(target_os = "macos")]
        if self
            .session
            .lock()
            .view
            .is_some_and(|view| !crate::ui::container::is_live(view))
        {
            self.close();
        }
        if self.flush.swap(false, Ordering::AcqRel) && !instance.is_active() {
            self.flush_inactive(instance);
        }
        let ui = {
            let pump = self.pump.lock();
            pump.as_ref()
                .filter(|pump| pump.thread == std::thread::current().id())
                .and_then(|pump| pump.ui.upgrade())
        };
        if let Some(ui) = ui {
            ui.pump();
        }
    }

    /// A bridged UI's request. `[main-thread]`
    fn answer(&self, message: Message) {
        match message {
            Message::Open(open) => {
                let opening = Opening {
                    scale: (open.scale > 0.0).then_some(f64::from(open.scale)),
                    title: Some(open.title.as_str().to_owned()).filter(|title| !title.is_empty()),
                    transient: (open.transient != 0).then_some(open.transient),
                };
                let window = bridged_window(open.window, open.process);
                let size = match window {
                    Some(window) => self.open(window, &opening, true),
                    None => self.open_floating(&opening),
                };
                if matches!(window, Some(HostWindow::Cocoa { .. })) {
                    self.session.lock().view = Some(open.window);
                }
                if let Some(size) = size {
                    self.notices.push_waiting(Message::Size(size));
                }
            }
            Message::Close => self.close(),
            Message::Resize(size) => {
                if let Some(taken) = self.resize(size)
                    && taken != size
                {
                    self.notices.push_waiting(Message::Size(taken));
                }
            }
            Message::Scale(scale) => {
                self.set_scale(f64::from(scale));
            }
            Message::Size(_) | Message::Value { .. } | Message::Touch { .. } => {}
        }
    }

    /// The inactive processor's parameter flush, its edits queued for the UI. `[main-thread]`
    fn flush_inactive(&self, instance: &Instance) {
        let mut proc = instance.lock_proc();
        let state = &mut *proc;
        let Some(inactive) = state.inactive.as_mut() else {
            return;
        };
        let mut idle = self.idle.lock();
        let (output, write_back) = &mut *idle;
        output.clear();
        let lists = EventLists {
            input: InputEvents::empty(),
            output: OutputEvents::from_buffer(output),
        };
        match instance.fault.run("lv2 inactive flush", || {
            inactive.flush_params(ParamFlushContext::new(lists))
        }) {
            Outcome::Ran(Ok(())) => {}
            Outcome::Ran(Err(error)) => log::warn!("lv2: the parameter flush failed: {error}"),
            Outcome::Panicked | Outcome::Latched => return,
        }
        write_back.retry(instance);
        for event in output.iter() {
            write_back.queue(instance, &mut state.controls, &event);
        }
        write_back.report_dropped();
    }

    /// Reads a bridged UI's messages from the `control` port's events. `[realtime-safe]`
    pub(crate) fn read_requests<'a>(&self, events: impl Iterator<Item = (i64, u32, &'a [u8])>) {
        for (_, kind, body) in events {
            if let Some(message) = Message::decode(&self.urids, kind, body) {
                // A full queue drops it: the UI's next message says where things are.
                self.requests.push(message);
            }
        }
    }

    /// Sends a bridged UI what is waiting for it, at frame `time` of the block.
    /// `[realtime-safe]`
    pub(crate) fn write_notices(&self, notify: &mut Notify<'_>, time: u32) {
        if !self.bridged.load(Ordering::Acquire) {
            return;
        }
        let object = self.urids.object;
        while let Some(message) = self.notices.pop() {
            notify.push(time, object, message.encode(&self.urids).as_bytes());
        }
        while let Some(edit) = self.edits.pop() {
            let message = match edit {
                Edit::Value { port, value } => Message::Value { port, value },
                Edit::Touch { port, grabbed } => Message::Touch { port, grabbed },
            };
            notify.push(time, object, message.encode(&self.urids).as_bytes());
        }
    }
}

/// The window `ui:transientWindowId` names, for a floating editor to stay above: an X11
/// window or an `HWND`. On macOS it names no view, so there is none.
fn transient_window(id: i64) -> Option<HostWindow> {
    match PLATFORM_GUI_API {
        GuiApi::X11 => HostWindow::x11(id as u64),
        GuiApi::Win32 => HostWindow::win32(id as usize as *mut std::ffi::c_void),
        _ => None,
    }
}

/// The window a bridged UI made, as this process can use it: an X11 window or an `HWND`
/// from any process on the display (the window system checks the ID), an `NSView *` only
/// when it is one a UI in this process made and still holds (a message's address is
/// never read through otherwise). `None` when the editor needs a window of its own.
/// `[main-thread]`
fn bridged_window(window: u64, process: u32) -> Option<HostWindow> {
    #[cfg(target_os = "macos")]
    if process == std::process::id() && crate::ui::container::is_live(window) {
        return HostWindow::cocoa(window as usize as *mut std::ffi::c_void);
    }
    let _ = process;
    match PLATFORM_GUI_API {
        GuiApi::X11 => HostWindow::x11(window),
        GuiApi::Win32 => HostWindow::win32(window as usize as *mut std::ffi::c_void),
        _ => None,
    }
}
