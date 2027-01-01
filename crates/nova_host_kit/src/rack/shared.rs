//! The rack's state shared by its extensions and processor, and its main-thread side:
//! the slot, the plugin sources, the macro bank and the editor.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nova_graph::GraphProcessor;
use nova_plugin_api::{
    HostGui, HostLifecycle, HostParams, HostState, ParamRescanFlags, PluginInstanceContext,
};
use nova_plugin_host::{HostInfo, Tail};

use super::RackSpec;
use super::layout::RackLayout;
use crate::binding::{Binding, SlotState};
use crate::catalog::{Catalog, CatalogConfig};
use crate::changes::ChangeSummary;
use crate::copies::ProcessFolder;
use crate::hooks::{LoadGate, OutputPolicy};
use crate::lock::lock;
use crate::macros::{MacroBank, MacroMapping, MappingMemory, is_mappable};
use crate::main_cell::MainCell;
use crate::plugin::{Isolation, LoadOptions};
use crate::rematch::{MappingHint, ParamShape};
use crate::slot::{Slot, SlotConfig, SlotEvent, StartState};
use crate::snapshot::{HostSettings, HostSnapshot, PluginIdentity};
use crate::source::{PluginSource, Resolved, ScannedSource, WatchedBundleSource};
use crate::trust::LocalTrust;

mod follow;
mod macro_cell;
mod macro_sync;
mod session;
#[cfg(test)]
mod tests;
mod watch;

pub(crate) use macro_cell::MacroCell;

/// What a product adds to its rack (see [`RackSpec::setup`]).
pub struct RackSetup {
    /// Sources besides the installed plugins (a development build is added by the rack
    /// itself when the user watches one).
    pub sources: Vec<Box<dyn PluginSource>>,
    /// Checked before every load, reload and swap.
    pub gate: Option<Arc<dyn LoadGate>>,
    /// Makes a node for the hosted plugin's output.
    pub policy: Option<Arc<dyn OutputPolicy>>,
    /// Shown in the rack's strip (a product name, "Trial").
    pub badge: Option<String>,
}

impl std::fmt::Debug for RackSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sources: Vec<&str> = self.sources.iter().map(|source| source.name()).collect();
        f.debug_struct("RackSetup")
            .field("sources", &sources)
            .field("gate", &self.gate.is_some())
            .field("policy", &self.policy.is_some())
            .field("badge", &self.badge)
            .finish()
    }
}

/// Everything the rack's extensions and processor share. The slot and everything that
/// touches the hosted plugin is in `main`, on the main thread only.
pub(crate) struct Shared {
    pub(crate) spec: &'static RackSpec,
    pub(crate) main: MainCell<RefCell<Main>>,
    pub(crate) host_lifecycle: Arc<dyn HostLifecycle>,
    pub(crate) host_state: Arc<dyn HostState>,
    pub(crate) host_params: Arc<dyn HostParams>,
    pub(crate) host_gui: Arc<dyn HostGui>,
    pub(crate) bypass: AtomicBool,
    /// The host renders offline: the slot is told at each activation, and at once when
    /// the mode changes on the main thread.
    pub(crate) offline: AtomicBool,
    pub(crate) latency: AtomicU32,
    pub(crate) tail: AtomicU32,
    pub(crate) tail_dirty: AtomicBool,
    pub(crate) macros: Vec<MacroCell>,
    /// Macro names for `params.get_info`, which may come from any thread.
    pub(crate) names: Mutex<Vec<String>>,
    /// The last state saved on the main thread, for a save asked from another thread.
    saved: Mutex<Vec<u8>>,
    restores: Mutex<Restores>,
    callback_pending: AtomicBool,
    /// The host deactivated the rack, or closed its editor, while the main side couldn't
    /// be reached ([`Refused`]): done at the next main-thread callback.
    deactivate_pending: AtomicBool,
    close_editor_pending: AtomicBool,
    pub(crate) active: AtomicBool,
    /// The host's transport is playing (as of the last block).
    pub(crate) playing: AtomicBool,
    /// The editor's size for queries off the main thread, `width << 32 | height`.
    pub(crate) gui_size: AtomicU64,
    /// The layout the host chose for each bus: the declared one until it asks.
    pub(crate) layout: Mutex<RackLayout>,
    /// How many buses each side has (inputs, outputs), whatever their layouts.
    bus_counts: [u32; 2],
    /// Which buses the host has on (inputs, outputs), a bit per bus: all of them until it
    /// switches one off.
    pub(crate) bus_active: [AtomicU64; 2],
    /// Notes or MIDI went in or out since the editor last asked (its note light).
    pub(crate) note_activity: AtomicBool,
}

