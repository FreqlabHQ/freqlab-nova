//! An LV2 plugin instance, main-thread half: loading, parameters (its control input
//! ports), state and activation.
//!
//! LV2 takes the sample rate when an instance is made, so the host makes one at load to
//! read and set parameters, and makes it again with the state carried over when the host
//! activates it at another rate or block size.

use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use libloading::Library;
use nova_sync::{FrameRing, SpscRing};
use serde::{Deserialize, Serialize};

use super::atom::Sequence;
use super::features::{Features, supported};
use super::ffi::{DESCRIPTOR_SYMBOL, Descriptor, DescriptorFunction, Feature, Handle};
use super::logging::Log;
use super::node::Lv2Node;
use super::patch::{self, Patch};
use super::paths::{self, Paths};
use super::state::{self, Property};
use super::ui;
use super::uris::lv2;
use super::worker::Worker;
use super::world::{self, Direction, Plugin, PortKind};
use super::{preset_save, presets};
use crate::error::HostError;
use crate::extensions::PortShapes;
use crate::fault::{DEFAULT_STALL_TIMEOUT, FaultState};
use crate::host::HostRequest;

mod editor;
mod params;

/// The rate and block size an instance is made with before the host activates it.
const FIRST_RATE: f64 = 48_000.0;
const FIRST_BLOCK: u32 = 1024;
/// Parameter changes in flight to a running instance; more wait for the next block.
const CHANGES: usize = 1024;
/// Atom messages in flight between the plugin and its editor, each way, and their bytes.
pub(crate) const MESSAGES: usize = 256;
pub(crate) const MESSAGE_BYTES: usize = 256 * 1024;
/// `lv2:freeWheeling`: an input port set to 1 while the host renders offline.
const FREE_WHEELING: &str = lv2::FREE_WHEELING;

