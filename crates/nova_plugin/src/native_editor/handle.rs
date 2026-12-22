//! [`EditorHandle`]: the parameter and message calls of [`EditorContext`], for any thread.
//!
//! [`EditorContext`]: super::EditorContext

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use nova_params::ParamSpec;
use parking_lot::Mutex;

use crate::shared::Shared;
use crate::{Message, PluginFormat, PluginInfo};

/// The parameter and message calls of [`EditorContext`](super::EditorContext), usable from
/// any thread: `Send + Sync`, cheap to clone. For toolkits that run the editor on a thread
/// of their own and need their app to be `Send + 'static` (egui, iced and vizia through
/// baseview, which runs the window on its own thread on Linux). Get one with
/// [`EditorContext::handle`](super::EditorContext::handle).
///
/// Edits reach the host as the GUI thread's do: Nova queues them and each format hands
/// them to the host from the thread it requires (the next block, or its main thread).
///
/// Parameter changes and messages have one reader per plugin: drain them in one place
/// (here, or the context, from one thread).
///
/// Calls the host takes only on its GUI thread ([`request_param_menu`]) are queued for it:
/// the editor's idle tick on the GUI thread makes them.
///
/// The handle doesn't keep the plugin alive. Once the plugin is gone, reads give 0 (or
/// nothing) and edits and messages go nowhere. Drop every handle, and stop the threads
/// that use it, when the [`EditorWindow`](super::EditorWindow) is dropped.
///
/// [`request_param_menu`]: Self::request_param_menu
#[derive(Clone)]
pub struct EditorHandle {
    shared: Weak<Shared>,
    /// The open editor's queue for its GUI thread; gone once the editor closed.
    gui: Weak<GuiRequests>,
    info: &'static PluginInfo,
    plugin_format: PluginFormat,
}

impl std::fmt::Debug for EditorHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditorHandle").finish_non_exhaustive()
    }
}

impl EditorHandle {
    pub(super) fn new(shared: &Arc<Shared>, gui: &Arc<GuiRequests>) -> Self {
        Self {
            shared: Arc::downgrade(shared),
            gui: Arc::downgrade(gui),
            info: shared.info,
            plugin_format: shared.constants.plugin_format,
        }
    }

    /// `call` over the live plugin, or `gone` once it was destroyed.
    fn with<R>(&self, gone: R, call: impl FnOnce(Calls<'_>) -> R) -> R {
        self.shared
            .upgrade()
            .map_or(gone, |shared| call(Calls(&shared)))
    }

    /// How many parameters the plugin has.
    pub fn param_count(&self) -> usize {
        self.info.params.len()
    }

    /// A parameter's name, as hosts show it.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds return an empty name.
    pub fn param_name(&self, index: usize) -> &'static str {
        param_spec(self.info.params, index).map_or("", |spec| spec.name)
    }

    /// A parameter's plain value.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds read 0.
    pub fn param(&self, index: usize) -> f64 {
        self.with(0.0, |calls| calls.param(index))
    }

    /// A parameter's value as a 0..1 control position (its taper applied).
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds read 0.
    pub fn param_normalized(&self, index: usize) -> f64 {
        self.with(0.0, |calls| calls.param_normalized(index))
    }

    /// `plain` as the parameter's text, with its unit.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds return an empty string.
    pub fn format_param(&self, index: usize, plain: f64) -> String {
        self.with(String::new(), |calls| calls.format_param(index, plain))
    }

    /// Typed text as a plain value (clamped and snapped); `None` when it doesn't read.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds return `None`.
    pub fn parse_param(&self, index: usize, text: &str) -> Option<f64> {
        self.with(None, |calls| calls.parse_param(index, text))
    }

    /// Starts a gesture (a drag): the host groups the edits until
    /// [`end_edit`](Self::end_edit) into one automation pass and one undo step.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds do nothing.
    pub fn begin_edit(&self, index: usize) {
        self.with((), |calls| calls.begin_edit(index));
    }

    /// Sets a parameter (plain value) inside a gesture and tells the host; returns the
    /// value applied (clamped and snapped). Read-only (output) parameters are left alone.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds set nothing and return 0.
    pub fn set_param(&self, index: usize, plain: f64) -> f64 {
        self.with(0.0, |calls| calls.set_param(index, plain))
    }