/// Why the main-thread side couldn't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The call came on another thread.
    OffMainThread,
    /// The main side is in use further up this thread's stack: a host calling back into
    /// the rack from inside a call the rack made.
    Busy,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OffMainThread => "the rack does this on the main thread only",
            Self::Busy => "the rack is in the middle of another call",
        })
    }
}

/// Restores, counted, and the one loaded off the main thread that waits for it.
///
/// A restore off the main thread sets the parameters' values (bypass and macros) at once
/// and leaves the rest to the next main-thread callback, so the main thread may still be
/// applying an earlier state while a newer one sets them. The main thread writes those
/// values only under this lock and only while no restore has come since the state it is
/// applying ([`Shared::publish_values`]): a host reading them back after its restore sees
/// its own, never an older state's.
#[derive(Default)]
struct Restores {
    generation: u64,
    pending: Option<Vec<u8>>,
}

impl Shared {
    /// On the main thread (CLAP's `plugin.init`).
    pub(crate) fn new(
        spec: &'static RackSpec,
        host: HostInfo,
        context: &PluginInstanceContext,
    ) -> Self {
        let data = std::env::var_os(DATA_ENV)
            .map(PathBuf::from)
            .or_else(|| crate::helper::data_dir(spec.product));
        Self::with_data(spec, host, context, data)
    }

    /// As [`new`](Self::new), keeping the rack's files in `data`.
    pub(crate) fn with_data(
        spec: &'static RackSpec,
        host: HostInfo,
        context: &PluginInstanceContext,
        data: Option<PathBuf>,
    ) -> Self {
        let macros = spec.macro_ids.iter().map(|_| MacroCell::new()).collect();
        let layout = RackLayout::declared(spec.kind, &spec.audio);
        let bus_counts = [layout.inputs.len() as u32, layout.outputs.len() as u32];
        let names = (1..=spec.macro_ids.len())
            .map(|n| format!("Macro {n}"))
            .collect();
        Self {
            spec,
            main: MainCell::new(RefCell::new(Main::new(spec, host, data))),
            host_lifecycle: context.host_lifecycle.clone(),
            host_state: context.host_state.clone(),
            host_params: context.host_params.clone(),
            host_gui: context.host_gui.clone(),
            bypass: AtomicBool::new(false),
            offline: AtomicBool::new(false),
            latency: AtomicU32::new(0),
            tail: AtomicU32::new(0),
            tail_dirty: AtomicBool::new(false),
            macros,
            names: Mutex::new(names),
            saved: Mutex::new(HostSnapshot::default().encode()),
            restores: Mutex::new(Restores::default()),
            callback_pending: AtomicBool::new(false),
            deactivate_pending: AtomicBool::new(false),
            close_editor_pending: AtomicBool::new(false),
            active: AtomicBool::new(false),
            playing: AtomicBool::new(false),
            gui_size: AtomicU64::new(0),
            layout: Mutex::new(layout),
            bus_counts,
            bus_active: [AtomicU64::new(u64::MAX), AtomicU64::new(u64::MAX)],
            note_activity: AtomicBool::new(false),
        }
    }

