//! The rack's state shared by its CLAP extensions, and its main-thread side: the hosted
//! plugin, the graph it runs in, and what passes between the rack's host and the child.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use nova::graph::{Connection, Graph, GraphConfig, GraphProcessor, NodeId};
use nova::host_kit::MainCell;
use nova::hosting::nesting::{HostingChain, NestedInstance, NestingLimits, load_nested};
use nova::hosting::{GuiApi, HostError, HostInfo, HostRequest, Tail};
use nova::plugin_api::{
    GuiSize, HostGui, HostLifecycle, HostParams, HostState, HostWindow, PluginInstanceContext,
};
use raw_window_handle::RawWindowHandle;

use crate::nova_generated::{PLUGIN, param};
use crate::state::{RackConfig, RackState};

/// The `status` parameter's values.
pub(crate) mod status {
    pub(crate) const OK: u32 = 0;
    pub(crate) const NO_CHILD: u32 = 1;
    pub(crate) const FAILED: u32 = 2;
    pub(crate) const RECURSION: u32 = 3;
}

/// The child parameter the Macro drives, with its range (read once when the child loads).
#[derive(Debug, Clone, Copy)]
pub(crate) struct MapTarget {
    pub(crate) id: u32,
    pub(crate) min: f64,
    pub(crate) max: f64,
}

impl MapTarget {
    pub(crate) fn to_child(self, normalized: f64) -> f64 {
        self.min + normalized.clamp(0.0, 1.0) * (self.max - self.min)
    }

    fn normalized(self, plain: f64) -> f64 {
        let span = self.max - self.min;
        if span > 0.0 {
            ((plain - self.min) / span).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// An `f64` in an atomic, for parameter values read from any thread.
pub(crate) struct AtomicF64(AtomicU64);

impl AtomicF64 {
    pub(crate) fn new(value: f64) -> Self {
        Self(AtomicU64::new(value.to_bits()))
    }

    pub(crate) fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Acquire))
    }

    pub(crate) fn set(&self, value: f64) {
        self.0.store(value.to_bits(), Ordering::Release);
    }
}

/// Everything the rack's CLAP extensions and processor share. The hosted plugin itself
/// is in `main`, reachable on the main thread only; the rest is atomics (the audio thread
/// reads them) and caches for calls made off the main thread.
pub(crate) struct Shared {
    pub(crate) main: MainCell<RefCell<MainSide>>,
    pub(crate) host_lifecycle: Arc<dyn HostLifecycle>,
    host_state: Arc<dyn HostState>,
    host_params: Arc<dyn HostParams>,
    pub(crate) host_gui: Arc<dyn HostGui>,
    pub(crate) macro_value: AtomicF64,
    /// The Macro changed with no event to carry it to the child (a flush while active);
    /// the processor sends it at its next block.
    pub(crate) macro_dirty: AtomicBool,
    pub(crate) bypass: AtomicBool,
    pub(crate) child_latency: AtomicU32,
    /// The child's tail in samples (`i32::MAX`: infinite), and whether the rack's host
    /// still has to be told it changed.
    pub(crate) tail: AtomicU32,
    pub(crate) tail_dirty: AtomicBool,
    pub(crate) monitor: AtomicF64,
    pub(crate) violations: AtomicU32,
    pub(crate) status: AtomicU32,
    pub(crate) status_text: Mutex<String>,
    /// The last state saved on the main thread, for a save asked from another thread
    /// (which takes the parameters as they are now). An empty rack until then.
    saved: Mutex<RackState>,
    /// A state loaded off the main thread, applied at the next main-thread callback.
    pending_state: Mutex<Option<LoadedState>>,
    pub(crate) callback_pending: AtomicBool,
    pub(crate) active: AtomicBool,
    /// The host deactivated the rack, or closed its editor, while the main side couldn't
    /// be reached (see [`Shared::with_main`]): done at the next main-thread callback.
    deactivate_pending: AtomicBool,
    close_editor_pending: AtomicBool,
    /// The open editor's size, `width << 32 | height` (zero while closed), for size
    /// queries off the main thread.
    pub(crate) gui_size: AtomicU64,
    pub(crate) gui_resizable: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

impl Shared {
    /// On the main thread (the adapter creates instances in `plugin.init`).
    pub(crate) fn new(context: &PluginInstanceContext) -> Self {
        // A parent rack in this binary passed its chain while creating us; otherwise we are
        // the top of our chain (an outer host in another binary can't be seen: see the
        // crate docs).
        let inherited = HostingChain::inherited();
        let chain = inherited
            .clone()
            .unwrap_or_else(|| HostingChain::default().child(PLUGIN.id).unwrap_or_default());
        Self {
            main: MainCell::new(RefCell::new(MainSide {
                chain,
                inherited: inherited.is_some(),
                config: RackConfig::default(),
                orphan_state: Vec::new(),
                child: None,
                graph: None,
                deferred: None,
                editor: None,
                own_status: (status::NO_CHILD, "no plugin loaded".into()),
            })),
            host_lifecycle: context.host_lifecycle.clone(),
            host_state: context.host_state.clone(),
            host_params: context.host_params.clone(),
            host_gui: context.host_gui.clone(),
            macro_value: AtomicF64::new(0.5),
            macro_dirty: AtomicBool::new(false),
            bypass: AtomicBool::new(false),
            child_latency: AtomicU32::new(0),
            tail: AtomicU32::new(0),
            tail_dirty: AtomicBool::new(false),
            monitor: AtomicF64::new(0.0),
            violations: AtomicU32::new(0),
            status: AtomicU32::new(status::NO_CHILD),
            status_text: Mutex::new("no plugin loaded".into()),
            saved: Mutex::new(RackState::default()),
            pending_state: Mutex::new(None),
            callback_pending: AtomicBool::new(false),
            active: AtomicBool::new(false),
            deactivate_pending: AtomicBool::new(false),
            close_editor_pending: AtomicBool::new(false),
            gui_size: AtomicU64::new(0),
            gui_resizable: AtomicBool::new(false),
        }
    }