/// An instance and the buffers its control and atom ports are connected to, shared by the
/// main thread (making, activating, ending it) and the audio thread (running it).
pub(crate) struct Core {
    pub(crate) descriptor: *const Descriptor,
    pub(crate) handle: Handle,
    /// Every port's value by port index (control ports only are connected to theirs).
    pub(crate) controls: Box<[f32]>,
    /// Atom ports' sequences, by port index.
    pub(crate) sequences: Vec<Option<Sequence>>,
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
        // Work queued while active still runs, and its answers come at the next block:
        // a plugin may wait on them, or free what they carry.
        let _paused = self.worker.pause();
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
    /// More changes came than `changes` held: the node takes every value from `values`.
    pub(crate) resync: AtomicBool,
    /// Patch parameters automation set, and their values, for the main thread.
    pub(crate) automated: SpscRing<(u32, f64)>,
    /// More came than `automated` held: the main thread asks the plugin for every value.
    pub(crate) automated_missed: AtomicBool,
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
    /// The plugin sent `state:StateChanged` since the last poll.
    pub(crate) state_changed: AtomicBool,
    /// What the node caught the plugin doing wrong.
    pub(crate) faults: FaultState,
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
    /// Whether the user interface is given the plugin instance.
    editor_instance_access: bool,
    /// Its patch parameters.
    patch: Patch,
    /// How its state names files.
    paths: Arc<Paths>,
    /// What it logs.
    log: Arc<Log>,
    /// Requests for the next poll made outside it.
    pending: Vec<HostRequest>,
    /// The presets as last listed, for loading one without reading every preset bundle
    /// again.
    presets: RefCell<Vec<presets::Lv2Preset>>,
    /// Where presets the user saves go.
    preset_folder: Option<std::path::PathBuf>,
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
        let plugin = world::bundle_plugin(bundle, uri)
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
                AtomicU32::new(port.map_or(0.0, |port| initial(port, FIRST_RATE)).to_bits())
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
            resync: AtomicBool::new(false),
            automated: SpscRing::new(CHANGES),
            automated_missed: AtomicBool::new(false),
            running: AtomicBool::new(false),
            to_plugin: FrameRing::new(MESSAGES, MESSAGE_BYTES),
            from_plugin: FrameRing::new(MESSAGES, MESSAGE_BYTES),
            listening: AtomicBool::new(false),
            state_changed: AtomicBool::new(false),
            faults: FaultState::new(),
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
            editor_instance_access: true,
            pending: Vec::new(),
            presets: RefCell::default(),
            preset_folder: preset_save::user_folder(),
        };
        instance.write_controls();
        instance.listen();
        Ok(instance)
    }

    /// The plugin as its bundle describes it.
    pub(crate) fn plugin(&self) -> &Plugin {
        &self.plugin
    }

    /// The plugin's URI.
    pub fn uri(&self) -> &str {
        &self.plugin.uri
    }

    /// The plugin's name.
    pub fn name(&self) -> &str {
        &self.plugin.name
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
        let found = self.find_presets();
        let listed = found.iter().map(presets::Lv2Preset::listed).collect();
        *self.presets.borrow_mut() = found;
        listed
    }

    fn find_presets(&self) -> Vec<presets::Lv2Preset> {
        let mut folders = super::lv2_search_paths();
        if let Some(folder) = &self.preset_folder
            && !folders.contains(folder)
        {
            folders.push(folder.clone());
        }
        presets::find(&self.plugin.uri, &self.plugin.bundle, &folders)
    }

    /// Where presets the user saves go: the user's LV2 folder (`~/.lv2`, `%APPDATA%\LV2`
    /// on Windows) unless set; `None` without a home folder.
    pub fn preset_folder(&self) -> Option<&std::path::Path> {
        self.preset_folder.as_deref()
    }

    /// Saves presets in `folder` from now on (and lists those in it).
    pub fn set_preset_folder(&mut self, folder: std::path::PathBuf) {
        self.preset_folder = Some(folder);
    }

    /// Saves the control values and the plugin's state as a preset named `name`, in a
    /// preset bundle of its own in [`preset_folder`](Self::preset_folder) (replacing one of
    /// this plugin's of that name), as other LV2 hosts save them.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] without a folder; [`HostError::InvalidArgument`] for a
    /// name with nothing to name a file by; [`HostError::State`] when it can't be written.
    pub fn save_preset(&mut self, name: &str) -> Result<crate::PluginPreset, HostError> {
        let folder = self.preset_folder.clone().ok_or(HostError::Unsupported(
            "saving presets without a home folder",
        ))?;
        let values: Vec<(String, f32)> = self
            .plugin
            .ports
            .iter()
            .filter(|port| is_parameter(port))
            .filter_map(|port| Some((port.symbol.clone(), self.shared.value(port.index)?)))
            .collect();
        let properties =
            state::save_properties(self.descriptor(), self.handle, &self.state_features());
        let uri = preset_save::write(
            &folder,
            &preset_save::Saved {
                plugin_uri: &self.plugin.uri,
                plugin_name: &self.plugin.name,
                name: name.trim(),
                values: &values,
                properties: &properties,
            },
        )?;
        let listed = self.presets();
        listed
            .into_iter()
            .find(|preset| preset.preset == crate::PresetRef::Lv2 { uri: uri.clone() })
            .ok_or_else(|| HostError::State(format!("the saved preset isn't found at {uri}")))
    }

    /// Deletes a preset [`save_preset`](Self::save_preset) made: its bundle, directly in
    /// [`preset_folder`](Self::preset_folder), when that holds the preset and nothing else.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] for another preset (the plugin's own, another plugin's,
    /// or one in a bundle of more); [`HostError::State`] when it can't be removed.
    pub fn delete_preset(&mut self, uri: &str) -> Result<(), HostError> {
        let folder = self.preset_folder.as_deref().ok_or(HostError::Unsupported(
            "deleting presets without a home folder",
        ))?;
        preset_save::delete(folder, &self.plugin.uri, uri)?;
        self.presets.borrow_mut().retain(|preset| preset.uri != uri);
        Ok(())
    }

    /// Loads the preset `uri` names: its port values by symbol, then the plugin's own
    /// state it carries.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] when no preset for this plugin has that URI; as
    /// [`set_param`](Self::set_param) for its values.
    pub fn load_preset(&mut self, uri: &str) -> Result<(), HostError> {
        let listed = self
            .presets
            .borrow()
            .iter()
            .find(|preset| preset.uri == uri)
            .cloned();
        // One not listed yet (or since) is looked for.
        let preset = listed
            .or_else(|| {
                self.find_presets()
                    .into_iter()
                    .find(|preset| preset.uri == uri)
            })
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
            if self.made_for.0 != sample_rate
                && self
                    .plugin
                    .ports
                    .iter()
                    .any(|port| is_parameter(port) && port.rate_relative)
            {
                self.pending.push(HostRequest::ParamsRescan(
                    clap_sys::ext::params::CLAP_PARAM_RESCAN_INFO,
                ));
            }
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
        // Changes queued for a node that went before its next block: the values have them.
        while self.shared.changes.pop().is_some() {}
        self.shared.resync.store(false, Ordering::Release);
        // A plugin that wrote past a buffer is called again once activated again.
        self.shared.faults.reset_overrun();
        self.write_controls();
        self.shared.running.store(true, Ordering::Release);
        self.reported_latency = Some(self.latency());
        self.ask_patch_values();
        Ok(Lv2Node::new(
            self.shared.clone(),
            &self.plugin,
            (sample_rate, max_block),
            self.patch.automation(),
        ))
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
        while let Some((id, value)) = self.shared.automated.pop() {
            self.patch.automated(id, value);
        }
        if self.shared.automated_missed.swap(false, Ordering::AcqRel) {
            self.ask_patch_values();
        }
        self.read_messages(&mut requests);
        self.poll_editor(&mut requests);
        if self.shared.state_changed.swap(false, Ordering::AcqRel) {
            requests.push(HostRequest::StateDirty);
        }
        self.shared
            .faults
            .report(&self.plugin.name, DEFAULT_STALL_TIMEOUT, &mut requests);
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

    /// The audio and CV ports as buses: the main audio ones (every port not marked a
    /// sidechain), the sidechains, then the CV ports (a bare channel count each side).
    pub fn port_shapes(&self) -> PortShapes {
        let shapes = |direction| {
            self.plugin
                .buses(direction)
                .iter()
                .map(world::Bus::shape)
                .collect()
        };
        PortShapes {
            inputs: shapes(Direction::Input),
            outputs: shapes(Direction::Output),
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
        self.apply(index, f32::from(u8::from(offline)));
        Ok(())
    }

    /// Gives the plugin a control input's value (already in `values`): queued for a
    /// running instance's next block, which takes every value when the queue is full;
    /// written straight in otherwise.
    fn apply(&self, port: u32, value: f32) {
        if self.shared.running.load(Ordering::Acquire) {
            if !self.shared.changes.push((port, value)) {
                self.shared.resync.store(true, Ordering::Release);
            }
        } else if let Some(control) = self.shared.core().controls.get_mut(port as usize) {
            *control = value;
        }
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
    // Each port is connected by its index: one the description leaves out (or gives a
    // place another has) would be left unconnected, which no plugin may be run with.
    if plugin.ports.len() != plugin.ports_listed
        || plugin
            .ports
            .iter()
            .enumerate()
            .any(|(at, port)| port.index as usize != at)
    {
        return Err(format!(
            "{} describes its ports incompletely (each needs a direction, a symbol and \
             its own index)",
            plugin.name
        ));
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

/// Makes an instance at `sample_rate` with its control and atom ports connected.
fn make_core(
    plugin: &Plugin,
    library: &Arc<Library>,
    descriptor: *const Descriptor,
    (sample_rate, max_block): (f64, u32),
    services: (Arc<Paths>, Arc<Log>),
) -> Result<Core, HostError> {
    let mut worker = Worker::new();
    let sequence_bytes = plugin.sequence_bytes();
    let features = Features::new(
        sample_rate,
        max_block,
        sequence_bytes,
        worker.schedule(),
        services,
    );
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
        active: false,
        worker,
        _features: features,
        _library: library.clone(),
    };
    for port in &plugin.ports {
        let index = port.index as usize;
        match port.kind {
            PortKind::Control => {
                core.controls[index] = initial(port, sample_rate);
                let data = (&mut core.controls[index] as *mut f32).cast();
                core.connect(port.index, data);
            }
            PortKind::Atom { .. } => {
                let mut sequence = Sequence::new(sequence_bytes);
                let data = sequence.as_mut_ptr();
                core.sequences[index] = Some(sequence);
                core.connect(port.index, data);
            }
            // An optional port of a type this host doesn't know is connected to nothing.
            PortKind::Unknown => core.connect(port.index, std::ptr::null_mut()),
            // Connected block by block.
            PortKind::Audio | PortKind::Cv => {}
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

pub(super) fn is_parameter(port: &world::Port) -> bool {
    port.kind == PortKind::Control && port.direction == Direction::Input
}

/// Whether a port takes whole values only.
pub(super) fn stepped(port: &world::Port) -> bool {
    port.integer || port.toggled || port.enumeration
}

/// A port's lowest and highest value at `sample_rate`.
pub(super) fn range(port: &world::Port, sample_rate: f64) -> (f32, f32) {
    if port.toggled {
        return (0.0, 1.0);
    }
    let min = scaled(port, port.minimum.unwrap_or(0.0), sample_rate);
    let max = scaled(port, port.maximum.unwrap_or(1.0), sample_rate);
    (min.min(max), max.max(min))
}

/// A port's value before anything sets it, at `sample_rate`: its default, else its
/// minimum, else 0.
fn initial(port: &world::Port, sample_rate: f64) -> f32 {
    port.default
        .or(port.minimum)
        .map_or(0.0, |value| scaled(port, value, sample_rate))
}

/// A value from the port's description: a fraction of the sample rate for a port whose
/// range is given so (`lv2:sampleRate`).
fn scaled(port: &world::Port, value: f32, sample_rate: f64) -> f32 {
    if port.rate_relative {
        (f64::from(value) * sample_rate) as f32
    } else {
        value
    }
}