    /// The layout the host chose for each bus.
    pub(crate) fn layout(&self) -> MutexGuard<'_, RackLayout> {
        lock(&self.layout)
    }

    /// How many buses a side has. `[realtime-safe]`
    pub(crate) fn bus_count(&self, is_input: bool) -> u32 {
        self.bus_counts[usize::from(!is_input)]
    }

    /// Runs `f` on the main-thread side, unless it can't be reached from here.
    pub(crate) fn try_main<R>(&self, f: impl FnOnce(&mut Main, &Self) -> R) -> Result<R, Refused> {
        let cell = self.main.get().ok_or(Refused::OffMainThread)?;
        let mut main = cell.try_borrow_mut().map_err(|_| Refused::Busy)?;
        Ok(f(&mut main, self))
    }

    /// [`try_main`](Self::try_main) for callers with an answer of their own when it is
    /// refused.
    pub(crate) fn with_main<R>(&self, f: impl FnOnce(&mut Main, &Self) -> R) -> Option<R> {
        self.try_main(f).ok()
    }

    /// The host deactivated the rack: its processor is gone, and the slot's graph goes
    /// too, now or at the next main-thread callback.
    pub(crate) fn deactivate(&self) {
        self.active.store(false, Ordering::Release);
        if let Err(refused) = self.try_main(|main, _| main.slot.deactivate()) {
            log::debug!("rack: deactivating at the next callback: {refused}");
            self.deactivate_pending.store(true, Ordering::Release);
            self.request_callback();
        }
    }

    /// The host closed the rack's editor: its views go now, or at the next main-thread
    /// callback.
    pub(crate) fn close_editor(&self) {
        if let Err(refused) = self.try_main(|main, _| main.close_editor()) {
            log::debug!("rack: closing the editor at the next callback: {refused}");
            self.close_editor_pending.store(true, Ordering::Release);
            self.request_callback();
        }
    }

    /// Asks the host for `on_main_thread`, once until it comes. For the audio thread only
    /// when something changed: the idle thread asks at a steady rate (`IDLE_WHILE_ACTIVE`).
    pub(crate) fn request_callback(&self) {
        if !self.callback_pending.swap(true, Ordering::AcqRel) {
            self.host_lifecycle.request_callback();
        }
    }

    /// The rack's state. Off the main thread the hosted plugin can't be asked for its state,
    /// so it is the last main-thread save with the values the parameters hold now (bypass
    /// and macros, which live in atomics): a host that sets parameters and saves from
    /// another thread gets what it set.
    pub(crate) fn save(&self) -> Vec<u8> {
        if let Some(bytes) = self.with_main(|main, shared| main.snapshot(shared).encode()) {
            lock(&self.saved).clone_from(&bytes);
            return bytes;
        }
        // A restore still waiting for the main thread is newer than the last save.
        let saved = lock(&self.restores)
            .pending
            .clone()
            .unwrap_or_else(|| lock(&self.saved).clone());
        let Ok(mut snapshot) = HostSnapshot::decode(&saved) else {
            return saved;
        };
        snapshot.settings.bypass = self.bypass.load(Ordering::Acquire);
        snapshot.settings.macro_values = self.macros.iter().map(|cell| cell.value.get()).collect();
        snapshot.encode()
    }

    /// Restores a state. Off the main thread the parameters' values (bypass and macros) take
    /// the state's at once, so a host reading them back after the load sees them; the rest
    /// (the hosted plugin, routing) is applied at the next main-thread callback.
    pub(crate) fn restore(&self, bytes: Vec<u8>) -> Result<(), String> {
        // Refused at once on any thread, so the host learns the state was bad.
        let snapshot = HostSnapshot::decode(&bytes).map_err(|error| error.to_string())?;
        let applied = self.with_main(|main, shared| {
            // Replaces a restore from another thread still waiting for this one.
            let mut restores = lock(&shared.restores);
            restores.generation += 1;
            restores.pending = None;
            main.values_generation = restores.generation;
            drop(restores);
            main.apply_snapshot(shared, snapshot.clone());
        });
        if applied.is_none() {
            let mut restores = lock(&self.restores);
            restores.generation += 1;
            self.bypass
                .store(snapshot.settings.bypass, Ordering::Release);
            for (cell, value) in self.macros.iter().zip(&snapshot.settings.macro_values) {
                if value.is_finite() {
                    cell.value.set(value.clamp(0.0, 1.0));
                    cell.pending.store(true, Ordering::Release);
                }
            }
            restores.pending = Some(bytes);
            drop(restores);
            self.request_callback();
        }
        Ok(())
    }

    /// Runs `write`, which sets the parameters' values from the main thread's side, unless
    /// a restore off the main thread has set them since `generation`, the restore the main
    /// thread's values come from (see [`Restores`]).
    fn publish_values(&self, generation: u64, write: impl FnOnce()) {
        let restores = lock(&self.restores);
        if restores.generation == generation {
            write();
        }
    }

    pub(crate) fn on_main_thread(&self) {
        self.callback_pending.store(false, Ordering::Release);
        if self.with_main(Main::on_main_thread).is_none() {
            self.request_callback();
        }
    }

    pub(crate) fn macro_index(&self, host_id: u32) -> Option<usize> {
        self.spec.macro_ids.iter().position(|&id| id == host_id)
    }
}