    /// Runs `f` on the main-thread side: `None` off the main thread, or when the main
    /// side is already in use further up this thread's stack (a host calling back into
    /// the rack from inside a call the rack made).
    pub(crate) fn with_main<R>(&self, f: impl FnOnce(&mut MainSide, &Self) -> R) -> Option<R> {
        let cell = self.main.get()?;
        let mut main = cell.try_borrow_mut().ok()?;
        Some(f(&mut main, self))
    }

    /// The host deactivated the rack and its processor is gone: the graph goes too, and
    /// a state that waited for this is applied, now or at the next main-thread callback.
    pub(crate) fn deactivated(&self) {
        if self
            .with_main(|main, shared| main.deactivated(shared))
            .is_none()
        {
            self.deactivate_pending.store(true, Ordering::Release);
            self.request_callback();
        }
    }

    /// The host closed the rack's editor: the child's goes with it, now or at the next
    /// main-thread callback.
    pub(crate) fn close_editor(&self) {
        if self
            .with_main(|main, shared| main.close_editor(shared))
            .is_none()
        {
            self.close_editor_pending.store(true, Ordering::Release);
            self.request_callback();
        }
    }

    /// Asks the host for `on_main_thread`, once until it comes. From the audio thread
    /// only when something changed, never every block.
    pub(crate) fn request_callback(&self) {
        if !self.callback_pending.swap(true, Ordering::AcqRel) {
            self.host_lifecycle.request_callback();
        }
    }

    pub(crate) fn save(&self) -> Result<Vec<u8>, String> {
        // A state the host loaded and the main thread hasn't taken yet is the rack's state,
        // with the parameters as they are now.
        if let Some(pending) = lock(&self.pending_state).as_ref() {
            return self.with_current_params(&pending.state).encode();
        }
        match self.with_main(MainSide::state) {
            Some(state) => {
                let bytes = state.encode()?;
                *lock(&self.saved) = state;
                Ok(bytes)
            }
            // The child can't be asked off the main thread: its state as last saved there.
            // The parameters are the rack's own atomics, so they are as the host set them:
            // a host that saves from its own thread and restores right away reads back
            // what it set (pluginval's discrete parameter restoration, as an AU).
            None => self.with_current_params(&lock(&self.saved)).encode(),
        }
    }

