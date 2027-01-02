//! An LV2 plugin instance, main-thread half: loading, parameters (its control input
//! ports), state and activation.
//!
//! LV2 takes the sample rate when an instance is made, so the host makes one at load to
//! read and set parameters, and makes it again with the state carried over when the host
//! activates it at another rate or block size.

use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use libloading::Library;
use nova_sync::{FrameRing, SpscRing};
use serde::{Deserialize, Serialize};

use super::atom::Sequence;
use super::features::{Features, SEQUENCE_BYTES, supported};
use super::ffi::{DESCRIPTOR_SYMBOL, Descriptor, DescriptorFunction, Feature, Handle};
use super::logging::Log;
use super::node::Lv2Node;
use super::patch::{self, Patch};
use super::paths::{self, Paths};
use super::presets;
use super::state::{self, Property};
use super::ui;
use super::uris::lv2;
use super::worker::Worker;
use super::world::{self, Direction, Plugin, PortKind};
use crate::error::HostError;
use crate::extensions::{PortShape, PortShapes};
use crate::host::HostRequest;
use crate::params::ParamInfo;

/// The rate and block size an instance is made with before the host activates it.
const FIRST_RATE: f64 = 48_000.0;
const FIRST_BLOCK: u32 = 1024;
/// Parameter changes in flight to a running instance; more wait for the next block.
const CHANGES: usize = 1024;
/// Atom messages in flight between the plugin and its editor, each way, and their bytes.
pub(crate) const MESSAGES: usize = 256;
pub(crate) const MESSAGE_BYTES: usize = 256 * 1024;
/// `CLAP_PARAM_IS_STEPPED`, `CLAP_PARAM_IS_HIDDEN`, `CLAP_PARAM_IS_ENUM`.
const STEPPED: u32 = 1 << 0;
const HIDDEN: u32 = 1 << 2;
const ENUM: u32 = 1 << 16;
/// `lv2:freeWheeling`: an input port set to 1 while the host renders offline.
const FREE_WHEELING: &str = "http://lv2plug.in/ns/lv2core#freeWheeling";

/// An instance and the buffers its non-audio ports are connected to, shared by the main
/// thread (making, activating, ending it) and the audio thread (running it).
pub(crate) struct Core {
    pub(crate) descriptor: *const Descriptor,
    pub(crate) handle: Handle,
    /// Every port's value by port index (control ports only are connected to theirs).
    pub(crate) controls: Box<[f32]>,
    /// Atom ports' sequences, by port index.
    pub(crate) sequences: Vec<Option<Sequence>>,
    /// CV ports' buffers, by port index (silent inputs, ignored outputs).
    cv: Vec<Option<Vec<f32>>>,
    /// Between the plugin's `activate` and `deactivate`.
    pub(crate) active: bool,
    worker: Worker,
    _features: Features,
    /// Declared last: the code goes after the instance.
    _library: Arc<Library>,
}

// SAFETY: the handle and the buffers are used by one thread at a time (behind the
// mutex), which LV2 allows for an instance.
unsafe impl Send for Core {}

impl Core {
    pub(crate) fn descriptor(&self) -> &Descriptor {
        // SAFETY: static data of the library the core keeps loaded.
        unsafe { &*self.descriptor }
    }

    pub(crate) fn connect(&mut self, port: u32, data: *mut std::ffi::c_void) {
        if let Some(connect) = self.descriptor().connect_port {
            // SAFETY: a live instance and a buffer that stays valid until the next
            // connection.
            unsafe { connect(self.handle, port, data) };
        }
    }

    fn activate(&mut self) {
        let _paused = self.worker.pause();
        self.worker.clear();
        if let Some(activate) = self.descriptor().activate {
            // SAFETY: a live, inactive instance, its worker paused.
            unsafe { activate(self.handle) };
        }
        self.active = true;
    }

    /// Runs one block, then gives the plugin the answers its worker has.
    pub(crate) fn run(&mut self, frames: u32) {
        if let Some(run) = self.descriptor().run {
            // SAFETY: an active instance with every port connected.
            unsafe { run(self.handle, frames) };
        }
        self.worker.deliver(self.handle);
    }