/// The rack's main-thread side.
pub(crate) struct Main {
    pub(crate) slot: Slot,
    /// The folder the slot's bundle copies are in. Declared after the slot, so the slot's
    /// plugins are unloaded and its copies deleted before the folder goes.
    _copies: Option<Arc<ProcessFolder>>,
    /// Where the plugin list is kept when the user has no data folder.
    _temporary: Option<nova_files::PrivateTempDir>,
    pub(crate) installed: ScannedSource,
    pub(crate) dev: Option<WatchedBundleSource>,
    pub(crate) extra: Vec<Box<dyn PluginSource>>,
    pub(crate) macros: MacroBank,
    /// Other plugins' mappings, for a swap back.
    pub(crate) memory: MappingMemory,
    /// The hosted build's mappable parameters, to tell what the next build added.
    known: Vec<ParamShape>,
    /// What the slot follows, and whether it is in standby.
    pub(crate) binding: Binding,
    /// Until when the slot shows as reloading.
    reloading_until: Option<Instant>,
    /// What the last new build changed.
    pub(crate) changes: Option<ChangeSummary>,
    /// The mapping the build to roll back to had (mappings, values, its parameters).
    last_good_macros: Option<(Vec<MacroMapping>, Vec<f64>, Vec<ParamShape>)>,
    pub(crate) settings: HostSettings,
    pub(crate) badge: Option<String>,
    /// The last thing that went wrong, for the strip's status light.
    pub(crate) error: Option<String>,
    pub(crate) editor: Option<super::editor::Editor>,
    /// Where the strip's bypass button is (`[x, y, width, height]` from the editor's
    /// top-left corner), as the page reports it, for the host's "parameter under the mouse".
    pub(crate) bypass_box: Option<[f64; 4]>,
    /// This machine's approvals (in-process plugins, bundles outside the plugin folders).
    pub(crate) trust: LocalTrust,
    /// The restore this side's bypass and macro values come from ([`Restores`]).
    values_generation: u64,
    /// A latency restart waiting for the transport to stop
    /// ([`LatencyMode::ExactWhenStopped`](crate::slot::LatencyMode::ExactWhenStopped)).
    restart_when_stopped: bool,
    /// The macros' names, to announce again after a state load, at the next main-thread
    /// callback: outside the host's state call (see also
    /// `nova_vst3::quirks::titles_wait_for_the_state_load`). Not again at activation: an AU
    /// host re-reads every value with the names, and one that set a stepped parameter
    /// (the bypass) between steps would read back a value it didn't set.
    announce_names: bool,
    /// When the sources were last polled and the editor last ticked.
    idled_at: Option<Instant>,
}

/// Names the folder for the rack's plugin list, favourites, approvals and shadow copies,
/// instead of the user's application data.
pub const DATA_ENV: &str = "NOVA_HOST_KIT_DATA";

/// The source name a load restored from a project goes under (what a gate sees).
pub(crate) const SESSION: &str = "session";

/// How a load's parameters relate to the mapping the bank holds.
enum Rebinding<'a> {
    /// A new build (or a reload) of the same plugin: rematch, and give what it added the
    /// free macros.
    NewBuild(Option<&'a MappingHint>),
    /// A session's plugin, with the session's mapping restored: rematch, or map afresh
    /// when the session mapped nothing.
    Restored,
    /// Another plugin: the previous one's mapping is remembered under its key, and this
    /// one's recalled, or mapped afresh.
    Swapped { previous: Option<String> },
}

/// How a load picks the hosted plugin's starting state.
pub(crate) enum Start {
    /// The user picked it (or a source switched to it): its current state when the
    /// identity is the same, fresh otherwise.
    Pick,
    /// A new build of the bound identity: the current state, even if the plugin's
    /// identifier changed with the build.
    Build,
    /// A saved session's state.
    Session(Vec<u8>),
}

/// What to load.
pub(crate) struct Wanted<'a> {
    pub(crate) identifier: &'a str,
    /// Only this source may resolve it (any when `None`).
    pub(crate) source: Option<&'a str>,
    /// The identity a source named; the identifier when `None`.
    pub(crate) identity: Option<&'a str>,
    /// The source's word on a new build's renamed and renumbered parameters.
    pub(crate) hint: Option<&'a MappingHint>,
}

impl<'a> Wanted<'a> {
    pub(crate) fn plugin(identifier: &'a str, source: Option<&'a str>) -> Self {
        Self {
            identifier,
            source,
            identity: None,
            hint: None,
        }
    }
}

