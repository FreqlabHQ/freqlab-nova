//! The rack's state shared by its extensions and processor, and its main-thread side:
//! the slot graph, the plugin sources, the macro bank and the editor.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nova_plugin_api::{
    HostGui, HostLifecycle, HostParams, HostState, ParamRescanFlags, PluginInstanceContext,
};
use nova_plugin_host::HostInfo;

use super::RackSpec;
use super::automation::MacroAutomation;
use super::layout::RackLayout;
use crate::binding::SlotState;
use crate::catalog::{Catalog, CatalogConfig};
use crate::copies::ProcessFolder;
use crate::hooks::{HostingPolicy, LoadGate, OutputPolicy};
use crate::lock::lock;
use crate::macros::{MacroBank, MappingMemory, is_mappable};
use crate::main_cell::MainCell;
use crate::midi_learn::MidiLearn;
use crate::plugin::{Isolation, LoadOptions};
use crate::rematch::{MappingHint, ParamShape};
use crate::slot::{LatencyMode, Slot, SlotEvent};
use crate::slot_graph::{SlotGraph, SlotGraphConfig, SlotGraphEvent, SlotGraphProcessor, SlotId};
use crate::snapshot::{RackSnapshot, SlotSettings};
use crate::source::{PluginSource, Resolved, ScannedSource};
use crate::trust::LocalTrust;

mod chain;
mod follow;
mod gestures;
mod hosting;
mod loading;
mod macro_cell;
mod macro_sync;
mod menus;
mod presets;
mod rack_slot;
mod session;
mod slots;
#[cfg(test)]
mod tests;
mod track;
mod watch;

pub(crate) use macro_cell::MacroCell;
pub(crate) use menus::items as param_menu;
pub(crate) use rack_slot::{RackSlot, RackWide, SlotRole, SlotTemplate};
pub(crate) use slots::NO_SLOT;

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
    /// Where plugins run and editors show, and what the user may change; the user chooses
    /// both without one.
    pub hosting: Option<Arc<dyn HostingPolicy>>,
}

impl std::fmt::Debug for RackSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sources: Vec<&str> = self.sources.iter().map(|source| source.name()).collect();
        f.debug_struct("RackSetup")
            .field("sources", &sources)
            .field("gate", &self.gate.is_some())
            .field("policy", &self.policy.is_some())
            .field("badge", &self.badge)
            .field("hosting", &self.hosting.is_some())
            .finish()
    }
}

/// Everything the rack's extensions and processor share. The slot graph and everything
/// that touches the hosted plugin is in `main`, on the main thread only.
pub(crate) struct Shared {
    pub(crate) spec: &'static RackSpec,
    pub(crate) main: MainCell<RefCell<Main>>,
    pub(crate) host_lifecycle: Arc<dyn HostLifecycle>,
    pub(crate) host_state: Arc<dyn HostState>,
    pub(crate) host_params: Arc<dyn HostParams>,
    pub(crate) host_gui: Arc<dyn HostGui>,
    pub(crate) bypass: AtomicBool,
    /// The host renders offline: the slots are told at each activation, and at once when
    /// the mode changes on the main thread.
    pub(crate) offline: AtomicBool,
    pub(crate) latency: AtomicU32,
    pub(crate) tail: AtomicU32,
    pub(crate) tail_dirty: AtomicBool,
    pub(crate) macros: Vec<MacroCell>,
    /// MIDI controllers bound to the macros, read on the audio thread.
    pub(crate) midi_learn: MidiLearn,
    /// Macro gestures and values for the host, sent by the audio thread.
    pub(crate) automation: MacroAutomation,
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
    /// The display scale the host gave the editor (`f64` bits; 0 until it gives one).
    gui_scale: AtomicU64,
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
            midi_learn: MidiLearn::new(spec.macro_ids.len()),
            automation: MacroAutomation::new(),
            macros,
            names: Mutex::new(names),
            saved: Mutex::new(RackSnapshot::default().encode()),
            restores: Mutex::new(Restores::default()),
            callback_pending: AtomicBool::new(false),
            deactivate_pending: AtomicBool::new(false),
            close_editor_pending: AtomicBool::new(false),
            active: AtomicBool::new(false),
            playing: AtomicBool::new(false),
            gui_size: AtomicU64::new(0),
            gui_scale: AtomicU64::new(0),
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