    /// [`set_param`](Self::set_param) from a 0..1 control position.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds set nothing and return 0.
    pub fn set_param_normalized(&self, index: usize, normalized: f64) -> f64 {
        self.with(0.0, |calls| calls.set_param_normalized(index, normalized))
    }

    /// Ends the gesture [`begin_edit`](Self::begin_edit) started.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds do nothing.
    pub fn end_edit(&self, index: usize) {
        self.with((), |calls| calls.end_edit(index));
    }

    /// Sets a parameter to its default, as one gesture; returns the value applied.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds set nothing and return 0.
    pub fn reset_param(&self, index: usize) -> f64 {
        self.with(0.0, |calls| calls.reset_param(index))
    }

    /// Parameters that changed other than through this editor (automation, presets, a
    /// state load, the DSP), with their plain values, since the last drain here or on the
    /// context.
    pub fn drain_param_changes(&self, changed: impl FnMut(usize, f64)) {
        self.with((), |calls| calls.drain_param_changes(changed));
    }

    /// Sends a message to [`Dsp::message`](crate::Dsp::message). False when the queue is
    /// full.
    pub fn send_to_dsp(&self, message: Message) -> bool {
        self.with(false, |calls| calls.send_to_dsp(message))
    }

    /// Messages for the editor, in order: the DSP's
    /// [`Block::send_to_editor`](crate::Block::send_to_editor), then the main thread's
    /// [`MainContext::send_to_editor`](crate::MainContext::send_to_editor).
    pub fn drain_messages(&self, message: impl FnMut(Message)) {
        self.with((), |calls| calls.drain_messages(message));
    }

    /// Asks for the host's menu for a parameter (automation, MIDI learn) at `(x, y)` in the
    /// editor: logical pixels from its top left, as
    /// [`EditorContext::show_param_menu`](super::EditorContext::show_param_menu) takes them.
    /// The host shows it only on its GUI thread, so the request waits there: the editor's
    /// next idle tick (within 33 ms) opens it through `show_param_menu`. A later request
    /// replaces one still waiting; one made while the editor is hidden, or after it
    /// closed, is dropped. Hosts without such a menu show nothing.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds ask for nothing.
    pub fn request_param_menu(&self, index: usize, x: f64, y: f64) {
        if param_spec(self.info.params, index).is_some()
            && let Some(gui) = self.gui.upgrade()
        {
            gui.request_param_menu(ParamMenu { index, x, y });
        }
    }

    /// The format the host loaded the plugin as.
    pub fn plugin_format(&self) -> PluginFormat {
        self.plugin_format
    }

    /// `None` while the processor runs; once it stopped after an internal error (it
    /// panicked, and the plugin outputs silence), what to show
    /// ([`EditorContext::fault`](super::EditorContext::fault)). `None` once the plugin is
    /// gone.
    pub fn fault(&self) -> Option<super::ProcessingFault> {
        self.with(None, |calls| calls.fault())
    }

    /// After the processor stopped, asks the host to restart the plugin
    /// ([`EditorContext::request_reload`](super::EditorContext::request_reload)). False,
    /// asking nothing, while it runs or once the plugin is gone.
    pub fn request_reload(&self) -> bool {
        self.with(false, |calls| calls.request_reload())
    }
}

/// A parameter menu asked for at `(x, y)`, logical pixels from the editor's top left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ParamMenu {
    pub(super) index: usize,
    pub(super) x: f64,
    pub(super) y: f64,
}

/// What handles ask of the open editor's GUI thread, waiting for its idle tick. One per
/// open editor, owned by its [`EditorContext`](super::EditorContext).
pub(super) struct GuiRequests {
    /// The latest parameter menu asked for and not yet shown.
    param_menu: Mutex<Option<ParamMenu>>,
    /// Whether the editor is shown. A request made while it's hidden is dropped, not kept
    /// for the next show. It opens shown.
    visible: AtomicBool,
}

impl Default for GuiRequests {
    fn default() -> Self {
        Self {
            param_menu: Mutex::new(None),
            visible: AtomicBool::new(true),
        }
    }
}

impl GuiRequests {
    fn request_param_menu(&self, menu: ParamMenu) {
        let mut param_menu = self.param_menu.lock();
        // Read under the lock: `set_visible` changes it under the same lock, so a request
        // can't slip in between a hide's drop and the flag.
        if self.visible.load(Ordering::Relaxed) {
            *param_menu = Some(menu);
        }
    }