impl Main {
    fn new(spec: &'static RackSpec, host: HostInfo, data: Option<PathBuf>) -> Self {
        // With nowhere to keep them (no home folder), the plugin list and favourites last
        // as long as the instance, in a folder no other user can have prepared.
        let temporary = match &data {
            Some(_) => None,
            None => nova_files::PrivateTempDir::new("nova-rack")
                .inspect_err(|error| log::warn!("rack: no folder for the plugin list: {error}"))
                .ok(),
        };
        let catalog_config = match (&data, &temporary) {
            (Some(dir), _) => CatalogConfig::in_folder(dir),
            (None, Some(folder)) => CatalogConfig::in_folder(folder.path()),
            // Empty paths name no file: nothing is read, and nothing kept (saving fails,
            // logged).
            (None, None) => CatalogConfig {
                cache: PathBuf::new(),
                library: PathBuf::new(),
                ..CatalogConfig::in_folder(std::path::Path::new(""))
            },
        };
        // The data folder is shared by every instance of the product, in this process
        // and in others: this process's copies go in a folder of its own.
        let copies = data.as_ref().and_then(|dir| {
            ProcessFolder::open(&dir.join("shadow"))
                .inspect_err(|error| log::warn!("rack: no folder for bundle copies: {error}"))
                .ok()
        });
        let options = LoadOptions {
            isolation: spec.isolation,
            host,
            chain: Some(
                nova_plugin_host::HostingChain::inherited_or_env().unwrap_or_else(|| {
                    nova_plugin_host::HostingChain::default()
                        .child(spec.plugin_id)
                        .unwrap_or_default()
                }),
            ),
            helper: catalog_config.helper.clone(),
            restarts_after_crash: 0,
            shadow_dir: copies.as_ref().map(|folder| folder.path().to_path_buf()),
        };
        let (inputs, outputs) = RackLayout::declared(spec.kind, &spec.audio).shapes();
        let mut slot = Slot::new(
            SlotConfig {
                inputs,
                outputs,
                crossfade: Duration::from_millis(30),
                latency: spec.latency,
            },
            options,
        );
        let mut setup = RackSetup {
            sources: Vec::new(),
            gate: None,
            policy: None,
            badge: None,
        };
        if let Some(configure) = spec.setup {
            configure(&mut setup);
        }
        slot.set_gate(setup.gate);
        slot.set_policy(setup.policy);
        Self {
            slot,
            _copies: copies,
            _temporary: temporary,
            installed: ScannedSource::new(Catalog::open(catalog_config)),
            dev: None,
            extra: setup.sources,
            macros: MacroBank::new(spec.macro_ids),
            memory: MappingMemory::default(),
            known: Vec::new(),
            binding: Binding::default(),
            reloading_until: None,
            changes: None,
            last_good_macros: None,
            settings: HostSettings {
                isolation: spec.isolation,
                latency: spec.latency,
                ..HostSettings::default()
            },
            badge: setup.badge,
            error: None,
            editor: None,
            bypass_box: None,
            trust: match &data {
                Some(dir) => LocalTrust::load(dir.join("trust.json")),
                None => LocalTrust::in_memory(),
            },
            values_generation: 0,
            restart_when_stopped: false,
            announce_names: false,
            idled_at: None,
        }
    }

    fn sources(&self) -> impl Iterator<Item = &dyn PluginSource> {
        std::iter::once(&self.installed as &dyn PluginSource)
            .chain(self.dev.iter().map(|dev| dev as &dyn PluginSource))
            .chain(self.extra.iter().map(|source| source.as_ref()))
    }

    /// The plugin `identifier` from the source named `source` (any source when `None`).
    fn resolve(
        &self,
        identifier: &str,
        source: Option<&str>,
    ) -> Result<(Resolved, String), String> {
        let mut last_error = None;
        for candidate in self
            .sources()
            .filter(|s| source.is_none_or(|name| s.name() == name))
        {
            match candidate.resolve(identifier) {
                Ok(resolved) => return Ok((resolved, candidate.name().to_owned())),
                Err(error) => last_error = Some(error.to_string()),
            }
        }
        Err(last_error.unwrap_or_else(|| format!("{identifier}: no such source")))
    }

    pub(crate) fn activate(
        &mut self,
        shared: &Shared,
        layout: &RackLayout,
        sample_rate: f64,
        max_block: u32,
    ) -> (GraphProcessor, u32) {
        self.slot
            .set_bypassed(shared.bypass.load(Ordering::Acquire));
        self.slot
            .set_offline(shared.offline.load(Ordering::Acquire));
        // The host may have chosen other layouts since the last activation: the hosted
        // plugin is asked for them, and the routing refits.
        let (inputs, outputs) = layout.shapes();
        if let Err(error) = self.slot.set_buses(inputs, outputs) {
            log::error!("rack: the buses stay as they were: {error}");
        }
        // This activation replaces whatever a deactivation left for later.
        shared.deactivate_pending.store(false, Ordering::Release);
        let (processor, latency) = self.slot.activate(sample_rate, max_block);
        self.restart_when_stopped = false;
        let tail = self
            .slot
            .plugin()
            .and_then(|plugin| plugin.tail(sample_rate));
        shared
            .tail
            .store(tail.map_or(0, Tail::clap_frames), Ordering::Release);
        for cell in &shared.macros {
            cell.pending.store(true, Ordering::Release);
        }
        (processor, latency)
    }

