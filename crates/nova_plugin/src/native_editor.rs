//! Bring your own editor: a native view the plugin draws itself (the `native-editor`
//! feature, plugin.toml `[ui] option = "native"`).
//!
//! [`Dsp::editor`](crate::Dsp::editor) returns an [`Editor`]; the host's GUI calls (CLAP's
//! `gui`, VST3's `IPlugView`, AU's Cocoa view, AAX's view, the standalone's window) reach
//! it through the same controller as the WebView editor, which defers opening until the
//! host gives a parent, keeps plugin.toml's size limits and aspect ratio, converts the
//! host's pixel units and handles host quirks. [`Editor::open`] makes a child view of the
//! host's parent (an `NSView`, an `HWND`) with any toolkit that takes a raw window handle,
//! or with AppKit or Win32 directly; the [`EditorContext`] it gets reads and edits
//! parameters, exchanges messages with the DSP and asks the host for a new size.
//!
//! # A processor that stopped
//!
//! When the DSP panics, Nova outputs silence until the host restarts the plugin.
//! [`EditorContext::fault`] says so (with the panic's text in debug builds), and the editor
//! should too: a banner such as "Stopped processing after an internal error; audio muted",
//! with a Reload button that calls [`EditorContext::request_reload`]. The fault clears when
//! the new processor runs ([`EditorContext::fault_changed`]). A host may not honour the
//! request: if the fault stays, tell the user to reopen the session or add the plugin
//! again.
//!
//! # Threads and lifetime
//!
//! - Every [`Editor::open`] and [`EditorWindow`] call, and every [`EditorContext`] call,
//!   happens on the host's GUI (main) thread. All Nova plugins in a process share it.
//! - An [`EditorHandle`] (from [`EditorContext::handle`]) reads and edits parameters and
//!   exchanges messages from any thread, for toolkits that run the editor on a thread of
//!   their own (baseview does on Linux). Its edits reach the host as the GUI thread's do.
//! - The editor is a child of the host's view: never a top-level window, never an event
//!   loop of its own (`NSApplication::run`, `GetMessage`). winit and eframe own their
//!   event loop and can't embed; baseview, softbuffer, wgpu and plain platform views can.
//! - Dropping the [`EditorWindow`] closes the editor: remove the view from its parent and
//!   release every OS and GPU resource there and then. Hosts open and close editors often.
//! - Never block the GUI thread on the audio thread. The context only uses queues and
//!   atomics shared with the processor.
//! - Objective-C class names are process-wide: register view classes under a name unique
//!   to the plugin binary (two plugins, or two formats of one plugin, can share a process).
//!
//! # Sizes
//!
//! Sizes are logical (points on macOS, DIPs on Windows). `scale` is physical pixels per
//! logical pixel as the host reports it; on macOS it is always 1, because AppKit scales
//! views itself (read the view's `backingScaleFactor` to size a pixel buffer).
//! [`window_size`] converts a size to the units a platform's child window takes.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub use nova_gui_host::{LogicalSize, ParentWindowHandle as ParentWindow, PhysicalSize, Size};
/// The window-handle traits and types [`ParentWindow`] implements (raw-window-handle 0.6).
pub use raw_window_handle;

use crate::shared::{NOVA_EDITOR_KEY, Shared};
use crate::{DataMap, Message, PluginFormat};

/// `size` and `scale` (as [`Editor::open`] and [`EditorWindow::resized`] give them) in the
/// units a child window takes on this platform:
///
/// - macOS and iOS: points ([`Size::Logical`], `size` as it is). AppKit and UIKit scale
///   views themselves, and `scale` is 1.
/// - Windows and Linux (X11): physical pixels ([`Size::Physical`], `size` times `scale`,
///   rounded), the size of the host's parent whatever scale the system reports.
///
/// [`Size`] is the `dpi` crate's, which baseview (and so egui, iced and vizia on it) takes
/// as it is.
pub fn window_size(size: LogicalSize<f64>, scale: f64) -> Size {
    if cfg!(target_vendor = "apple") {
        Size::Logical(size)
    } else {
        Size::Physical(size.to_physical(scale))
    }
}