    /// The host deactivated the rack: its processor is gone, and the slot graph's main
    /// side goes too, now or at the next main-thread callback.
    pub(crate) fn deactivate(&self) {
        self.active.store(false, Ordering::Release);
        if let Err(refused) = self.try_main(|main, _| main.graph.deactivate()) {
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
        let Ok(mut snapshot) = RackSnapshot::decode(&saved) else {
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
        let snapshot = RackSnapshot::decode(&bytes).map_err(|error| error.to_string())?;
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

    /// The host gave the editor a display scale.
    pub(crate) fn set_host_scale(&self, scale: f64) {
        self.gui_scale.store(scale.to_bits(), Ordering::Release);
    }

    /// The display scale the host gave the editor, if it gave one.
    pub(crate) fn host_scale(&self) -> Option<f64> {
        let bits = self.gui_scale.load(Ordering::Acquire);
        (bits != 0).then(|| f64::from_bits(bits))
    }

    pub(crate) fn macro_index(&self, host_id: u32) -> Option<usize> {
        self.spec.macro_ids.iter().position(|&id| id == host_id)
    }
}

/// The rack's main-thread side.
pub(crate) struct Main {
    /// The editor's script can reach the network ([`RackSpec::network`]): in-process
    /// hosting then needs the local user's approval of the plugin on this machine.
    pub(crate) online: bool,
    /// The slots and their wiring.
    pub(crate) graph: SlotGraph,
    /// What the rack keeps for each of the graph's slots.
    pub(crate) slots: BTreeMap<SlotId, RackSlot>,
    /// The chain the graph's routing is made from ([`rewire`](Self::rewire)).
    pub(crate) topology: crate::slot_graph::Topology,
    /// The slot the strip and the editor are about; none only in a rack that couldn't
    /// make a slot.
    pub(crate) selected: Option<SlotId>,
    /// How the rack makes a slot.
    pub(crate) template: SlotTemplate,
    /// The rack's bypass parameter as of the last rewiring.
    rack_bypass: bool,
    /// Why the last slot added to the chain didn't load (the slot went with it).
    pub(crate) chain_error: Option<String>,
    /// A context menu a plugin asked for, shown by the strip until picked from.
    pub(crate) menu: Option<menus::OpenMenu>,
    /// The last MIDI learn heard of ([`MidiLearn::learnt_since`]).
    midi_learnt: u64,
    /// Hosted parameters held in their editors' gestures.
    held: gestures::HeldParams,
    /// The folder the slots' bundle copies are in. Declared after the graph, so the slots'
    /// plugins are unloaded and their copies deleted before the folder goes.
    _copies: Option<Arc<ProcessFolder>>,
    /// Where the plugin list is kept when the user has no data folder.
    _temporary: Option<nova_files::PrivateTempDir>,
    /// The rack's data folder (the plugin list, approvals, presets).
    data: Option<PathBuf>,
    pub(crate) installed: ScannedSource,
    pub(crate) extra: Vec<Box<dyn PluginSource>>,
    pub(crate) macros: MacroBank,
    /// Other plugins' mappings, for a swap back.
    pub(crate) memory: MappingMemory,
    pub(crate) settings: RackWide,
    pub(crate) badge: Option<String>,
    pub(crate) hosting: Option<Arc<dyn HostingPolicy>>,
    pub(crate) editor: Option<super::editor::Editor>,
    /// Where the user last left a separate editor window ([`EditorWindow::Separate`]).
    pub(crate) separate_at: Option<(f64, f64)>,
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
    /// When slow main-thread work was last logged.
    slow_logged_at: Option<Instant>,
}

/// Where a rack's plugins run unless the product's policy or the user decides: the
/// product's choice, or out of process when the editor's script can reach the network
/// (in-process hosting stands for the local user's choice, which such a script doesn't
/// make).
fn default_isolation(spec: &RackSpec) -> Isolation {
    if spec.network.lets_script_connect() {
        Isolation::OutOfProcess
    } else {
        spec.isolation
    }
}

/// Names the folder for the rack's plugin list, favourites, approvals and shadow copies,
/// instead of the user's application data.
pub const DATA_ENV: &str = "NOVA_HOST_KIT_DATA";

/// The source name a load restored from a project goes under (what a gate sees).
pub(crate) const SESSION: &str = "session";

/// The source name a placeholder loaded from its saved file goes under: the user's click
/// on a file only the project names ([`Main::place_claimed_load`]).
pub(crate) const SAVED_FILE: &str = "user";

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
            isolation: default_isolation(spec),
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
            // The graph gives each slot its own.
            #[cfg(any(unix, windows))]
            budget: None,
        };
        let layout = RackLayout::declared(spec.kind, &spec.audio);
        let crossfade = Duration::from_millis(30);
        let mut setup = RackSetup {
            sources: Vec::new(),
            gate: None,
            policy: None,
            badge: None,
            hosting: None,
        };
        if let Some(configure) = spec.setup {
            configure(&mut setup);
        }
        let template = SlotTemplate {
            options,
            gate: setup.gate,
            policy: setup.policy,
            crossfade,
            menu_items: menus::items(spec.macro_ids.len()),
            track: None,
        };
        let (inputs, outputs) = layout.shapes();
        let mut graph = SlotGraph::new(SlotGraphConfig {
            inputs,
            outputs,
            crossfade,
            latency: spec.latency,
        });
        // The first slot starts the chain: an instrument rack's is its instrument.
        let role = match spec.kind {
            super::RackKind::Instrument => SlotRole::Source,
            super::RackKind::Effect | super::RackKind::NoteEffect => SlotRole::Processor,
        };
        let (inputs, outputs) = role.buses(spec.kind, &layout);
        let selected = graph
            .insert(template.make(role, inputs, outputs))
            .inspect_err(|error| log::error!("rack: no slot to host a plugin in: {error}"))
            .ok();
        let fixed_window = setup
            .hosting
            .as_ref()
            .and_then(|policy| policy.editor_window());
        let settings = RackWide {
            editor_window: fixed_window.unwrap_or_default(),
            latency: spec.latency,
            isolation: default_isolation(spec),
            extra: serde_json::Value::Null,
        };
        let slots = selected
            .map(|id| {
                let slot = SlotSettings {
                    id,
                    isolation: default_isolation(spec),
                    ..SlotSettings::default()
                };
                (id, RackSlot::new(role, slot, data.as_deref()))
            })
            .into_iter()
            .collect();
        let mut main = Self {
            online: spec.network.lets_script_connect(),
            graph,
            slots,
            topology: slots::chain_of(selected),
            selected,
            template,
            rack_bypass: false,
            chain_error: None,
            menu: None,
            midi_learnt: 0,
            held: gestures::HeldParams::default(),
            _copies: copies,
            _temporary: temporary,
            installed: ScannedSource::new(Catalog::open(catalog_config)),
            extra: setup.sources,
            macros: MacroBank::new(spec.macro_ids),
            memory: MappingMemory::default(),
            settings,
            badge: setup.badge,
            hosting: setup.hosting,
            editor: None,
            separate_at: None,
            bypass_box: None,
            trust: match &data {
                Some(dir) => LocalTrust::load(dir.join("trust.json")),
                None => LocalTrust::in_memory(),
            },
            data,
            values_generation: 0,
            restart_when_stopped: false,
            announce_names: false,
            idled_at: None,
            slow_logged_at: None,
        };
        main.rewire();
        main
    }