    pub(crate) fn deactivate(&mut self) {
        if !std::mem::take(&mut self.active) {
            return;
        }
        // Work queued while active doesn't run on the inactive instance.
        let _paused = self.worker.pause();
        self.worker.clear();
        if let Some(deactivate) = self.descriptor().deactivate {
            // SAFETY: an instance activated earlier, its worker paused.
            unsafe { deactivate(self.handle) };
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        // Its work stops before the instance is deactivated and goes.
        self.worker.stop();
        self.deactivate();
        if let Some(cleanup) = self.descriptor().cleanup {
            // SAFETY: the instance, ended once; its features and code outlive the call.
            unsafe { cleanup(self.handle) };
        }
    }
}

/// What the instance and its node share.
pub(crate) struct Shared {
    pub(crate) core: Mutex<Core>,
    /// Every port's value as last seen, by port index (f32 bits), for the main thread.
    pub(crate) values: Box<[AtomicU32]>,
    /// Parameter changes for the running instance: port index and value.
    pub(crate) changes: SpscRing<(u32, f32)>,
    /// A node is running the instance.
    pub(crate) running: AtomicBool,
    /// Atoms its editor sent an input port (port index and type), for the next block.
    pub(crate) to_plugin: FrameRing<(u32, u32)>,
    /// Atoms its output ports sent (port index and type), for its editor and its patch
    /// parameters.
    pub(crate) from_plugin: FrameRing<(u32, u32)>,
    /// The host reads what the plugin sends (an editor is open, or it has patch
    /// parameters): the node queues it in `from_plugin`.
    pub(crate) listening: AtomicBool,
}

impl Shared {
    fn value(&self, port: u32) -> Option<f32> {
        self.values
            .get(port as usize)
            .map(|value| f32::from_bits(value.load(Ordering::Acquire)))
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        self.core
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

/// A hosted LV2 plugin (see the module).
pub struct Lv2Instance {
    plugin: Plugin,
    library: Arc<Library>,
    descriptor: *const Descriptor,
    /// The instance's handle, as in the core: saving reads it without the lock the audio
    /// thread takes (LV2 lets a plugin save while it processes).
    handle: Handle,
    shared: Arc<Shared>,
    /// What the instance was made for.
    made_for: (f64, u32),
    /// The latency reported at the last activation.
    reported_latency: Option<u32>,
    /// Its user interface, while open, and the size last reported for it.
    editor: Option<(ui::Editor, Option<(u32, u32)>)>,
    /// The window the user interface is in, to open it again on a new instance.
    editor_parent: Option<raw_window_handle::RawWindowHandle>,
    /// The display scale the host gave for the user interface.
    editor_scale: f32,
    /// Its patch parameters.
    patch: Patch,
    /// How its state names files.
    paths: Arc<Paths>,
    /// What it logs.
    log: Arc<Log>,
    /// Requests for the next poll made outside it.
    pending: Vec<HostRequest>,
}

/// An instance's state: its control values by port symbol (ports come and go between
/// versions; symbols stay), and the properties its state interface stored.
#[derive(Serialize, Deserialize)]
struct SavedState {
    format: String,
    version: u32,
    controls: Vec<(String, f32)>,
    #[serde(default)]
    properties: Vec<Property>,
}

const STATE_FORMAT: &str = "nova-lv2-state";

impl Lv2Instance {
    /// Loads the plugin `uri` from the bundle at `bundle`.
    ///
    /// # Errors
    ///
    /// - [`HostError::UnknownPlugin`] when the bundle doesn't describe it.
    /// - [`HostError::CreateFailed`] when it needs a feature or port type this host
    ///   doesn't offer, its binary can't be loaded or has no descriptor for it, or it
    ///   makes no instance.
    pub fn load(bundle: &std::path::Path, uri: &str) -> Result<Self, HostError> {
        let plugin = world::bundle_plugins(bundle)
            .into_iter()
            .find(|plugin| plugin.uri == uri)
            .ok_or_else(|| HostError::UnknownPlugin(uri.to_owned()))?;
        loadable(&plugin).map_err(HostError::CreateFailed)?;
        // SAFETY: loading a plugin's library runs its initialisers, as any host does.
        let library = Arc::new(
            unsafe { Library::new(&plugin.binary) }
                .map_err(|error| HostError::CreateFailed(error.to_string()))?,
        );
        let descriptor = find_descriptor(&library, &plugin.uri)?;
        let values = (0..port_count(&plugin))
            .map(|index| {
                let port = plugin
                    .ports
                    .iter()
                    .find(|port| port.index as usize == index);
                AtomicU32::new(port.map_or(0.0, initial).to_bits())
            })
            .collect();
        let paths = Arc::new(Paths::new(paths::folder_for(&plugin.uri)));
        let log = Arc::new(Log::new());
        let core = make_core(
            &plugin,
            &library,
            descriptor,
            (FIRST_RATE, FIRST_BLOCK),
            (paths.clone(), log.clone()),
        )?;
        let handle = core.handle;
        let shared = Arc::new(Shared {
            core: Mutex::new(core),
            values,
            changes: SpscRing::new(CHANGES),
            running: AtomicBool::new(false),
            to_plugin: FrameRing::new(MESSAGES, MESSAGE_BYTES),
            from_plugin: FrameRing::new(MESSAGES, MESSAGE_BYTES),
            listening: AtomicBool::new(false),
        });
        let patch = Patch::new(&plugin);
        let mut instance = Self {
            patch,
            paths,
            log,
            plugin,
            library,
            descriptor,
            handle,
            shared,
            made_for: (FIRST_RATE, FIRST_BLOCK),
            reported_latency: None,
            editor: None,
            editor_parent: None,
            editor_scale: 1.0,
            pending: Vec::new(),
        };
        instance.write_controls();
        instance.listen();
        Ok(instance)
    }

    /// The plugin's URI.
    pub fn uri(&self) -> &str {
        &self.plugin.uri
    }

    /// The plugin's name.
    pub fn name(&self) -> &str {
        &self.plugin.name
    }

    /// The control input ports, as parameters (the port index is the ID).
    pub fn params(&self) -> Vec<ParamInfo> {
        self.plugin
            .ports
            .iter()
            .filter(|port| is_parameter(port))
            .map(|port| {
                let (min, max) = range(port);
                let mut flags = 0;
                if port.integer || port.toggled || port.enumeration {
                    flags |= STEPPED;
                }
                if port.enumeration {
                    flags |= ENUM;
                }
                if port.hidden {
                    flags |= HIDDEN;
                }
                ParamInfo {
                    id: port.index,
                    name: port.name.clone(),
                    module: String::new(),
                    min: f64::from(min),
                    max: f64::from(max),
                    default: f64::from(initial(port)),
                    flags,
                }
            })
            .chain(self.patch.infos())
            .collect()
    }

    /// A parameter's value (`None` for a port that isn't one).
    pub fn param_value(&self, id: u32) -> Option<f64> {
        if self.patch.has(id) {
            return self.patch.value(id);
        }
        self.parameter(id)?;
        self.shared.value(id).map(f64::from)
    }

    fn parameter(&self, id: u32) -> Option<&world::Port> {
        self.plugin
            .ports
            .iter()
            .find(|port| port.index == id && is_parameter(port))
    }

    /// Sets a parameter: at the running instance's next block, or at once while inactive.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] for a port that isn't a parameter or a value that
    /// isn't a number; [`HostError::Refused`] when a running instance's queue is full.
    pub fn set_param(&mut self, id: u32, value: f64) -> Result<(), HostError> {
        if !value.is_finite() {
            return Err(HostError::InvalidArgument(format!("{value} for port {id}")));
        }
        if self.patch.has(id) {
            let message = self
                .patch
                .set(id, value)
                .ok_or(HostError::Refused("a parameter the plugin only reports"))?;
            return self.send(message);
        }
        let port = self
            .parameter(id)
            .ok_or_else(|| HostError::InvalidArgument(format!("no parameter {id}")))?;
        let (min, max) = range(port);
        let value = (value as f32).clamp(min.min(max), max.max(min));
        if let Some(slot) = self.shared.values.get(id as usize) {
            slot.store(value.to_bits(), Ordering::Release);
        }
        if self.shared.running.load(Ordering::Acquire) {
            if !self.shared.changes.push((id, value)) {
                return Err(HostError::Refused("the parameter queue is full"));
            }
        } else if let Some(control) = self.shared.core().controls.get_mut(id as usize) {
            *control = value;
        }
        Ok(())
    }

    /// The control values by symbol and the properties the plugin's state interface stores.
    ///
    /// # Errors
    ///
    /// [`HostError::State`] if the state can't be written (not expected).
    pub fn save_state(&self) -> Result<Vec<u8>, HostError> {
        let controls = self
            .plugin
            .ports
            .iter()
            .filter(|port| is_parameter(port))
            .filter_map(|port| Some((port.symbol.clone(), self.shared.value(port.index)?)))
            .collect();
        serde_json::to_vec(&SavedState {
            format: STATE_FORMAT.into(),
            version: 1,
            controls,
            properties: state::save_properties(
                self.descriptor(),
                self.handle,
                &self.state_features(),
            ),
        })
        .map_err(|error| HostError::State(error.to_string()))
    }

    /// Restores [`save_state`](Self::save_state)'s bytes; controls the plugin no longer
    /// has are skipped.
    ///
    /// # Errors
    ///
    /// [`HostError::State`] for bytes that aren't an LV2 state of this host's.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), HostError> {
        let state: SavedState =
            serde_json::from_slice(bytes).map_err(|error| HostError::State(error.to_string()))?;
        if state.format != STATE_FORMAT || state.version != 1 {
            return Err(HostError::State("not an LV2 state of this host's".into()));
        }
        for (symbol, value) in state.controls {
            let port = self
                .plugin
                .ports
                .iter()
                .find(|port| port.symbol == symbol && is_parameter(port))
                .map(|port| port.index);
            if let Some(port) = port {
                self.set_param(port, f64::from(value))?;
            }
        }
        self.restore(&state.properties);
        self.ask_patch_values();
        Ok(())
    }

    fn descriptor(&self) -> &Descriptor {
        // SAFETY: static data of the library the instance keeps loaded.
        unsafe { &*self.descriptor }
    }

    /// The plugin's presets: its own bundle's, then those of preset bundles in the LV2
    /// folders.
    pub fn presets(&self) -> Vec<crate::plugin_presets::PluginPreset> {
        presets::find(
            &self.plugin.uri,
            &self.plugin.bundle,
            &super::lv2_search_paths(),
        )
        .iter()
        .map(presets::Lv2Preset::listed)
        .collect()
    }

    /// Loads the preset `uri` names: its port values by symbol, then the plugin's own
    /// state it carries.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] when no preset for this plugin has that URI; as
    /// [`set_param`](Self::set_param) for its values.
    pub fn load_preset(&mut self, uri: &str) -> Result<(), HostError> {
        let preset = presets::find(
            &self.plugin.uri,
            &self.plugin.bundle,
            &super::lv2_search_paths(),
        )
        .into_iter()
        .find(|preset| preset.uri == uri)
        .ok_or_else(|| HostError::InvalidArgument(format!("no preset {uri}")))?;
        for (symbol, value) in preset.values {
            let port = self
                .plugin
                .ports
                .iter()
                .find(|port| port.symbol == symbol && is_parameter(port))
                .map(|port| port.index);
            if let Some(port) = port {
                self.set_param(port, f64::from(value))?;
            }
        }
        self.restore(&preset.properties);
        self.ask_patch_values();
        Ok(())
    }

    /// Whether a node is running the instance.
    pub fn is_active(&self) -> bool {
        self.shared.running.load(Ordering::Acquire)
    }

    /// Activates the instance (made again, state carried, when the rate or the block size
    /// changed) and returns the node that runs it; dropping the node deactivates it.
    ///
    /// # Errors
    ///
    /// [`HostError::Active`] while a node runs it; [`HostError::InvalidArgument`] for a
    /// rate or block size out of range; [`HostError::CreateFailed`] when it can't be made
    /// again.
    pub fn activate(&mut self, sample_rate: f64, max_block: u32) -> Result<Lv2Node, HostError> {
        if self.is_active() {
            return Err(HostError::Active);
        }
        if !(1.0..=1_536_000.0).contains(&sample_rate) || !(1..=1 << 16).contains(&max_block) {
            return Err(HostError::InvalidArgument(format!(
                "{sample_rate} Hz, {max_block} frames"
            )));
        }
        if self.made_for != (sample_rate, max_block) {
            // The new instance starts from the old one's state, properties included. Its
            // user interface holds the old instance: it closes first and opens again on
            // the new one.
            let carried = self.save_state()?;
            let parent = self.editor.take().and(self.editor_parent);
            self.listen();
            let core = make_core(
                &self.plugin,
                &self.library,
                self.descriptor,
                (sample_rate, max_block),
                (self.paths.clone(), self.log.clone()),
            )?;
            self.handle = core.handle;
            *self.shared.core() = core;
            self.made_for = (sample_rate, max_block);
            self.write_controls();
            self.load_state(&carried)?;
            if let Some(parent) = parent
                && let Err(error) = self.open_editor(parent)
            {
                log::warn!(target: "nova_plugin_host::lv2", "the UI didn't open again: {error}");
                self.pending
                    .push(HostRequest::GuiClosed { destroyed: true });
            }
        }
        self.shared.core().activate();
        while self.shared.changes.pop().is_some() {}
        self.shared.running.store(true, Ordering::Release);
        self.reported_latency = Some(self.latency());
        self.ask_patch_values();
        Ok(Lv2Node::new(self.shared.clone(), &self.plugin, max_block))
    }

    /// The latency its latency port reports (0 without one).
    pub fn latency(&self) -> u32 {
        self.plugin
            .designated(lv2::LATENCY, Direction::Output)
            .and_then(|port| self.shared.value(port.index))
            .map_or(0, |latency| latency.max(0.0) as u32)
    }

    /// What the plugin asks for: a restart when its latency changed since activation, and
    /// what its user interface did (set parameters, resized, closed), after running its
    /// idle function.
    pub fn poll(&mut self) -> Vec<HostRequest> {
        let mut requests = std::mem::take(&mut self.pending);
        let latency = self.latency();
        if let Some(reported) = self.reported_latency
            && self.is_active()
            && reported != latency
        {
            self.reported_latency = Some(latency);
            requests.push(HostRequest::LatencyChanged);
        }
        self.read_messages(&mut requests);
        self.poll_editor(&mut requests);
        self.log.flush(&self.plugin.name);
        requests
    }

    /// Gives the plugin's state interface its properties back.
    fn restore(&self, properties: &[Property]) {
        if properties.is_empty() {
            return;
        }
        // Held while the plugin restores: its block meanwhile is silent, and its work
        // waits.
        let core = self.shared.core();
        let _paused = core.worker.pause();
        core.worker.clear();
        state::restore_properties(
            core.descriptor(),
            core.handle,
            properties,
            &self.state_features(),
        );
    }

    /// The features saving and restoring state are given (null-terminated).
    fn state_features(&self) -> Vec<*const Feature> {
        self.paths
            .features()
            .chain([self.log.feature(), std::ptr::null()])
            .collect()
    }

    /// Queues an atom for the plugin's next block.
    fn send(&self, (port, kind, body): patch::Message) -> Result<(), HostError> {
        if self.shared.to_plugin.push((port, kind), &body) {
            Ok(())
        } else {
            Err(HostError::Refused("the plugin's message queue is full"))
        }
    }

    /// Asks the plugin for its patch parameters' values, which it reports when it runs.
    fn ask_patch_values(&self) {
        if let Some(get) = self.patch.get_all() {
            // A full queue has asked already.
            let _ = self.send(get);
        }
    }

    /// Has the node queue what the plugin sends while the host reads it.
    fn listen(&self) {
        let listening = self.editor.is_some() || !self.patch.is_empty();
        self.shared.listening.store(listening, Ordering::Release);
    }

    /// What the plugin sent since the last poll (at most what the queue holds): values of
    /// patch parameters, as changes, and whatever its editor is to be sent.
    fn read_messages(&mut self, requests: &mut Vec<HostRequest>) {
        let mut body = Vec::with_capacity(MESSAGE_BYTES);
        for _ in 0..MESSAGES {
            body.clear();
            let Some(frame) = self.shared.from_plugin.pop_into(&mut body) else {
                break;
            };
            if !frame.copied {
                continue;
            }
            let (port, kind) = frame.header;
            for (id, value) in self.patch.heard(port, kind, &body) {
                requests.push(HostRequest::ParamChanged { id, value });
            }
            if let Some((editor, _)) = &mut self.editor {
                editor.deliver(port, kind, &body);
            }
        }
    }

    fn values(&self) -> Vec<f32> {
        self.shared
            .values
            .iter()
            .map(|value| f32::from_bits(value.load(Ordering::Acquire)))
            .collect()
    }

    fn poll_editor(&mut self, requests: &mut Vec<HostRequest>) {
        let values = self.values();
        let Some((editor, reported)) = &mut self.editor else {
            return;
        };
        editor.send(&values);
        let out = editor.idle();
        let size = editor.size();
        if size != *reported
            && let Some((width, height)) = size
        {
            *reported = size;
            requests.push(HostRequest::GuiResize { width, height });
        }
        for (port, value) in out.writes {
            if self.parameter(port).is_some() && self.set_param(port, f64::from(value)).is_ok() {
                requests.push(HostRequest::ParamChanged {
                    id: port,
                    value: f64::from(value),
                });
            }
        }
        for (port, begin) in out.gestures {
            if self.parameter(port).is_some() {
                requests.push(HostRequest::ParamGesture { id: port, begin });
            }
        }
        for (port, kind, body) in out.messages {
            // Only to the plugin's atom inputs; what the queue can't take is dropped.
            if self.is_atom_input(port) {
                self.shared.to_plugin.push((port, kind), &body);
            }
        }
        if out.closed {
            self.close_editor();
            requests.push(HostRequest::GuiClosed { destroyed: true });
        }
    }

    fn is_atom_input(&self, port: u32) -> bool {
        self.plugin.ports.iter().any(|found| {
            found.index == port
                && found.direction == Direction::Input
                && matches!(found.kind, PortKind::Atom { .. })
        })
    }

    /// Whether the plugin has a user interface this host can show, in this process or
    /// out of it.
    pub fn has_gui(&self) -> bool {
        ui::any(&self.plugin)
    }

    /// Whether its user interface opens in a window of its own rather than the host's.
    pub fn editor_has_own_window(&self) -> bool {
        self.editor.as_ref().map_or_else(
            || ui::has_own_window(&self.plugin),
            |(editor, _)| editor.has_own_window(),
        )
    }

    /// The display scale for the user interface, which it is given when it opens.
    pub fn set_editor_scale(&mut self, scale: f64) -> bool {
        if !(scale.is_finite() && scale > 0.0) {
            return false;
        }
        self.editor_scale = scale as f32;
        true
    }

    /// Opens the user interface in `parent`; returns its size (the one it asked for, else
    /// a default). One already open is closed first.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] without one; as the UI's own opening otherwise.
    pub fn open_editor(
        &mut self,
        parent: raw_window_handle::RawWindowHandle,
    ) -> Result<(u32, u32), HostError> {
        /// What a UI that doesn't say gets.
        const DEFAULT: (u32, u32) = (400, 300);
        self.close_editor();
        let mut editor = ui::Editor::open(
            &self.plugin,
            ui::Opening {
                parent,
                instance: self.handle,
                // SAFETY: static data of the plugin's library, which the instance keeps.
                plugin_data: unsafe { (*self.descriptor).extension_data },
                scale: self.editor_scale,
                sample_rate: self.made_for.0 as f32,
                title: &self.plugin.name,
                log: self.log.feature(),
            },
        )?;
        // It shows the values as they are from the start, and hears what the plugin sends
        // from now on (what it sent before is read first).
        editor.send(&self.values());
        let mut earlier = Vec::new();
        self.read_messages(&mut earlier);
        self.pending.extend(earlier);
        let size = editor.size();
        self.editor = Some((editor, size));
        self.editor_parent = Some(parent);
        self.listen();
        Ok(size.unwrap_or(DEFAULT))
    }

    /// The open UI's size, as it asked for last.
    pub fn editor_size(&self) -> Option<(u32, u32)> {
        self.editor.as_ref().and_then(|(editor, _)| editor.size())
    }

    /// Gives the open UI a size.
    ///
    /// # Errors
    ///
    /// [`HostError::Refused`] when it doesn't take one; [`HostError::InvalidArgument`]
    /// when none is open.
    pub fn set_editor_size(&mut self, width: u32, height: u32) -> Result<(), HostError> {
        let (editor, reported) = self
            .editor
            .as_mut()
            .ok_or_else(|| HostError::InvalidArgument("no LV2 UI is open".into()))?;
        if editor.set_size(width, height) {
            *reported = Some((width, height));
            Ok(())
        } else {
            Err(HostError::Refused("ui:resize"))
        }
    }

    /// Closes the UI, if open.
    pub fn close_editor(&mut self) {
        self.editor = None;
        self.editor_parent = None;
        self.listen();
    }

    /// The audio ports as buses: the main ones (every port not marked a sidechain), then
    /// the sidechains.
    pub fn port_shapes(&self) -> PortShapes {
        let buses = |direction| {
            let count = |sidechain: bool| {
                self.plugin
                    .ports
                    .iter()
                    .filter(|port| {
                        port.kind == PortKind::Audio
                            && port.direction == direction
                            && port.sidechain == sidechain
                    })
                    .count() as u32
            };
            [count(false), count(true)]
                .into_iter()
                .filter(|channels| *channels > 0)
                .map(PortShape::of_channels)
                .collect()
        };
        PortShapes {
            inputs: buses(Direction::Input),
            outputs: buses(Direction::Output),
        }
    }

    /// Tells a plugin with a free-wheeling port whether the host renders offline.
    ///
    /// # Errors
    ///
    /// As [`set_param`](Self::set_param).
    pub fn set_offline(&mut self, offline: bool) -> Result<(), HostError> {
        let Some(port) = self.plugin.designated(FREE_WHEELING, Direction::Input) else {
            return Ok(());
        };
        let index = port.index;
        if let Some(slot) = self.shared.values.get(index as usize) {
            slot.store(f32::from(u8::from(offline)).to_bits(), Ordering::Release);
        }
        if self.shared.running.load(Ordering::Acquire) {
            self.shared
                .changes
                .push((index, f32::from(u8::from(offline))));
        } else if let Some(control) = self.shared.core().controls.get_mut(index as usize) {
            *control = f32::from(u8::from(offline));
        }
        Ok(())
    }

    /// Copies the values into the (inactive) instance's control buffers.
    fn write_controls(&mut self) {
        let mut core = self.shared.core();
        for (control, value) in core.controls.iter_mut().zip(self.shared.values.iter()) {
            *control = f32::from_bits(value.load(Ordering::Acquire));
        }
    }
}

// SAFETY: the descriptor is static data of the loaded library, which the instance keeps;
// the editor's parent is only handed back to the UI on the thread that opened it.
unsafe impl Send for Lv2Instance {}

impl Drop for Lv2Instance {
    /// The user interface holds the instance: it goes first.
    fn drop(&mut self) {
        self.close_editor();
    }
}

impl std::fmt::Debug for Lv2Instance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lv2Instance")
            .field("uri", &self.plugin.uri)
            .field("made_for", &self.made_for)
            .field("active", &self.is_active())
            .finish_non_exhaustive()
    }
}