    pub(crate) fn restore(&self, bytes: Vec<u8>) -> Result<(), String> {
        // Refused here, whatever thread: the host learns the state was bad.
        let state = RackState::decode(&bytes)?;
        // The rack's own parameters are atomics, so they take the state at once from any
        // thread: a host reading them back right after the load sees the loaded values,
        // even while the rest waits for the main thread.
        // They are set here only: by the time the rest is applied the host may have
        // moved them again.
        self.macro_value.set(state.config.macro_value);
        self.bypass.store(state.config.bypass, Ordering::Release);
        let mut loaded = Some(LoadedState { state, bytes });
        self.with_main(|main, shared| {
            if let Some(loaded) = loaded.take() {
                // Newer than a state still waiting from another thread.
                *lock(&shared.pending_state) = None;
                main.apply_state(shared, loaded);
            }
        });
        if let Some(loaded) = loaded {
            *lock(&self.pending_state) = Some(loaded);
        }
        // The main thread's next pass gives the graph the bypass and takes a waiting state.
        self.request_callback();
        Ok(())
    }

    /// `state` with the Macro and the bypass as they are now: a loaded state not yet
    /// applied, or the last one saved on the main thread, saved after the host moved
    /// either parameter.
    fn with_current_params(&self, state: &RackState) -> RackState {
        let mut state = state.clone();
        state.config.macro_value = self.macro_value.get();
        state.config.bypass = self.bypass.load(Ordering::Acquire);
        state
    }

    pub(crate) fn on_main_thread(&self) {
        self.callback_pending.store(false, Ordering::Release);
        if self.with_main(MainSide::on_main_thread).is_none() {
            // Busy further up the stack: come back.
            self.request_callback();
        }
    }

    fn set_macro_from_child(&self, value: f64) {
        self.macro_value.set(value);
        self.host_params
            .rescan(nova::plugin_api::ParamRescanFlags::VALUES);
    }
}

/// The size the rack's editor opens at while no child editor is in it (no child, or one
/// without an editor that opens): an empty view in the host's window. The host may make
/// it larger, not smaller.
pub(crate) const EMPTY_EDITOR: GuiSize = GuiSize {
    width: 400,
    height: 120,
};

/// The nearest size the empty editor takes to `size`.
pub(crate) fn empty_editor_size(size: GuiSize) -> GuiSize {
    GuiSize {
        width: size.width.max(EMPTY_EDITOR.width),
        height: size.height.max(EMPTY_EDITOR.height),
    }
}

/// The rack's editor, open while its host has it open. The child's editor is created
/// inside it whenever there is a child with an editor; without one it stays empty.
pub(crate) struct Editor {
    pub(crate) parent: Option<HostWindow>,
    pub(crate) shown: bool,
    /// The child's editor is created and placed in it.
    pub(crate) embeds_child: bool,
    /// Its size while no child editor is in it.
    pub(crate) empty_size: GuiSize,
}

pub(crate) struct Child {
    nested: NestedInstance,
    map: Option<MapTarget>,
    monitor: Option<u32>,
    /// The child is a Nova Rack: its status and violations are passed up.
    is_rack: bool,
}

/// A state the host loaded, read once: what it says, and the bytes it came as (a child
/// that inherits the rack's state gets them whole).
struct LoadedState {
    state: RackState,
    bytes: Vec<u8>,
}

/// The main-thread side: everything that touches the hosted plugin.
pub(crate) struct MainSide {
    /// This rack's own hosting chain (its ID last): its children are checked against it.
    chain: HostingChain,
    inherited: bool,
    config: RackConfig,
    /// The child's state as the rack was given it, kept while the child isn't loaded (a
    /// missing plugin, a refused load) so that saving the rack doesn't lose it.
    orphan_state: Vec<u8>,
    child: Option<Child>,
    /// While active: the graph the child runs in (its processor is on the audio thread).
    graph: Option<Graph>,
    /// A state that changes the child while active, applied once deactivated.
    deferred: Option<LoadedState>,
    pub(crate) editor: Option<Editor>,
    own_status: (u32, String),
}

fn host_info() -> HostInfo {
    HostInfo {
        name: PLUGIN.name.into(),
        vendor: PLUGIN.vendor.into(),
        url: String::new(),
        version: env!("CARGO_PKG_VERSION").into(),
    }
}

/// The CLAP window the host gave, as the handle `nova_plugin_host` passes on.
pub(crate) fn raw_window(window: HostWindow) -> RawWindowHandle {
    use raw_window_handle::{AppKitWindowHandle, Win32WindowHandle, XlibWindowHandle};
    match window {
        HostWindow::Cocoa { ns_view } => {
            // The view's address as the non-null pointer it is.
            let view = std::ptr::NonNull::<std::ffi::c_void>::dangling().with_addr(ns_view);
            RawWindowHandle::AppKit(AppKitWindowHandle::new(view))
        }
        HostWindow::Win32 { hwnd } => RawWindowHandle::Win32(Win32WindowHandle::new(hwnd)),
        HostWindow::X11 { window } => {
            RawWindowHandle::Xlib(XlibWindowHandle::new(window.get() as _))
        }
    }
}

impl MainSide {
    /// The hosted plugin, if one is loaded.
    pub(crate) fn child_instance(&mut self) -> Option<&mut nova::hosting::ClapInstance> {
        self.child.as_mut().map(|child| &mut child.nested.instance)
    }