    /// What the rack keeps for a new slot `id` with `role`, as the user's settings start.
    fn new_rack_slot(&self, id: SlotId, role: SlotRole) -> RackSlot {
        let settings = SlotSettings {
            id,
            isolation: self.settings.isolation,
            ..SlotSettings::default()
        };
        RackSlot::new(role, settings, self.data.as_deref())
    }

    /// The sources slot `id` loads from: the installed plugins, the build it watches, the
    /// builds the other slots watch, and the product's.
    fn sources(&self, id: SlotId) -> impl Iterator<Item = &dyn PluginSource> {
        let own = self.slots.get(&id).and_then(|slot| slot.dev.as_ref());
        let others = self
            .slots
            .iter()
            .filter(move |(other, _)| **other != id)
            .filter_map(|(_, slot)| slot.dev.as_ref());
        std::iter::once(&self.installed as &dyn PluginSource)
            .chain(
                own.into_iter()
                    .chain(others)
                    .map(|dev| dev as &dyn PluginSource),
            )
            .chain(self.extra.iter().map(|source| source.as_ref()))
    }

    /// The plugin `identifier` from the source named `source` (any source when `None`), for
    /// slot `id`.
    fn resolve(
        &self,
        id: SlotId,
        identifier: &str,
        source: Option<&str>,
    ) -> Result<(Resolved, String), String> {
        let mut last_error = None;
        for candidate in self
            .sources(id)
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
    ) -> (SlotGraphProcessor, u32) {
        // This activation replaces whatever a deactivation left for later.
        shared.deactivate_pending.store(false, Ordering::Release);
        self.graph.deactivate();
        // The host may have chosen other layouts since the last activation: the hosted
        // plugins are asked for them, and the routing refits.
        let kind = shared.spec.kind;
        for (id, rack_slot) in &self.slots {
            let (inputs, outputs) = rack_slot.role.buses(kind, layout);
            if let Some(slot) = self.graph.slot_mut(*id)
                && let Err(error) = slot.set_buses(inputs, outputs)
            {
                log::error!("rack: {id}'s buses stay as they were: {error}");
            }
        }
        let (inputs, outputs) = layout.shapes();
        if let Err(error) = self.graph.set_buses(inputs, outputs) {
            log::error!("rack: the buses stay as they were: {error}");
        }
        self.rack_bypass = shared.bypass.load(Ordering::Acquire);
        self.rewire();
        self.graph
            .set_offline(shared.offline.load(Ordering::Acquire));
        let (processor, latency) = self.graph.activate(sample_rate, max_block);
        self.restart_when_stopped = false;
        shared
            .tail
            .store(self.chain_tail(sample_rate), Ordering::Release);
        for cell in &shared.macros {
            cell.pending.store(true, Ordering::Release);
        }
        (processor, latency)
    }