/// A plugin's native editor. One per plugin instance, made when the instance is
/// (`Dsp::editor`); it opens a window each time the host shows the editor.
pub trait Editor: Send + Sync + 'static {
    /// `[main-thread]` Opens the editor as a child view of `parent`, `size` big (logical
    /// pixels) at `scale` physical pixels per logical one. Called each time the host
    /// opens the editor, and again when it moves the editor to another parent.
    ///
    /// Keep `context` to read and edit parameters from the window's own event handlers.
    ///
    /// # Errors
    ///
    /// Whatever kept the window from opening (no view for this kind of `parent`, a GPU
    /// surface that wasn't made). Nova logs it and tells the host the editor didn't open.
    fn open(
        &self,
        parent: ParentWindow,
        size: LogicalSize<f64>,
        scale: f64,
        context: EditorContext,
    ) -> Result<Box<dyn EditorWindow>, Box<dyn std::error::Error>>;
}

/// An open editor. Owned by the GUI thread; dropping it closes the editor.
pub trait EditorWindow: 'static {
    /// `[main-thread]` The host resized the editor or changed its scale. Lay out for the
    /// new size; it may arrive from inside [`EditorContext::request_resize`].
    fn resized(&mut self, size: LogicalSize<f64>, scale: f64);

    /// `[main-thread]` About 30 times a second while the editor is visible: catch up with
    /// [`EditorContext::drain_param_changes`] and [`EditorContext::drain_messages`] here.
    fn idle(&mut self) {}

    /// `[main-thread]` The host showed the editor again after hiding it.
    fn shown(&mut self) {}

    /// `[main-thread]` The host hid the editor without closing it.
    fn hidden(&mut self) {}
}

/// The processor stopped after an internal error (it panicked): Nova outputs silence until
/// the host restarts the plugin, which [`EditorContext::request_reload`] asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ProcessingFault {
    /// The panic's text, in debug builds when it had one. Release builds leave it out;
    /// the plugin's log has it either way.
    pub message: Option<String>,
}

/// What the runtime gives the context: the host's side of the window.
pub(crate) trait WindowHost {
    /// Asks the host for `size`; the size the editor has afterwards.
    fn request_resize(&self, size: LogicalSize<f64>) -> Option<LogicalSize<f64>>;
    /// How many of the host's units one logical pixel is, for positions handed to it.
    fn host_units_per_logical_pixel(&self) -> f64;
}

/// The native editor's view of the plugin: parameters, messages, state and the host. Clone
/// it freely; it lives on the GUI thread (`!Send`). For another thread (a toolkit that runs
/// the editor on its own), take an [`EditorHandle`] with [`handle`](Self::handle).
///
/// Parameters are named by index, in plugin.toml's order (the generated
/// `param_index::KEY` constants), with plain values (the parameter's own units).
#[derive(Clone)]
pub struct EditorContext {
    inner: Rc<ContextInner>,
}

impl std::fmt::Debug for EditorContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditorContext").finish_non_exhaustive()
    }
}

struct ContextInner {
    shared: Arc<Shared>,
    host: Rc<dyn WindowHost>,
    /// What this editor's handles ask of the GUI thread.
    gui_requests: Arc<GuiRequests>,
    data_generation: Cell<u32>,
    fault_generation: Cell<u32>,
}

impl EditorContext {
    pub(crate) fn new(shared: Arc<Shared>, host: Rc<dyn WindowHost>) -> Self {
        // Every value the editor reads from now on is current: start the change tracking
        // here.
        shared.params.drain_dirty(|_, _| {});
        let data_generation = shared.pipeline.data_generation.load(Ordering::Acquire);
        let fault_generation = shared.host.fault.generation();
        Self {
            inner: Rc::new(ContextInner {
                shared,
                host,
                gui_requests: Arc::default(),
                data_generation: Cell::new(data_generation),
                fault_generation: Cell::new(fault_generation),
            }),
        }
    }

    fn shared(&self) -> &Shared {
        &self.inner.shared
    }