/// Why a plugin can't be hosted: a feature it requires or a port type this host lacks.
pub(crate) fn loadable(plugin: &Plugin) -> Result<(), String> {
    if let Some(feature) = plugin
        .required_features
        .iter()
        .find(|feature| !supported(feature))
    {
        return Err(format!("{} requires {feature}", plugin.name));
    }
    if let Some(port) = plugin
        .ports
        .iter()
        .find(|port| port.kind == PortKind::Unknown && !port.optional)
    {
        return Err(format!(
            "{} has a port of a type this host doesn't know ({})",
            plugin.name, port.symbol
        ));
    }
    Ok(())
}

fn find_descriptor(library: &Library, uri: &str) -> Result<*const Descriptor, HostError> {
    // SAFETY: LV2's entry point, with its declared signature.
    let function = unsafe { library.get::<DescriptorFunction>(DESCRIPTOR_SYMBOL) }
        .map_err(|error| HostError::CreateFailed(format!("no lv2_descriptor: {error}")))?;
    for index in 0..4096 {
        // SAFETY: the plugin's own function; null ends the list.
        let descriptor = unsafe { function(index) };
        if descriptor.is_null() {
            break;
        }
        // SAFETY: a descriptor the plugin returned, with a NUL-terminated URI (or none).
        let found = unsafe { (*descriptor).uri };
        // SAFETY: as above.
        if !found.is_null() && unsafe { CStr::from_ptr(found) }.to_bytes() == uri.as_bytes() {
            return Ok(descriptor);
        }
    }
    Err(HostError::CreateFailed(format!("the library has no {uri}")))
}