    /// The identity slot `id`'s plugin is bound to, which its mapping is remembered under:
    /// the one its source named, else its identifier.
    fn mapping_key(&self, id: SlotId) -> Option<String> {
        let hosted = self.graph.slot(id)?.identity()?;
        let bound = self.slots.get(&id).and_then(|slot| slot.binding.bound());
        Some(match bound {
            Some(bound) => bound.identity.clone(),
            None => hosted.0.identifier(),
        })
    }

    /// What slot `id` is doing, for the UI.
    pub(crate) fn slot_state(&self, id: SlotId) -> SlotState {
        let slot = self.graph.slot(id);
        let reloading = self
            .slots
            .get(&id)
            .and_then(|slot| slot.reloading_until)
            .is_some_and(|until| Instant::now() < until);
        SlotState::of(
            slot.is_some_and(|slot| slot.plugin().is_some()),
            slot.is_some_and(|slot| slot.placeholder().is_some()),
            slot.is_some_and(Slot::is_standby),
            reloading,
        )
    }

    fn on_main_thread(&mut self, shared: &Shared) {
        let started = Instant::now();
        self.main_thread_work(shared);
        self.note_if_slow(shared, started.elapsed());
    }

    /// Logs main-thread work long enough to stall the host's own (at most every few
    /// seconds), with the slot whose poll took longest: an out-of-process slot waits for
    /// its helper to answer.
    fn note_if_slow(&mut self, shared: &Shared, took: Duration) {
        const SLOW: Duration = Duration::from_millis(25);
        const EVERY: Duration = Duration::from_secs(5);
        if took < SLOW || self.slow_logged_at.is_some_and(|at| at.elapsed() < EVERY) {
            return;
        }
        self.slow_logged_at = Some(Instant::now());
        let slowest = self.graph.slowest_poll().map(|(id, poll)| {
            let name = self
                .graph
                .slot(id)
                .and_then(crate::slot::Slot::plugin)
                .map_or_else(|| id.to_string(), |plugin| plugin.name());
            format!(", slowest slot poll {name} {} ms", poll.as_millis())
        });
        log::warn!(
            "{}: main-thread work took {} ms{}",
            shared.spec.name,
            took.as_millis(),
            slowest.unwrap_or_default()
        );
    }