    fn calls(&self) -> Calls<'_> {
        Calls(&self.inner.shared)
    }

    /// This context's parameter and message calls for any thread: `Send + Sync`, for a
    /// toolkit whose app must be `Send + 'static`. Resizing stays here, on the GUI thread;
    /// the handle asks for the parameter menu with
    /// [`request_param_menu`](EditorHandle::request_param_menu).
    pub fn handle(&self) -> EditorHandle {
        EditorHandle::new(&self.inner.shared, &self.inner.gui_requests)
    }

    /// `[main-thread]` Makes the calls this editor's handles asked for, and tells the host
    /// of a held dirty mark: the runtime's idle tick runs it while the editor is visible.
    pub(crate) fn run_gui_requests(&self) {
        if let Some(menu) = self.inner.gui_requests.take_param_menu() {
            self.show_param_menu(menu.index, menu.x, menu.y);
        }
        self.shared().host.flush_dirty();
    }

    /// `[main-thread]` The editor was shown or hidden: drops what the handles asked for
    /// before, and has them ask for nothing while it's hidden.
    pub(crate) fn set_visible(&self, visible: bool) {
        self.inner.gui_requests.set_visible(visible);
    }

    /// How many parameters the plugin has.
    pub fn param_count(&self) -> usize {
        self.shared().info.params.len()
    }

    /// A parameter's name, as hosts show it.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds return an empty name.
    pub fn param_name(&self, index: usize) -> &'static str {
        self.calls().spec(index).map_or("", |spec| spec.name)
    }

    /// A parameter's plain value.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds read 0.
    pub fn param(&self, index: usize) -> f64 {
        self.calls().param(index)
    }

    /// A parameter's value as a 0..1 control position (its taper applied).
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds read 0.
    pub fn param_normalized(&self, index: usize) -> f64 {
        self.calls().param_normalized(index)
    }

    /// `plain` as the parameter's text, with its unit.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds return an empty string.
    pub fn format_param(&self, index: usize, plain: f64) -> String {
        self.calls().format_param(index, plain)
    }

    /// Typed text as a plain value (clamped and snapped); `None` when it doesn't read.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds return `None`.
    pub fn parse_param(&self, index: usize, text: &str) -> Option<f64> {
        self.calls().parse_param(index, text)
    }

    /// Starts a gesture (a drag): the host groups the edits until
    /// [`end_edit`](Self::end_edit) into one automation pass and one undo step.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds do nothing.
    pub fn begin_edit(&self, index: usize) {
        self.calls().begin_edit(index);
    }

    /// Sets a parameter (plain value) inside a gesture and tells the host; returns the
    /// value applied (clamped and snapped). Read-only (output) parameters are left alone.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds set nothing and return 0.
    pub fn set_param(&self, index: usize, plain: f64) -> f64 {
        self.calls().set_param(index, plain)
    }

    /// [`set_param`](Self::set_param) from a 0..1 control position.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds set nothing and return 0.
    pub fn set_param_normalized(&self, index: usize, normalized: f64) -> f64 {
        self.calls().set_param_normalized(index, normalized)
    }

    /// Ends the gesture [`begin_edit`](Self::begin_edit) started.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds do nothing.
    pub fn end_edit(&self, index: usize) {
        self.calls().end_edit(index);
    }

    /// Sets a parameter to its default, as one gesture; returns the value applied.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds set nothing and return 0.
    pub fn reset_param(&self, index: usize) -> f64 {
        self.calls().reset_param(index)
    }

    /// Parameters that changed other than through this editor (automation, presets, a
    /// state load, the DSP), with their plain values, since the last drain here or on an
    /// [`EditorHandle`]. They have one reader: drain them in one place.
    pub fn drain_param_changes(&self, changed: impl FnMut(usize, f64)) {
        self.calls().drain_param_changes(changed);
    }

    /// Sends a message to [`Dsp::message`](crate::Dsp::message). False when the queue is
    /// full.
    pub fn send_to_dsp(&self, message: Message) -> bool {
        self.calls().send_to_dsp(message)
    }

    /// Messages for the editor, in order: the DSP's
    /// [`Block::send_to_editor`](crate::Block::send_to_editor), then the main thread's
    /// [`MainContext::send_to_editor`](crate::MainContext::send_to_editor). They have one
    /// reader: drain them here or on an [`EditorHandle`], not both.
    pub fn drain_messages(&self, message: impl FnMut(Message)) {
        self.calls().drain_messages(message);
    }

    /// Calls the plugin's main-thread side ([`MainThread::call`](crate::MainThread::call))
    /// and returns its answer. `[main-thread]`, as every `EditorContext` call.
    ///
    /// # Errors
    ///
    /// The plugin's own, or when the plugin has no main-thread side.
    pub fn call_main(
        &self,
        name: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.shared().call_main(name, args)
    }

    /// The main-thread side's events ([`MainContext::emit`](crate::MainContext::emit)), in
    /// order, as names and values. A native editor drains them in its
    /// [`idle`](EditorWindow::idle).
    pub fn drain_events(&self, mut event: impl FnMut(&str, serde_json::Value)) {
        let events: Vec<_> = self.shared().editor.main_events.lock().drain(..).collect();
        for (name, value) in events {
            event(&name, value);
        }
    }

    /// The plugin data (`DataMap`), saved with the session and handed to
    /// [`Dsp::prepare_data`](crate::Dsp::prepare_data).
    pub fn data(&self) -> DataMap {
        self.shared().pipeline.data.lock().clone()
    }

    /// Replaces the plugin data; the DSP gets what `Dsp::prepare_data` makes of it.
    pub fn set_data(&self, data: DataMap) {
        self.shared().set_data(data, false);
        self.shared().host.mark_dirty();
    }

    /// Whether the plugin data changed other than through this editor (a state load, a
    /// preset) since the last call.
    pub fn data_changed(&self) -> bool {
        let generation = self
            .shared()
            .pipeline
            .data_generation
            .load(Ordering::Acquire);
        generation != self.inner.data_generation.replace(generation)
    }

    /// The editor's own state, saved with the session (a selected tab, a zoom level).
    pub fn editor_state(&self) -> serde_json::Value {
        let mut state = self.shared().editor.state.lock().clone();
        if let Some(object) = state.as_object_mut() {
            object.remove(NOVA_EDITOR_KEY);
        }
        state
    }

    /// Replaces the editor's own state (a JSON object; anything else is ignored). Nova's
    /// own settings in it are kept. It is saved with the session without marking it
    /// changed: keep what the user would mind losing in the plugin data (`set_data`).
    pub fn set_editor_state(&self, state: serde_json::Value) {
        if !state.is_object() {
            log::warn!("native editor: editor state must be a JSON object; ignored");
            return;
        }
        self.shared().replace_editor_state(state);
    }

    /// Asks the host to resize the editor (logical pixels, kept within plugin.toml's
    /// limits). Returns the size the editor has afterwards, or `None` when the host
    /// refused; [`EditorWindow::resized`] follows when the size changed. Call it from an
    /// event handler or [`EditorWindow::idle`], not from inside `resized`.
    pub fn request_resize(&self, size: LogicalSize<f64>) -> Option<LogicalSize<f64>> {
        self.inner.host.request_resize(size)
    }

    /// Opens the host's menu for a parameter (automation, MIDI learn) at `(x, y)` in the
    /// editor (logical pixels from its top left). False when the host has none: show
    /// [`param_menu`](Self::param_menu) then.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't below [`param_count`](Self::param_count);
    /// release builds return false.
    pub fn show_param_menu(&self, index: usize, x: f64, y: f64) -> bool {
        let scale = self.inner.host.host_units_per_logical_pixel();
        let Some(spec) = self.calls().spec(index) else {
            return false;
        };
        self.shared().host.gui.as_ref().is_some_and(|gui| {
            gui.popup_param_menu(
                spec.id,
                (x * scale).round() as i32,
                (y * scale).round() as i32,
            )
        })
    }

    /// Nova's own menu for a parameter, for when the host has none
    /// ([`show_param_menu`](Self::show_param_menu) returned false): the same items, in the
    /// same order, as the web editor's ([`param_menu`](crate::param_menu)). Draw it in
    /// the editor's toolkit; for [`ParamMenuAction::EnterValue`](crate::param_menu::ParamMenuAction)
    /// ask for text ([`parse_param`](Self::parse_param)), for `Reset` call
    /// [`reset_param`](Self::reset_param), and pass a `Perform` item's ID to
    /// [`perform_param_menu`](Self::perform_param_menu). Empty for an index out of range.
    pub fn param_menu(&self, index: usize) -> Vec<crate::param_menu::ParamMenuItem> {
        if index >= self.param_count() {
            return Vec::new();
        }
        crate::param_menu::items(&self.inner.shared, index)
    }

    /// Performs a `Perform` item of [`param_menu`](Self::param_menu) (MIDI learn, the
    /// plugin's own items). False for an index out of range or an action the menu doesn't
    /// have.
    pub fn perform_param_menu(&self, index: usize, action: u32) -> bool {
        index < self.param_count() && crate::param_menu::perform(&self.inner.shared, index, action)
    }

    /// plugin.toml's `[audio] bus_configs` entry in use (0 without any).
    pub fn bus_config(&self) -> usize {
        self.shared().ports.bus_config.load(Ordering::Acquire) as usize
    }

    /// The names of plugin.toml's `[audio] bus_configs` entries, in order; empty without
    /// any.
    pub fn bus_config_names(&self) -> Vec<&'static str> {
        self.shared()
            .info
            .bus_configs
            .iter()
            .map(|set| set.name)
            .collect()
    }

    /// Asks for `[audio] bus_configs` entry `index`, as the web editor's
    /// `client.requestBusConfig` and [`MainContext::request_bus_config`] do: the plugin
    /// changes its own buses (while inactive; the host restarts it first).
    /// [`bus_config`](Self::bus_config) follows once it's applied. False for an index out
    /// of range.
    ///
    /// [`MainContext::request_bus_config`]: crate::MainContext::request_bus_config
    pub fn request_bus_config(&self, index: usize) -> bool {
        self.shared().request_bus_config(index)
    }

    /// The format the host loaded the plugin as.
    pub fn plugin_format(&self) -> PluginFormat {
        self.shared().constants.plugin_format
    }

    /// `None` while the processor runs. Once it stopped after an internal error (the DSP
    /// panicked, and Nova outputs silence until the plugin is restarted), what to show:
    /// see [the module's notes](self#a-processor-that-stopped).
    pub fn fault(&self) -> Option<ProcessingFault> {
        self.calls().fault()
    }

    /// Whether [`fault`](Self::fault) changed (the processor stopped, or a restart brought a
    /// new one) since the last call. For [`EditorWindow::idle`].
    pub fn fault_changed(&self) -> bool {
        let generation = self.shared().host.fault.generation();
        generation != self.inner.fault_generation.replace(generation)
    }

    /// After the processor stopped, asks the host to restart the plugin: each format's own
    /// restart (CLAP `request_restart`, VST3 `restartComponent`; the AU, AAX and standalone
    /// backends restart it themselves). The new processor clears the fault. False, asking
    /// nothing, while the processor runs.
    pub fn request_reload(&self) -> bool {
        self.calls().request_reload()
    }
}