    /// The identity the hosted plugin is bound to, which its mapping is remembered under:
    /// the one its source named, else its identifier.
    fn mapping_key(&self) -> Option<String> {
        let hosted = self.slot.identity()?;
        Some(match self.binding.bound() {
            Some(bound) => bound.identity.clone(),
            None => hosted.0.identifier(),
        })
    }

    /// What the slot is doing, for the UI.
    pub(crate) fn slot_state(&self) -> SlotState {
        SlotState::of(
            self.slot.plugin().is_some(),
            self.slot.placeholder().is_some(),
            self.slot.is_standby(),
            self.reloading_until
                .is_some_and(|until| Instant::now() < until),
        )
    }

    /// Loads a plugin from a source and swaps it in.
    pub(crate) fn load(
        &mut self,
        shared: &Shared,
        wanted: Wanted<'_>,
        start: Start,
    ) -> Result<(), String> {
        // Only a registered source decides what loads: a project names a plugin, never a
        // file to run (see `crate::trust`).
        let (resolved, source_name) = match self.resolve(wanted.identifier, wanted.source) {
            Ok(found) => found,
            Err(error) => {
                self.error = Some(error.clone());
                return Err(error);
            }
        };
        let description = &resolved.description;
        let kind = shared.spec.kind;
        if let Some(why) = kind.refusal(&description.name, description.ports.as_ref()) {
            self.error = Some(why.clone());
            return Err(why);
        }
        // A gate sees where the request came from, not what the project claims.
        let gate_source = match start {
            Start::Session(_) => SESSION.to_owned(),
            Start::Pick | Start::Build => source_name.clone(),
        };
        let identity = wanted.identity.unwrap_or(wanted.identifier).to_owned();
        let previous = self.mapping_key();
        let same = previous.as_deref() == Some(identity.as_str());
        let restoring = matches!(start, Start::Session(_));
        let rebinding = if restoring {
            Rebinding::Restored
        } else if same {
            Rebinding::NewBuild(wanted.hint)
        } else {
            Rebinding::Swapped { previous }
        };
        let state = match start {
            Start::Session(bytes) => StartState::Bytes(bytes),
            Start::Pick | Start::Build if same => StartState::NewBuild {
                hint: wanted.hint.cloned(),
            },
            Start::Pick | Start::Build => StartState::Fresh,
        };
        let before = (same && !restoring).then(|| {
            let mapping = (
                self.macros.mappings(),
                self.macros.values(),
                self.known.clone(),
            );
            (self.slot.profile(), mapping)
        });
        let copies = self
            .builds_dir()
            .filter(|_| self.is_build_source(&source_name));
        self.slot.set_build_copies(copies);
        if let Some(editor) = self.editor.as_mut() {
            editor.plugin_leaving(&mut self.slot);
        }
        match self.slot.load(&resolved, &gate_source, state) {
            Ok(()) => {
                self.changes = None;
                if let Some((profile, mapping)) = before {
                    let after = self.slot.profile();
                    self.changes = profile
                        .zip(after)
                        .map(|(old, new)| {
                            ChangeSummary::between(
                                &old,
                                &new,
                                wanted.hint,
                                self.slot.state_outcome(),
                            )
                        })
                        .filter(|summary| !summary.is_same_build());
                    if self.slot.last_good().is_some() {
                        self.last_good_macros = Some(mapping);
                    }
                } else {
                    self.last_good_macros = None;
                }
                self.error = None;
                // A restored session keeps the binding it saved; anything else binds to
                // what was loaded.
                if !(restoring && self.binding.bound().is_some()) {
                    self.binding
                        .loaded(&source_name, &identity, wanted.identifier);
                }
                self.slot.set_standby(false);
                self.loaded(shared, rebinding);
                Ok(())
            }
            Err(error) => {
                let error = error.to_string();
                self.error = Some(error.clone());
                // The plugin still loaded gets its editor back.
                if let Some(editor) = self.editor.as_mut() {
                    editor.plugin_changed(&mut self.slot, shared);
                }
                if restoring {
                    // Keep the session's identity (a placeholder) for saving.
                    self.settings.plugin = self
                        .slot
                        .identity()
                        .map(|(d, version)| PluginIdentity::of(d, version, &gate_source));
                }
                Err(error)
            }
        }
    }