    /// Sets the child parameter the Macro drives (inactive: flushed at once).
    pub(crate) fn apply_macro(&mut self, normalized: f64) {
        if let Some(child) = self.child.as_mut() {
            child.apply_macro(normalized);
        }
    }

    /// The child, while its editor is the one in the rack's.
    pub(crate) fn embedded_child(&mut self) -> Option<&mut nova::hosting::ClapInstance> {
        let embeds = self
            .editor
            .as_ref()
            .is_some_and(|editor| editor.embeds_child);
        self.child_instance().filter(|_| embeds)
    }

    /// Re-reads the child editor's size after the rack's host changed it.
    pub(crate) fn editor_changed(&mut self, shared: &Shared) {
        self.refresh(shared);
    }

    /// Opens the rack's editor, with the child's inside it if there is one.
    pub(crate) fn open_editor(&mut self, shared: &Shared) {
        self.editor = Some(Editor {
            parent: None,
            shown: false,
            embeds_child: false,
            empty_size: EMPTY_EDITOR,
        });
        self.embed_child_editor();
        self.refresh(shared);
    }

    /// Closes the rack's editor and the child's inside it.
    pub(crate) fn close_editor(&mut self, shared: &Shared) {
        self.release_child_editor();
        self.editor = None;
        shared.gui_size.store(0, Ordering::Release);
    }

    /// Creates the child's editor inside the open rack editor, placed and shown as the
    /// rack's is. A child without one (or whose editor fails) leaves the rack's empty.
    fn embed_child_editor(&mut self) {
        let Some(editor) = self.editor.as_mut() else {
            return;
        };
        let Some(child) = self.child.as_mut() else {
            return;
        };
        let instance = &mut child.nested.instance;
        if !instance.has_gui() {
            return;
        }
        let embedded = instance
            .create_gui(GuiApi::native(), false)
            .and_then(|()| match editor.parent {
                Some(parent) => instance.set_gui_parent(raw_window(parent)),
                None => Ok(()),
            })
            .and_then(|()| {
                if editor.shown {
                    instance.show_gui()
                } else {
                    Ok(())
                }
            });
        match embedded {
            Ok(()) => editor.embeds_child = true,
            Err(error) => {
                log::warn!(
                    "nova rack: the child's editor didn't open, the rack's stays empty: {error}"
                );
                instance.destroy_gui();
            }
        }
    }

    /// Destroys the child's editor, leaving the rack's open and empty.
    fn release_child_editor(&mut self) {
        let Some(editor) = self.editor.as_mut().filter(|editor| editor.embeds_child) else {
            return;
        };
        editor.embeds_child = false;
        if let Some(child) = self.child.as_mut() {
            child.nested.instance.destroy_gui();
        }
    }

    /// The open editor's size, and whether the host may resize it: none while closed, or
    /// while the child's editor doesn't say.
    fn editor_size(&mut self) -> Option<(GuiSize, bool)> {
        let editor = self.editor.as_ref()?;
        if !editor.embeds_child {
            return Some((editor.empty_size, true));
        }
        let instance = self.embedded_child()?;
        let (width, height) = instance.gui_size()?;
        Some((GuiSize { width, height }, instance.can_resize_gui()))
    }