pub mod c_abi;
mod handle;
mod runtime;
#[cfg(feature = "testing")]
mod test_host;

pub use c_abi::CEditor;
pub use handle::EditorHandle;
use handle::{Calls, GuiRequests};
pub(crate) use runtime::create_controller;
#[cfg(feature = "testing")]
pub use test_host::EditorTestHost;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use nova_plugin_api::{OutputEvent, OutputEventList, OutputEvents};

    use super::*;

    struct NoHost;
    impl nova_plugin_api::HostParams for NoHost {
        fn request_flush(&self) {}
    }
    impl nova_plugin_api::HostState for NoHost {
        fn mark_dirty(&self) {}
    }
    impl nova_plugin_api::HostLifecycle for NoHost {
        fn request_restart(&self) {}
        fn request_process(&self) {}
        fn request_callback(&self) {}
    }

    struct NoWindow;
    impl WindowHost for NoWindow {
        fn request_resize(&self, _size: LogicalSize<f64>) -> Option<LogicalSize<f64>> {
            None
        }
        fn host_units_per_logical_pixel(&self) -> f64 {
            1.0
        }
    }

    /// The gesture events the host gets: `(begin, value, end)` as `'b'`, `'v'`, `'e'`.
    struct Gestures(Vec<char>);
    impl OutputEventList for Gestures {
        fn try_push(&mut self, event: OutputEvent<'_>) -> bool {
            self.0.push(match event {
                OutputEvent::ParamGestureBegin(_) => 'b',
                OutputEvent::ParamValue(_) => 'v',
                OutputEvent::ParamGestureEnd(_) => 'e',
                other => panic!("unexpected {other:?}"),
            });
            true
        }
    }

    pub(super) fn context() -> (Arc<Shared>, EditorContext) {
        context_for(&crate::offline::tests::INFO)
    }

    pub(super) fn context_for(info: &'static crate::PluginInfo) -> (Arc<Shared>, EditorContext) {
        let shared = Shared::bare(info, Arc::new(NoHost), Arc::new(NoHost), Arc::new(NoHost));
        let context = EditorContext::new(shared.clone(), Rc::new(NoWindow));
        (shared, context)
    }

    pub(super) static BUS_SETS: crate::PluginInfo = crate::PluginInfo {
        bus_configs: &[
            crate::BusConfig {
                name: "Stereo",
                inputs: 0,
                outputs: 0,
            },
            crate::BusConfig {
                name: "With side-chain",
                inputs: 1,
                outputs: 0,
            },
        ],
        ..crate::offline::tests::INFO
    };

    #[test]
    fn the_editor_reads_and_asks_for_bus_sets() {
        let (shared, editor) = context_for(&BUS_SETS);
        assert_eq!(editor.bus_config(), 0);
        assert_eq!(editor.bus_config_names(), ["Stereo", "With side-chain"]);
        assert!(!editor.request_bus_config(2), "out of range");
        assert!(editor.request_bus_config(1));
        assert_eq!(
            shared.ports.bus_config_request.load(Ordering::Acquire),
            2,
            "as MainContext::request_bus_config leaves it"
        );
        let (_, plain) = context();
        assert!(plain.bus_config_names().is_empty());
        assert!(plain.request_bus_config(0), "the one default set");
    }

    #[test]
    fn an_edit_is_one_host_gesture_and_isnt_echoed_back() {
        let (shared, context) = context();
        context.begin_edit(0);
        let applied = context.set_param_normalized(0, 0.75);
        context.end_edit(0);
        assert_eq!(context.param(0), applied);
        let mut gestures = Gestures(Vec::new());
        shared
            .gestures
            .drain(&mut OutputEvents::from_list(&mut gestures));
        assert_eq!(gestures.0, ['b', 'v', 'e']);
        let mut changed = Vec::new();
        context.drain_param_changes(|index, _| changed.push(index));
        assert!(changed.is_empty(), "the editor's own edit isn't sent back");

        // Automation or a preset: the editor hears it.
        shared.params.set_at(0, shared.info.params[0].default);
        let mut heard = Vec::new();
        context.drain_param_changes(|index, value| heard.push((index, value)));
        assert_eq!(heard, [(0, shared.info.params[0].default)]);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "native editor: parameter 99")]
    fn a_parameter_index_out_of_range_stops_a_debug_build() {
        let (_shared, context) = context();
        context.param(99);
    }

    #[test]
    #[cfg(not(debug_assertions))]
    fn a_parameter_index_out_of_range_reads_as_nothing_in_release() {
        let (shared, context) = context();
        let index = context.param_count();
        assert_eq!(context.param_name(index), "");
        assert_eq!(context.param(index), 0.0);
        assert_eq!(context.param_normalized(index), 0.0);
        assert_eq!(context.format_param(index, 1.0), "");
        assert_eq!(context.parse_param(index, "1"), None);
        context.begin_edit(index);
        assert_eq!(context.set_param(index, 1.0), 0.0);
        assert_eq!(context.set_param_normalized(index, 1.0), 0.0);
        context.end_edit(index);
        assert_eq!(context.reset_param(index), 0.0);
        assert!(!context.show_param_menu(index, 0.0, 0.0));
        let mut gestures = Gestures(Vec::new());
        shared
            .gestures
            .drain(&mut OutputEvents::from_list(&mut gestures));
        assert!(gestures.0.is_empty(), "the host hears nothing");
    }

    /// Runs `frame` over `app` on a thread of its own, as a baseview toolkit runs its
    /// window on Linux: egui-baseview's `App`, iced_baseview's and vizia's apps must be
    /// `Send + 'static` for it.
    fn on_a_toolkit_thread<App: Send + 'static>(
        app: App,
        frame: impl FnOnce(&mut App) + Send + 'static,
    ) {
        std::thread::spawn(move || {
            let mut app = app;
            frame(&mut app);
        })
        .join()
        .expect("the toolkit's thread");
    }

    #[test]
    fn a_handle_edits_from_another_thread_as_one_host_gesture() {
        struct App {
            editor: EditorHandle,
            heard: Vec<(usize, f64)>,
            messages: Vec<u32>,
        }
        let (shared, context) = context();
        let automated = shared
            .params
            .set_at(0, shared.info.params[0].denormalize(0.9));
        assert!(shared.editor.to_editor.push(Message::new(3, &[])));
        let app = App {
            editor: context.handle(),
            heard: Vec::new(),
            messages: Vec::new(),
        };
        let (done, result) = std::sync::mpsc::channel();
        on_a_toolkit_thread(app, move |app| {
            app.editor
                .drain_param_changes(|index, value| app.heard.push((index, value)));
            app.editor
                .drain_messages(|message| app.messages.push(message.tag));
            app.editor.begin_edit(0);
            let applied = app.editor.set_param_normalized(0, 0.25);
            app.editor.end_edit(0);
            assert!(app.editor.send_to_dsp(Message::new(4, &[])));
            done.send((
                std::mem::take(&mut app.heard),
                std::mem::take(&mut app.messages),
                applied,
            ))
            .expect("the test thread");
        });
        let (heard, messages, applied) = result.recv().expect("the toolkit's frame");
        assert_eq!(heard, [(0, automated)]);
        assert_eq!(messages, [3]);
        assert_eq!(context.param(0), applied, "the GUI thread reads the edit");
        let mut gestures = Gestures(Vec::new());
        shared
            .gestures
            .drain(&mut OutputEvents::from_list(&mut gestures));
        assert_eq!(gestures.0, ['b', 'v', 'e'], "one host gesture");
        assert_eq!(
            shared.editor.to_dsp.pop().map(|message| message.tag),
            Some(4)
        );
        let mut echoed = Vec::new();
        context.drain_param_changes(|index, _| echoed.push(index));
        assert!(echoed.is_empty(), "the editor's own edit isn't sent back");
    }

    #[test]
    fn a_handle_does_nothing_once_the_plugin_is_gone() {
        let (shared, context) = context();
        let handle = context.handle();
        let count = handle.param_count();
        drop((shared, context));
        assert_eq!(handle.param_count(), count, "fixed facts stay");
        assert_eq!(handle.param(0), 0.0);
        assert_eq!(handle.set_param(0, 1.0), 0.0);
        handle.begin_edit(0);
        handle.end_edit(0);
        assert!(!handle.send_to_dsp(Message::new(1, &[])));
        handle.drain_messages(|_| panic!("no messages"));
    }

    /// A host whose parameter menu records each popup with the thread that asked.
    #[derive(Default)]
    struct MenuHost {
        popups: parking_lot::Mutex<Vec<(u32, i32, i32, std::thread::ThreadId)>>,
    }
    impl nova_plugin_api::HostGui for MenuHost {
        fn request_resize(
            &self,
            _size: nova_plugin_api::GuiSize,
        ) -> nova_plugin_api::PluginResult<()> {
            Err(nova_plugin_api::PluginError::InvalidState)
        }
        fn popup_param_menu(&self, param_id: u32, x: i32, y: i32) -> bool {
            self.popups
                .lock()
                .push((param_id, x, y, std::thread::current().id()));
            true
        }
    }

    /// A context over a plugin whose host has a parameter menu.
    fn context_with_menu() -> (Arc<MenuHost>, EditorContext) {
        let menu = Arc::new(MenuHost::default());
        let host = crate::shared::HostHandles {
            params: Arc::new(NoHost),
            state: Arc::new(NoHost),
            lifecycle: Arc::new(NoHost),
            gui: Some(menu.clone()),
            audio_ports: None,
            note_ports: None,
            fault: Arc::default(),
        };
        let shared = Shared::new(
            &crate::offline::tests::INFO,
            host,
            crate::shared::PluginConstants::inert(),
        );
        (menu, EditorContext::new(shared, Rc::new(NoWindow)))
    }

    #[test]
    fn a_handle_asks_for_the_param_menu_and_the_gui_thread_shows_it() {
        let (menu, context) = context_with_menu();
        let handle = context.handle();
        on_a_toolkit_thread(handle, |handle| {
            handle.request_param_menu(0, 10.0, 20.0);
            // A later request replaces one still waiting.
            handle.request_param_menu(0, 30.4, 40.6);
        });
        assert!(
            menu.popups.lock().is_empty(),
            "the toolkit's thread never calls the host"
        );
        context.run_gui_requests();
        let id = crate::offline::tests::INFO.params[0].id;
        assert_eq!(
            *menu.popups.lock(),
            [(id, 30, 41, std::thread::current().id())],
            "one menu, the latest, shown from the GUI thread"
        );
        context.run_gui_requests();
        assert_eq!(menu.popups.lock().len(), 1, "shown once");
    }

    #[test]
    fn a_param_menu_asked_for_before_the_editor_hid_or_after_it_closed_is_dropped() {
        let (menu, context) = context_with_menu();
        let handle = context.handle();
        handle.request_param_menu(0, 1.0, 1.0);
        context.set_visible(false);
        context.run_gui_requests();
        drop(context);
        handle.request_param_menu(0, 1.0, 1.0);
        assert!(menu.popups.lock().is_empty());
    }

    #[test]
    fn a_param_menu_asked_for_while_the_editor_is_hidden_never_opens() {
        let (menu, context) = context_with_menu();
        let handle = context.handle();
        context.set_visible(false);
        handle.request_param_menu(0, 1.0, 1.0);
        context.set_visible(true);
        context.run_gui_requests();
        assert!(menu.popups.lock().is_empty(), "not opened on the next show");
        handle.request_param_menu(0, 2.0, 3.0);
        context.run_gui_requests();
        assert_eq!(
            menu.popups.lock().len(),
            1,
            "shown again, it takes requests"
        );
    }

    /// A host that counts restart requests.
    #[derive(Default)]
    pub(super) struct Restarts(pub(super) std::sync::atomic::AtomicU32);
    impl nova_plugin_api::HostLifecycle for Restarts {
        fn request_restart(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
        fn request_process(&self) {}
        fn request_callback(&self) {}
    }

    /// A context over a plugin whose host counts restarts.
    pub(super) fn context_with_restarts() -> (Arc<Shared>, Arc<Restarts>, EditorContext) {
        let restarts = Arc::new(Restarts::default());
        let shared = Shared::bare(
            &crate::offline::tests::INFO,
            Arc::new(NoHost),
            Arc::new(NoHost),
            restarts.clone(),
        );
        let context = EditorContext::new(shared.clone(), Rc::new(NoWindow));
        (shared, restarts, context)
    }

    #[test]
    fn a_processor_fault_shows_until_the_restart_it_asks_for_clears_it() {
        let (shared, restarts, context) = context_with_restarts();
        let handle = context.handle();
        assert_eq!(context.fault(), None);
        assert!(!context.fault_changed());
        assert!(!context.request_reload(), "nothing to reload while it runs");
        assert!(!handle.request_reload());

        shared
            .host
            .fault
            .trip(Some(std::borrow::Cow::Borrowed("index out of bounds")));
        assert!(context.fault_changed());
        assert!(!context.fault_changed(), "one change");
        let fault = context.fault().expect("faulted");
        assert_eq!(
            fault.message.as_deref(),
            cfg!(debug_assertions).then_some("index out of bounds"),
            "the panic's text in debug builds only"
        );
        assert_eq!(handle.fault(), Some(fault));
        assert!(context.request_reload());
        on_a_toolkit_thread(handle.clone(), |handle| assert!(handle.request_reload()));
        assert_eq!(restarts.0.load(Ordering::Relaxed), 2);

        // The restart's activation rearms the latch.
        shared.host.fault.clear();
        assert!(context.fault_changed());
        assert_eq!(context.fault(), None);
        assert_eq!(handle.fault(), None);
        drop((shared, context));
        assert_eq!(handle.fault(), None, "nothing once the plugin is gone");
        assert!(!handle.request_reload());
    }

    #[test]
    fn a_window_size_is_points_on_apple_platforms_and_pixels_elsewhere() {
        let size = window_size(LogicalSize::new(320.0, 220.5), 1.5);
        if cfg!(target_vendor = "apple") {
            assert_eq!(size, Size::Logical(LogicalSize::new(320.0, 220.5)));
        } else {
            assert_eq!(size, Size::Physical(PhysicalSize::new(480, 331)));
        }
    }

    #[test]
    fn messages_arrive_dsp_first_then_main_thread() {
        let (shared, context) = context();
        assert!(shared.editor.to_editor.push(Message::new(1, &[0.5])));
        shared
            .editor
            .from_main
            .lock()
            .push_back(Message::new(2, &[]));
        let mut tags = Vec::new();
        context.drain_messages(|message| tags.push(message.tag));
        assert_eq!(tags, [1, 2]);
        context.drain_messages(|message| tags.push(message.tag));
        assert_eq!(tags.len(), 2, "drained once");
    }

    #[test]
    fn editor_state_keeps_novas_own_settings() {
        let (shared, context) = context();
        shared.editor.state.lock()[NOVA_EDITOR_KEY] = serde_json::json!({ "userScale": 1.5 });
        context.set_editor_state(serde_json::json!({ "tab": "mix" }));
        assert_eq!(context.editor_state(), serde_json::json!({ "tab": "mix" }));
        assert_eq!(
            shared.editor.state.lock()[NOVA_EDITOR_KEY]["userScale"],
            serde_json::json!(1.5)
        );
        context.set_editor_state(serde_json::json!("not an object"));
        assert_eq!(context.editor_state(), serde_json::json!({ "tab": "mix" }));
    }

    #[test]
    fn an_editor_cannot_write_novas_settings_through_its_state() {
        let (shared, context) = context();
        let state = serde_json::json!({ "tab": "mix", NOVA_EDITOR_KEY: { "window": [1, 1] } });
        context.set_editor_state(state);
        assert_eq!(
            *shared.editor.state.lock(),
            serde_json::json!({ "tab": "mix" })
        );
    }
}