    /// After a successful load: macros, names, the recent list, watching, the editor.
    fn loaded(&mut self, shared: &Shared, rebinding: Rebinding<'_>) {
        let key = self.mapping_key();
        let Some(plugin) = self.slot.plugin() else {
            return;
        };
        let params = plugin.params();
        let current = |id| plugin.param_value(id);
        match rebinding {
            Rebinding::NewBuild(hint) => {
                self.macros.rebind(&params, hint);
                self.macros.adopt_new(&params, &self.known, hint, current);
            }
            Rebinding::Restored if !self.macros.mappings().is_empty() => {
                self.macros.rebind(&params, None);
            }
            Rebinding::Restored => self.macros.auto_map(&params, current),
            Rebinding::Swapped { previous } => {
                if let Some(previous) = previous {
                    self.memory.remember(&previous, &self.macros);
                }
                if key.is_some_and(|key| self.memory.recall(&key, &mut self.macros)) {
                    self.macros.rebind(&params, None);
                } else {
                    self.macros.auto_map(&params, current);
                }
            }
        }
        self.known = params
            .iter()
            .filter(|p| is_mappable(p))
            .map(ParamShape::of)
            .collect();
        let identity = self
            .slot
            .identity()
            .map(|(d, version)| PluginIdentity::of(d, version, self.slot.source().unwrap_or("")));
        if let Some(identity) = &identity
            && identity.source == self.installed.name()
        {
            self.installed.catalog_mut().picked(&identity.identifier());
        }
        self.settings.plugin = identity;
        self.sync_macros(shared);
        self.update_watch();
        if let Some(editor) = self.editor.as_mut() {
            editor.plugin_changed(&mut self.slot, shared);
        }
        shared.host_state.mark_dirty();
    }

    /// Reloads the hosted plugin from its source (a new build, or after a crash), with
    /// its state.
    pub(crate) fn reload(&mut self, shared: &Shared) -> Result<(), String> {
        let (identifier, source) = match self.slot.identity() {
            Some((description, _)) => (
                description.identifier(),
                self.slot.source().map(str::to_owned),
            ),
            None => return Err("nothing to reload".into()),
        };
        // A placeholder, or a plugin restored from a project: any source may resolve it.
        let source = source.filter(|name| self.sources().any(|s| s.name() == name));
        if self.slot.plugin().is_none() {
            let state = self.slot.plugin_state();
            return self.load(
                shared,
                Wanted::plugin(&identifier, None),
                Start::Session(state),
            );
        }
        let identity = self.binding.bound().map(|bound| bound.identity.clone());
        let wanted = Wanted {
            identity: identity.as_deref(),
            ..Wanted::plugin(&identifier, source.as_deref())
        };
        self.load(shared, wanted, Start::Build)
    }

    /// Hosts the plugin in the other isolation mode (reloaded with its state).
    pub(crate) fn set_isolation(
        &mut self,
        shared: &Shared,
        isolation: Isolation,
    ) -> Result<(), String> {
        let previous = (self.settings.isolation, self.slot.options().isolation);
        self.settings.isolation = isolation;
        self.slot.options_mut().isolation = isolation;
        if self.slot.plugin().is_some()
            && let Err(error) = self.reload(shared)
        {
            // The plugin still runs as it did: the setting says so.
            (self.settings.isolation, self.slot.options_mut().isolation) = previous;
            return Err(error);
        }
        // The user's choice, remembered on this machine for this plugin (a project can't
        // make it).
        if let Some((description, _)) = self.slot.identity() {
            let identifier = description.identifier();
            self.trust
                .set_in_process(&identifier, isolation == Isolation::InProcess);
        }
        Ok(())
    }

    /// Loads a placeholder's plugin from its saved path: a user's click, and only for a
    /// bundle in a standard plugin folder or one approved here.
    pub(crate) fn load_placeholder_path(&mut self, shared: &Shared) -> Result<(), String> {
        let placeholder = self
            .slot
            .placeholder()
            .cloned()
            .ok_or("no missing plugin")?;
        let path = placeholder.description.path.clone();
        if !self.trust.may_load_path(&path) {
            return Err(format!(
                "{} is outside the plugin folders: install the plugin, or watch its build from the rack's settings",
                path.display()
            ));
        }
        let resolved = Resolved {
            description: placeholder.description.clone(),
            version: placeholder.version.clone(),
        };
        self.slot
            .load(&resolved, "user", StartState::Bytes(placeholder.state))
            .map_err(|error| error.to_string())
            .inspect_err(|error| self.error = Some(error.clone()))?;
        self.trust.approve_bundle(&path);
        self.error = None;
        self.loaded(shared, Rebinding::Restored);
        Ok(())
    }

    pub(crate) fn unload(&mut self, shared: &Shared) {
        self.close_child_editor();
        if let Some(key) = self.mapping_key() {
            self.memory.remember(&key, &self.macros);
        }
        self.known.clear();
        self.binding.unbound();
        self.slot.set_standby(false);
        self.slot.unload();
        self.settings.plugin = None;
        self.dev = None;
        self.macros.clear();
        self.sync_macros(shared);
        if let Some(editor) = self.editor.as_mut() {
            editor.plugin_changed(&mut self.slot, shared);
        }
    }