/// Makes an instance at `sample_rate` with its non-audio ports connected.
fn make_core(
    plugin: &Plugin,
    library: &Arc<Library>,
    descriptor: *const Descriptor,
    (sample_rate, max_block): (f64, u32),
    services: (Arc<Paths>, Arc<Log>),
) -> Result<Core, HostError> {
    let mut worker = Worker::new();
    let features = Features::new(sample_rate, max_block, worker.schedule(), services);
    let bundle = world::bundle_path(&plugin.bundle)
        .ok_or_else(|| HostError::CreateFailed("the bundle's path isn't text".into()))?;
    let bundle = CString::new(bundle)
        .map_err(|_| HostError::CreateFailed("the bundle's path has a NUL".into()))?;
    // SAFETY: the plugin's descriptor; the path and the features outlive the call (the
    // features as long as the instance, in its core).
    let handle = unsafe {
        let instantiate = (*descriptor)
            .instantiate
            .ok_or_else(|| HostError::CreateFailed("no instantiate".into()))?;
        instantiate(descriptor, sample_rate, bundle.as_ptr(), features.as_ptr())
    };
    if handle.is_null() {
        return Err(HostError::CreateFailed(format!(
            "{} made no instance",
            plugin.name
        )));
    }
    // SAFETY: the plugin's descriptor, static data of its library.
    worker.start(unsafe { &*descriptor }, handle);
    let count = port_count(plugin);
    let mut core = Core {
        descriptor,
        handle,
        controls: vec![0.0; count].into_boxed_slice(),
        sequences: (0..count).map(|_| None).collect(),
        cv: (0..count).map(|_| None).collect(),
        active: false,
        worker,
        _features: features,
        _library: library.clone(),
    };
    for port in &plugin.ports {
        let index = port.index as usize;
        match port.kind {
            PortKind::Control => {
                core.controls[index] = initial(port);
                let data = (&mut core.controls[index] as *mut f32).cast();
                core.connect(port.index, data);
            }
            PortKind::Atom { .. } => {
                let mut sequence = Sequence::new(SEQUENCE_BYTES);
                let data = sequence.as_mut_ptr();
                core.sequences[index] = Some(sequence);
                core.connect(port.index, data);
            }
            PortKind::Cv => {
                let mut buffer = vec![0.0; max_block as usize];
                let data = buffer.as_mut_ptr().cast();
                core.cv[index] = Some(buffer);
                core.connect(port.index, data);
            }
            // Connected block by block; an optional unknown one is left unconnected.
            PortKind::Audio | PortKind::Unknown => {}
        }
    }
    Ok(core)
}

/// One past the highest port index.
fn port_count(plugin: &Plugin) -> usize {
    plugin
        .ports
        .iter()
        .map(|port| port.index as usize + 1)
        .max()
        .unwrap_or(0)
}

fn is_parameter(port: &world::Port) -> bool {
    port.kind == PortKind::Control && port.direction == Direction::Input
}

fn range(port: &world::Port) -> (f32, f32) {
    if port.toggled {
        return (0.0, 1.0);
    }
    let min = port.minimum.unwrap_or(0.0);
    let max = port.maximum.unwrap_or(1.0).max(min);
    (min, max)
}

/// A port's value before anything sets it: its default, else its minimum, else 0.
fn initial(port: &world::Port) -> f32 {
    port.default.or(port.minimum).unwrap_or(0.0)
}