    fn main_thread_work(&mut self, shared: &Shared) {
        // A controller learnt on the audio thread is part of the project now.
        if let Some((count, _)) = shared.midi_learn.learnt_since(self.midi_learnt) {
            self.midi_learnt = count;
            shared.host_state.mark_dirty();
        }
        let pending = {
            let mut restores = lock(&shared.restores);
            self.values_generation = restores.generation;
            restores.pending.take()
        };
        if let Some(bytes) = pending
            && let Ok(snapshot) = RackSnapshot::decode(&bytes)
        {
            self.apply_snapshot(shared, snapshot);
        }
        if shared.deactivate_pending.swap(false, Ordering::AcqRel)
            && !shared.active.load(Ordering::Acquire)
        {
            self.graph.deactivate();
        }
        if shared.close_editor_pending.swap(false, Ordering::AcqRel) {
            self.close_editor();
        }
        self.sync_bypass(shared);
        if !shared.active.load(Ordering::Acquire) {
            self.apply_macros_inactive(shared);
        }
        self.poll_loads(shared);
        for event in self.graph.poll() {
            match event {
                SlotGraphEvent::Slot { id, event } => self.slot_event(shared, id, event),
                SlotGraphEvent::LatencyChanged(_) | SlotGraphEvent::RestartRequested => {
                    self.request_latency_restart(shared)
                }
            }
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
        // A plugin that went missing or came back changes how its slot is wired.
        self.rewire();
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
        let waits = self.settings.latency == LatencyMode::ExactWhenStopped;
        if waits && shared.playing.load(Ordering::Acquire) {
            self.restart_when_stopped = true;
        } else {
            shared.host_lifecycle.request_restart();
        }
    }

    /// What slot `id` asks of the rack.
    fn slot_event(&mut self, shared: &Shared, id: SlotId, event: SlotEvent) {
        match event {
            SlotEvent::LatencyChanged(_) | SlotEvent::RestartRequested => {
                self.request_latency_restart(shared)
            }
            SlotEvent::ParamsChanged => {
                if let Some(plugin) = self.graph.slot(id).and_then(Slot::plugin)
                    && let Some(rack_slot) = self.slots.get_mut(&id)
                {
                    let params = plugin.params();
                    self.macros.rebind(id, &params, None);
                    self.macros
                        .adopt_new(id, &params, &rack_slot.known, None, |param| {
                            plugin.param_value(param)
                        });
                    rack_slot.known = params
                        .iter()
                        .filter(|p| is_mappable(p))
                        .map(ParamShape::of)
                        .collect();
                }
                self.sync_macros(shared);
            }
            SlotEvent::ParamGesture { id: param, begin } => {
                self.param_gesture(shared, id, param, begin)
            }
            SlotEvent::ParamChanged { id: param, value } => {
                self.param_moved(shared, id, param, value)
            }
            SlotEvent::PresetLoaded { location, load_key } => {
                self.preset_loaded(id, &location, &load_key)
            }
            SlotEvent::StateDirty => shared.host_state.mark_dirty(),
            SlotEvent::TailChanged => {
                // An inactive rack reads the tail when it is activated, at that rate.
                if let Some(sample_rate) = self.graph.slot(id).and_then(Slot::sample_rate) {
                    shared
                        .tail
                        .store(self.chain_tail(sample_rate), Ordering::Release);
                    shared.tail_dirty.store(true, Ordering::Release);
                }
            }
            SlotEvent::EditorResize { width, height } => {
                if self.selected == Some(id)
                    && let Some((editor, slot)) = self.editor_and_slot()
                {
                    editor.child_resized(slot, shared, width, height);
                }
            }
            SlotEvent::EditorHintsChanged => {
                if self.selected == Some(id) {
                    shared.host_gui.resize_hints_changed();
                }
            }
            SlotEvent::EditorClosed => {}
            SlotEvent::ContextMenu { target, x } => self.open_menu(id, target, x),
            SlotEvent::ContextMenuAction { target, action } => {
                self.menu_action(shared, id, target, action)
            }
            SlotEvent::Crashed(text) => {
                if let Some(slot) = self.slots.get_mut(&id) {
                    slot.error = Some(format!("the plugin crashed: {text}"));
                }
            }
        }
    }
}