    fn set_own_status(&mut self, shared: &Shared, code: u32, text: String) {
        if code != status::OK {
            log::warn!("nova rack: {text}");
        }
        self.own_status = (code, text);
        self.refresh(shared);
    }

    fn state(&mut self, shared: &Shared) -> RackState {
        // A state waiting for deactivation has already set the Macro and the bypass, while
        // the child and its configuration are still the old ones: until it is applied, it
        // is the state to save, with the parameters as they are now.
        if let Some(deferred) = &self.deferred {
            return shared.with_current_params(&deferred.state);
        }
        let mut config = self.config.clone();
        config.macro_value = shared.macro_value.get();
        config.bypass = shared.bypass.load(Ordering::Acquire);
        let child_state = if config.child_inherits_state {
            Vec::new()
        } else {
            match self.child.as_mut() {
                Some(child) if child.nested.instance.has_state() => {
                    match child.nested.instance.save_state() {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            log::warn!("nova rack: the child couldn't save its state: {error}");
                            self.orphan_state.clone()
                        }
                    }
                }
                _ => self.orphan_state.clone(),
            }
        };
        RackState {
            config,
            child_state,
        }
    }

    /// Everything of a loaded state but the Macro and the bypass, which `Shared::restore`
    /// set when the host loaded it.
    fn apply_state(&mut self, shared: &Shared, loaded: LoadedState) {
        // Newer than a state still waiting for deactivation.
        self.deferred = None;
        let config = &loaded.state.config;
        if !self.inherited
            && let Some(limits) = config.nesting
        {
            let limits = NestingLimits {
                max_depth: limits.max_depth,
                max_same_plugin: limits.max_same_plugin,
            };
            match HostingChain::new(limits).child(PLUGIN.id) {
                Ok(chain) => self.chain = chain,
                Err(error) => log::warn!("nova rack: limits refuse even the rack: {error}"),
            }
        }
        let same_child = self.child.is_some() && self.config.child == config.child;
        if !same_child && shared.active.load(Ordering::Acquire) {
            // The child's processor is on the audio thread: swap it between activations.
            self.deferred = Some(loaded);
            shared.host_lifecycle.request_restart();
            return;
        }
        let LoadedState { state, bytes } = loaded;
        let child_state = if state.config.child_inherits_state {
            bytes
        } else {
            state.child_state
        };
        if same_child {
            // The same plugin: only its state changes, which CLAP allows while active.
            self.config = state.config;
            if let Some(child) = self.child.as_mut() {
                child.read_config(&self.config);
                if !child_state.is_empty()
                    && let Err(error) = child.nested.instance.load_state(&child_state)
                {
                    let text = format!(
                        "{} refused its state: {error}",
                        child.nested.chain.ids().last().map_or("", String::as_str)
                    );
                    return self.set_own_status(shared, status::FAILED, text);
                }
            }
            return self.refresh(shared);
        }
        self.replace_child(shared, state.config, child_state);
    }

    /// Loads the configured child (inactive), passing it its state. An open editor stays
    /// open, with the new child's editor in it (or empty), and asks the host for its size.
    fn replace_child(&mut self, shared: &Shared, config: RackConfig, child_state: Vec<u8>) {
        self.release_child_editor();
        self.child = None;
        self.config = config;
        self.orphan_state = child_state;
        let (code, text) = self.load_child();
        self.embed_child_editor();
        if let Some((size, _)) = self.editor_size() {
            let _ = shared.host_gui.request_resize(size);
        }
        self.set_own_status(shared, code, text);
    }