    fn close_child_editor(&mut self) {
        if let Some(plugin) = self.slot.plugin_mut() {
            plugin.close_editor();
        }
    }

    pub(crate) fn close_editor(&mut self) {
        self.bypass_box = None;
        if let Some(mut editor) = self.editor.take() {
            editor.close(&mut self.slot);
        }
    }

    fn on_main_thread(&mut self, shared: &Shared) {
        let pending = {
            let mut restores = lock(&shared.restores);
            self.values_generation = restores.generation;
            restores.pending.take()
        };
        if let Some(bytes) = pending
            && let Ok(snapshot) = HostSnapshot::decode(&bytes)
        {
            self.apply_snapshot(shared, snapshot);
        }
        if shared.deactivate_pending.swap(false, Ordering::AcqRel)
            && !shared.active.load(Ordering::Acquire)
        {
            self.slot.deactivate();
        }
        if shared.close_editor_pending.swap(false, Ordering::AcqRel) {
            self.close_editor();
        }
        self.slot
            .set_bypassed(shared.bypass.load(Ordering::Acquire));
        if !shared.active.load(Ordering::Acquire) {
            self.apply_macros_inactive(shared);
        }
        for event in self.slot.poll() {
            self.slot_event(shared, event);
        }
        if self.restart_when_stopped && !shared.playing.load(Ordering::Acquire) {
            self.restart_when_stopped = false;
            shared.host_lifecycle.request_restart();
        }
        if std::mem::take(&mut self.announce_names) {
            shared
                .host_params
                .rescan(ParamRescanFlags::INFO | ParamRescanFlags::TEXT);
        }
        // The rest keeps its own pace however often the callback comes.
        if self
            .idled_at
            .is_some_and(|at| at.elapsed() < super::IDLE * 3 / 4)
        {
            return;
        }
        self.idled_at = Some(Instant::now());
        self.poll_sources(shared);
        if let Some(mut editor) = self.editor.take() {
            editor.tick(self, shared);
            self.editor = Some(editor);
        }
    }

    /// Asks the host to restart for a new latency: now, or once the transport stops.
    pub(crate) fn request_latency_restart(&mut self, shared: &Shared) {
        if !shared.active.load(Ordering::Acquire) {
            return;
        }
        let waits = self.settings.latency == crate::slot::LatencyMode::ExactWhenStopped;
        if waits && shared.playing.load(Ordering::Acquire) {
            self.restart_when_stopped = true;
        } else {
            shared.host_lifecycle.request_restart();
        }
    }

    fn slot_event(&mut self, shared: &Shared, event: SlotEvent) {
        match event {
            SlotEvent::LatencyChanged(_) => self.request_latency_restart(shared),
            SlotEvent::ParamsChanged => {
                if let Some(plugin) = self.slot.plugin() {
                    let params = plugin.params();
                    self.macros.rebind(&params, None);
                    self.macros
                        .adopt_new(&params, &self.known, None, |id| plugin.param_value(id));
                    self.known = params
                        .iter()
                        .filter(|p| is_mappable(p))
                        .map(ParamShape::of)
                        .collect();
                }
                self.sync_macros(shared);
            }
            SlotEvent::ParamChanged { id, value } => {
                let changed = self.macros.follow_hosted(id, value);
                if !changed.is_empty() {
                    shared.publish_values(self.values_generation, || {
                        for (index, value) in changed {
                            if let Some(cell) = shared.macros.get(index) {
                                cell.value.set(value);
                            }
                        }
                    });
                    shared.host_params.rescan(ParamRescanFlags::VALUES);
                }
            }
            SlotEvent::StateDirty => shared.host_state.mark_dirty(),
            SlotEvent::TailChanged => {
                // An inactive rack reads the tail when it is activated, at that rate.
                if let Some(sample_rate) = self.slot.sample_rate() {
                    let tail = self.slot.plugin().and_then(|p| p.tail(sample_rate));
                    shared
                        .tail
                        .store(tail.map_or(0, Tail::clap_frames), Ordering::Release);
                    shared.tail_dirty.store(true, Ordering::Release);
                }
            }
            SlotEvent::EditorResize { width, height } => {
                if let Some(editor) = self.editor.as_mut() {
                    editor.child_resized(&mut self.slot, shared, width, height);
                }
            }
            SlotEvent::EditorHintsChanged => shared.host_gui.resize_hints_changed(),
            SlotEvent::EditorClosed => {}
            SlotEvent::Crashed(text) => self.error = Some(format!("the plugin crashed: {text}")),
        }
    }
}