    /// The parameter menu waiting, taken.
    pub(super) fn take_param_menu(&self) -> Option<ParamMenu> {
        self.param_menu.lock().take()
    }

    /// The editor was shown or hidden: drops whatever was asked for before, and takes new
    /// requests only while it's shown.
    pub(super) fn set_visible(&self, visible: bool) {
        let mut param_menu = self.param_menu.lock();
        *param_menu = None;
        self.visible.store(visible, Ordering::Relaxed);
    }
}

/// The calls [`EditorContext`](super::EditorContext) and [`EditorHandle`] share, over a
/// live plugin. Every one is safe from any thread.
#[derive(Clone, Copy)]
pub(super) struct Calls<'a>(pub(super) &'a Shared);

impl Calls<'_> {
    pub(super) fn param(self, index: usize) -> f64 {
        self.spec(index)
            .map_or(0.0, |_| self.0.params.get_at(index))
    }

    pub(super) fn param_normalized(self, index: usize) -> f64 {
        self.spec(index)
            .map_or(0.0, |spec| spec.normalize(self.0.params.get_at(index)))
    }

    pub(super) fn format_param(self, index: usize, plain: f64) -> String {
        self.spec(index)
            .map_or_else(String::new, |_| self.0.format_param(index, plain))
    }

    pub(super) fn parse_param(self, index: usize, text: &str) -> Option<f64> {
        self.spec(index)?;
        self.0.parse_param(index, text)
    }

    pub(super) fn begin_edit(self, index: usize) {
        if let Some(spec) = self.writable(index) {
            self.0.gestures.begin(spec.id);
        }
    }

    pub(super) fn set_param(self, index: usize, plain: f64) -> f64 {
        match self.spec(index) {
            Some(spec) if !spec.readonly => self.0.set_param_from_editor(index, plain),
            Some(_) => self.0.params.get_at(index),
            None => 0.0,
        }
    }

    pub(super) fn set_param_normalized(self, index: usize, normalized: f64) -> f64 {
        self.spec(index).map_or(0.0, |spec| {
            self.set_param(index, spec.denormalize(normalized.clamp(0.0, 1.0)))
        })
    }

    pub(super) fn end_edit(self, index: usize) {
        if let Some(spec) = self.writable(index) {
            self.0.gestures.end(spec.id);
        }
    }

    pub(super) fn reset_param(self, index: usize) -> f64 {
        let Some(spec) = self.spec(index) else {
            return 0.0;
        };
        self.begin_edit(index);
        let applied = self.set_param(index, spec.default);
        self.end_edit(index);
        applied
    }

    pub(super) fn drain_param_changes(self, changed: impl FnMut(usize, f64)) {
        self.0.params.drain_dirty(changed);
    }

    pub(super) fn send_to_dsp(self, message: Message) -> bool {
        self.0.send_to_dsp_from_editor(message)
    }

    pub(super) fn drain_messages(self, mut message: impl FnMut(Message)) {
        while let Some(next) = self.0.editor.to_editor.pop() {
            message(next);
        }
        let queued: Vec<Message> = self.0.editor.from_main.lock().drain(..).collect();
        queued.into_iter().for_each(message);
    }

    pub(super) fn fault(self) -> Option<super::ProcessingFault> {
        self.0
            .host
            .fault()
            .map(|message| super::ProcessingFault { message })
    }

    pub(super) fn request_reload(self) -> bool {
        self.0.host.reload()
    }

    pub(super) fn spec(self, index: usize) -> Option<&'static ParamSpec> {
        param_spec(self.0.info.params, index)
    }

    fn writable(self, index: usize) -> Option<&'static ParamSpec> {
        self.spec(index).filter(|spec| !spec.readonly)
    }
}

/// The parameter at `index`. An index that isn't one is a mistake in the editor: debug
/// builds stop on it, and release builds answer with a neutral value, as the C editor
/// functions do.
pub(super) fn param_spec(params: &'static [ParamSpec], index: usize) -> Option<&'static ParamSpec> {
    debug_assert!(
        index < params.len(),
        "native editor: parameter {index} of {} (use nova_generated::param_index)",
        params.len()
    );
    params.get(index)
}