    /// Loads the configured child, if any, and gives it the state kept for it: the rack's
    /// status afterwards.
    fn load_child(&mut self) -> (u32, String) {
        let Some(wanted) = self.config.child.clone() else {
            return (status::NO_CHILD, "no plugin loaded".into());
        };
        let nested = match load_nested(&wanted.path, &wanted.id, &host_info(), &self.chain) {
            Ok(nested) => nested,
            Err(HostError::Recursion(error)) => return (status::RECURSION, error.to_string()),
            Err(error) => {
                let text = format!(
                    "couldn't load {} from {}: {error}",
                    wanted.id,
                    wanted.path.display()
                );
                return (status::FAILED, text);
            }
        };
        let mut child = Child {
            is_rack: wanted.id == PLUGIN.id,
            nested,
            map: None,
            monitor: None,
        };
        child.read_config(&self.config);
        let mut result = (status::OK, format!("hosting {}", wanted.id));
        if !self.orphan_state.is_empty() {
            match child.nested.instance.load_state(&self.orphan_state) {
                Ok(()) => self.orphan_state.clear(),
                Err(error) => {
                    result = (
                        status::FAILED,
                        format!("{} refused its state: {error}", wanted.id),
                    );
                }
            }
        }
        // The child's own state is the truth for the mapped parameter: the Macro's saved
        // value isn't pushed onto it (they agree when both were saved together).
        self.child = Some(child);
        result
    }

    /// Builds the graph around the child and activates it: the processor for the audio
    /// thread, the Macro's target and the latency to report.
    pub(crate) fn activate(
        &mut self,
        shared: &Shared,
        sample_rate: f64,
        min_block: u32,
        max_block: u32,
    ) -> (GraphProcessor, Option<MapTarget>, u32) {
        if let Some(deferred) = self.deferred.take() {
            self.apply_state(shared, deferred);
        }
        let (mut graph, processor) =
            Graph::new(GraphConfig::new(sample_rate, max_block as usize).with_channels(2, 2));
        let mut node = None;
        let mut failure = None;
        if let Some(child) = self.child.as_mut() {
            match child
                .nested
                .instance
                .activate(sample_rate, min_block, max_block)
            {
                Ok(child_processor) => {
                    let id = graph.add_node(child_processor);
                    // An instrument has no audio input: only its output and events are
                    // wired then.
                    let has_input = graph
                        .node_info(id)
                        .is_some_and(|info| info.layout.audio_inputs > 0);
                    let wired = if has_input {
                        graph.connect_audio(NodeId::INPUT, id).map(|_| ())
                    } else {
                        Ok(())
                    }
                    .and_then(|()| graph.connect_audio(id, NodeId::OUTPUT))
                    .and_then(|_| graph.connect(Connection::events(NodeId::INPUT, id)));
                    match wired {
                        Ok(()) => node = Some(id),
                        Err(error) => failure = Some(format!("couldn't wire the child: {error:?}")),
                    }
                }
                Err(error) => failure = Some(format!("couldn't activate the child: {error}")),
            }
        }
        if node.is_none() {
            // Nothing (working) to host: pass the audio through.
            graph.clear();
            if let Err(error) = graph.connect_audio(NodeId::INPUT, NodeId::OUTPUT) {
                log::warn!("nova rack: couldn't wire the pass-through: {error:?}");
            }
        }
        let latency = graph.commit();
        if let Some(id) = node {
            graph.set_bypassed(id, shared.bypass.load(Ordering::Acquire));
        }
        let map = node.and_then(|_| self.child.as_ref()?.map);
        let tail = node
            .and_then(|_| self.child.as_ref()?.nested.instance.tail())
            .map_or(0, Tail::clap_frames);
        shared.tail.store(tail, Ordering::Release);
        self.graph = Some(graph);
        if let Some(text) = failure {
            self.set_own_status(shared, status::FAILED, text);
        }
        (processor, map, latency)
    }

    /// After the processor (and with it the child's) was dropped.
    pub(crate) fn deactivated(&mut self, shared: &Shared) {
        self.graph = None;
        if let Some(deferred) = self.deferred.take() {
            self.apply_state(shared, deferred);
        }
    }

    fn on_main_thread(&mut self, shared: &Shared) {
        let active = shared.active.load(Ordering::Acquire);
        // Not when the host has activated the rack again since: the graph is the new one.
        if shared.deactivate_pending.swap(false, Ordering::AcqRel) && !active {
            self.deactivated(shared);
        }
        if shared.close_editor_pending.swap(false, Ordering::AcqRel) {
            self.close_editor(shared);
        }
        let pending = lock(&shared.pending_state).take();
        if let Some(pending) = pending {
            self.apply_state(shared, pending);
        }
        if let Some(graph) = self.graph.as_mut() {
            // Frees what the audio thread handed back.
            graph.poll();
            let bypass = shared.bypass.load(Ordering::Acquire);
            let ids: Vec<NodeId> = graph.nodes().map(|(id, _)| id).collect();
            for id in ids
                .into_iter()
                .filter(|id| *id != NodeId::INPUT && *id != NodeId::OUTPUT)
            {
                graph.set_bypassed(id, bypass);
            }
        }
        let Some(child) = self.child.as_mut() else {
            return;
        };
        if !active && shared.macro_dirty.swap(false, Ordering::AcqRel) {
            child.apply_macro(shared.macro_value.get());
        }
        for request in child.nested.instance.poll() {
            match request {
                // The child's latency (or something else fixed at activation) changed:
                // the rack's host has to restart the rack, which restarts the child and
                // reports the new latency up from the rack's activate.
                HostRequest::Restart | HostRequest::LatencyChanged => {
                    if active {
                        shared.host_lifecycle.request_restart();
                    }
                }
                // Passed up from the audio thread (tail.changed is an audio-thread call):
                // the processor tells the rack's host at its next block.
                HostRequest::TailChanged => {
                    let tail = child.nested.instance.tail().map_or(0, Tail::clap_frames);
                    shared.tail.store(tail, Ordering::Release);
                    shared.tail_dirty.store(true, Ordering::Release);
                }
                HostRequest::StateDirty => shared.host_state.mark_dirty(),
                HostRequest::ParamChanged { id, value } => {
                    if let Some(map) = child.map.filter(|map| map.id == id) {
                        shared.set_macro_from_child(map.normalized(value));
                    }
                }
                HostRequest::GuiResize { width, height } => {
                    if let Err(error) = shared.host_gui.request_resize(GuiSize { width, height }) {
                        log::debug!("nova rack: the host kept the editor's size: {error}");
                    }
                }
                HostRequest::GuiResizeHintsChanged => shared.host_gui.resize_hints_changed(),
                _ => {}
            }
        }
        self.refresh(shared);
    }

    /// Updates the read-only parameters from the child, and the cached editor size.
    fn refresh(&mut self, shared: &Shared) {
        let (mut code, mut text) = self.own_status.clone();
        let mut violations = 0;
        if let Some(child) = self.child.as_mut() {
            let instance = &mut child.nested.instance;
            if let Some(value) = child.monitor.and_then(|id| instance.param_value(id)) {
                shared.monitor.set(value);
            }
            violations = instance
                .thread_violations()
                .iter()
                .map(|violation| violation.count)
                .sum::<u32>();
            if child.is_rack {
                // A rack inside: its own problems are ours to report.
                violations += instance
                    .param_value(param::THREAD_VIOLATIONS)
                    .unwrap_or(0.0) as u32;
                let inner = instance.param_value(param::STATUS).unwrap_or(0.0) as u32;
                if code == status::OK && inner != status::OK {
                    code = inner;
                    let inner_text = instance.param_to_text(param::STATUS, f64::from(inner));
                    text = format!("inside {}: {}", PLUGIN.name, inner_text.unwrap_or_default());
                }
            }
        }
        if let Some((size, resizable)) = self.editor_size() {
            shared.gui_size.store(
                u64::from(size.width) << 32 | u64::from(size.height),
                Ordering::Release,
            );
            shared.gui_resizable.store(resizable, Ordering::Release);
        }
        shared.violations.store(violations, Ordering::Release);
        shared.status.store(code, Ordering::Release);
        *lock(&shared.status_text) = text;
    }
}

impl Child {
    fn read_config(&mut self, config: &RackConfig) {
        let instance = &self.nested.instance;
        self.map = config.map_param.and_then(|id| {
            let info = instance.param(id)?;
            Some(MapTarget {
                id,
                min: info.min,
                max: info.max,
            })
        });
        self.monitor = config
            .monitor_param
            .filter(|id| instance.param(*id).is_some());
    }

    /// Sets the mapped child parameter while the rack is inactive (flushed at once).
    fn apply_macro(&mut self, normalized: f64) {
        if let Some(map) = self.map
            && let Err(error) = self
                .nested
                .instance
                .set_param(map.id, map.to_child(normalized))
        {
            log::warn!("nova rack: the child refused the Macro's value: {error}");
        }
    }
}

#[cfg(test)]
mod tests;
