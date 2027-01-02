//! Loading the hosted plugin (on the main thread). A session's plugin, a reload and the
//! rest load at once; a plugin the user picks loads without holding up the host's main
//! thread where that can be done, and the editor shows it loading meanwhile:
//!
//! - Out of process it loads in the background ([`Slot::begin_load`](crate::Slot)): the
//!   DAW stays responsive and the current plugin plays until the new one is swapped in.
//! - In process it must load on the host's main thread, as plugin formats require, so the
//!   load waits [`DRAW_FIRST`] for the editor to draw that it is loading before it starts.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::rack_slot::BuildMapping;
use super::{Main, NO_SLOT, Rebinding, SAVED_FILE, SESSION, Shared, Start, Wanted};
use crate::changes::{BuildProfile, ChangeSummary};
use crate::macros::is_mappable;
use crate::plugin::Isolation;
use crate::rematch::{MappingHint, ParamShape};
use crate::slot::{Slot, SlotError, StartState};
use crate::slot_graph::SlotId;
use crate::snapshot::PluginIdentity;
use crate::source::{PluginSource, Resolved};

/// How long a pick in process waits before it loads, for the editor to draw that it is
/// loading: the load holds the host's main thread, and the editor's window with it.
pub(super) const DRAW_FIRST: Duration = Duration::from_millis(100);

/// [`Rebinding`], kept until a load finishes.
enum Rebind {
    NewBuild,
    Restored,
    Swapped { previous: Option<String> },
}

/// What finishing a load needs from its start.
pub(super) struct LoadContext {
    rebind: Rebind,
    hint: Option<MappingHint>,
    /// The running build's profile and mapping, for a new build's changes.
    before: Option<(Option<BuildProfile>, BuildMapping)>,
    source_name: String,
    identity: String,
    identifier: String,
    gate_source: String,
    restoring: bool,
}

/// A user's pick that is still loading.
pub(crate) enum Loading {
    /// Out of process, in the background.
    Background(Box<LoadContext>),
    /// In process, waiting for the editor to draw that it loads.
    Queued(Box<Queued>),
}

/// A pick in process and what loading it takes.
pub(crate) struct Queued {
    resolved: Resolved,
    state: StartState,
    context: LoadContext,
    since: Instant,
}

impl Main {
    /// Loads a plugin from a source into slot `id` and swaps it in, at once.
    pub(crate) fn load(
        &mut self,
        shared: &Shared,
        id: SlotId,
        wanted: Wanted<'_>,
        start: Start,
    ) -> Result<(), String> {
        let (resolved, state, context) = self.prepare_load(shared, id, wanted, start)?;
        let slot = self.graph.slot_mut(id).ok_or(NO_SLOT)?;
        let result = slot.load(&resolved, &context.gate_source, state);
        self.finish_load(shared, id, context, result)
    }

    /// Loads the plugin the user picked into slot `id` without holding up the host where
    /// it can (see the module's notes); [`poll_loads`](Self::poll_loads) finishes it.
    /// Errors known at once are returned; later ones land in the slot's `error`.
    pub(crate) fn pick(
        &mut self,
        shared: &Shared,
        id: SlotId,
        wanted: Wanted<'_>,
    ) -> Result<(), String> {
        let (resolved, state, context) = self.prepare_load(shared, id, wanted, Start::Pick)?;
        let slot = self.graph.slot_mut(id).ok_or(NO_SLOT)?;
        if slot.options().isolation == Isolation::InProcess {
            self.set_loading(
                id,
                Loading::Queued(Box::new(Queued {
                    resolved,
                    state,
                    context,
                    since: Instant::now(),
                })),
            );
            return Ok(());
        }
        match slot.begin_load(&resolved, &context.gate_source, state) {
            Ok(true) => {
                self.set_loading(id, Loading::Background(Box::new(context)));
                Ok(())
            }
            Ok(false) => self.finish_load(shared, id, context, Ok(())),
            Err(error) => self.finish_load(shared, id, context, Err(error)),
        }
    }

    fn set_loading(&mut self, id: SlotId, loading: Loading) {
        if let Some(slot) = self.slots.get_mut(&id) {
            slot.loading = Some(loading);
        }
    }

    /// Finishes the picks that have loaded, and starts those that waited for the editor
    /// (call on every main-thread callback).
    pub(crate) fn poll_loads(&mut self, shared: &Shared) {
        let loading: Vec<SlotId> = self
            .slots
            .iter()
            .filter(|(_, slot)| slot.loading.is_some())
            .map(|(id, _)| *id)
            .collect();
        for id in loading {
            self.poll_load(shared, id);
        }
    }

    fn poll_load(&mut self, shared: &Shared, id: SlotId) {
        let Some(rack_slot) = self.slots.get_mut(&id) else {
            return;
        };
        let finished = match rack_slot.loading.take() {
            Some(Loading::Background(context)) => {
                match self.graph.slot_mut(id).map(Slot::poll_load) {
                    Some(Some(result)) => (*context, result),
                    // No slot: it was given up with it.
                    None => return,
                    Some(None) => {
                        rack_slot.loading = Some(Loading::Background(context));
                        return;
                    }
                }
            }
            Some(Loading::Queued(queued)) if queued.since.elapsed() >= DRAW_FIRST => {
                let Queued {
                    resolved,
                    state,
                    context,
                    ..
                } = *queued;
                let Some(slot) = self.graph.slot_mut(id) else {
                    return;
                };
                let result = slot.load(&resolved, &context.gate_source, state);
                (context, result)
            }
            waiting => {
                rack_slot.loading = waiting;
                return;
            }
        };
        let (context, result) = finished;
        if self.finish_load(shared, id, context, result).is_ok() {
            // The pick marked the project changed when it started; what it saves changed
            // again now.
            shared.host_state.mark_dirty();
        }
    }

    /// Gives up a pick still loading into slot `id`: the current plugin stays, with its
    /// editor, and a slot added to the chain for it goes. True when there was one.
    pub(crate) fn cancel_load(&mut self, shared: &Shared, id: SlotId) -> bool {
        if !self.abandon_load(id) {
            return false;
        }
        if self.slots.get(&id).is_some_and(|slot| !slot.is_placed()) {
            self.discard_unplaced(shared, id);
        } else if self.selected == Some(id)
            && let Some((editor, slot)) = self.editor_and_slot()
        {
            editor.plugin_changed(slot, shared);
        }
        true
    }

    /// The pick loading into slot `id`, for the editor: its name, the whole seconds it has
    /// taken, and whether it loads in the background. `null` when none is.
    pub(crate) fn loading_status(&self, id: SlotId) -> Value {
        match self.slots.get(&id).and_then(|slot| slot.loading.as_ref()) {
            None => Value::Null,
            Some(Loading::Background(_)) => self.graph.slot(id).and_then(Slot::loading).map_or(Value::Null, |(plugin, taken)| {
                json!({ "name": plugin.name, "seconds": taken.as_secs(), "background": true })
            }),
            Some(Loading::Queued(queued)) => {
                json!({ "name": queued.resolved.description.name, "seconds": 0, "background": false })
            }
        }
    }

    /// Drops a pick still loading into slot `id`, without touching the editor. True when
    /// there was one.
    pub(super) fn abandon_load(&mut self, id: SlotId) -> bool {
        let Some(loading) = self.slots.get_mut(&id).and_then(|slot| slot.loading.take()) else {
            return false;
        };
        if matches!(loading, Loading::Background(_))
            && let Some(slot) = self.graph.slot_mut(id)
        {
            slot.cancel_load();
        }
        true
    }

    /// Records what went wrong in slot `id`, and returns it.
    fn failed(&mut self, id: SlotId, error: String) -> String {
        if let Some(slot) = self.slots.get_mut(&id) {
            slot.error = Some(error.clone());
        }
        error
    }

    /// Everything before slot `id` loads: the source resolves the plugin, the rack's kind
    /// and the gate's source are checked, the starting state is chosen, and the old
    /// plugin's editor closes (a load takes seconds for some plugins, and the old editor
    /// would show until it ended). A pick still loading is given up.
    fn prepare_load(
        &mut self,
        shared: &Shared,
        id: SlotId,
        wanted: Wanted<'_>,
        start: Start,
    ) -> Result<(Resolved, StartState, LoadContext), String> {
        self.abandon_load(id);
        if self.graph.slot(id).is_none() || !self.slots.contains_key(&id) {
            return Err(NO_SLOT.to_owned());
        }
        // Only a registered source decides what loads: a project names a plugin, never a
        // file to run (see `crate::trust`).
        let (resolved, source_name) = match self.resolve(id, wanted.identifier, wanted.source) {
            Ok(found) => found,
            Err(error) => return Err(self.failed(id, error)),
        };
        let description = &resolved.description;
        let kind = shared.spec.kind;
        if let Some(why) = kind.refusal(&description.name, description.ports.as_ref()) {
            return Err(self.failed(id, why));
        }
        self.place_next_load(id, &resolved.description);
        // A gate sees where the request came from, not what the project claims.
        let gate_source = match start {
            Start::Session(_) => SESSION.to_owned(),
            Start::Pick | Start::Build => source_name.clone(),
        };
        let identity = wanted.identity.unwrap_or(wanted.identifier).to_owned();
        let previous = self.mapping_key(id);
        let same = previous.as_deref() == Some(identity.as_str());
        let restoring = matches!(start, Start::Session(_));
        let rebind = if restoring {
            Rebind::Restored
        } else if same {
            Rebind::NewBuild
        } else {
            Rebind::Swapped { previous }
        };
        let state = match start {
            Start::Session(bytes) => StartState::Bytes(bytes),
            Start::Pick | Start::Build if same => StartState::NewBuild {
                hint: wanted.hint.cloned(),
            },
            Start::Pick | Start::Build => StartState::Fresh,
        };
        let before = (same && !restoring).then(|| {
            let mappings: Vec<_> = self
                .macros
                .mappings()
                .into_iter()
                .filter(|mapping| mapping.slot == id)
                .collect();
            let values = mappings
                .iter()
                .map(|mapping| {
                    self.macros
                        .slot(mapping.index)
                        .map_or(f64::NAN, |m| m.value)
                })
                .collect();
            let mapping = (
                mappings,
                values,
                self.slots
                    .get(&id)
                    .map(|slot| slot.known.clone())
                    .unwrap_or_default(),
            );
            (self.graph.slot(id).and_then(Slot::profile), mapping)
        });
        let copies = self
            .builds_dir()
            .filter(|_| self.is_build_source(&source_name));
        if let Some(slot) = self.graph.slot_mut(id) {
            slot.set_build_copies(copies);
        }
        if self.selected == Some(id)
            && let Some((editor, slot)) = self.editor_and_slot()
        {
            editor.plugin_leaving(slot);
        }
        let context = LoadContext {
            rebind,
            hint: wanted.hint.cloned(),
            before,
            source_name,
            identity,
            identifier: wanted.identifier.to_owned(),
            gate_source,
            restoring,
        };
        Ok((resolved, state, context))
    }

    /// Everything after slot `id` loaded, or failed to.
    fn finish_load(
        &mut self,
        shared: &Shared,
        id: SlotId,
        context: LoadContext,
        result: Result<(), SlotError>,
    ) -> Result<(), String> {
        let LoadContext {
            rebind,
            hint,
            before,
            source_name,
            identity,
            identifier,
            gate_source,
            restoring,
        } = context;
        let (Some(slot), Some(rack_slot)) = (self.graph.slot_mut(id), self.slots.get_mut(&id))
        else {
            return Err(NO_SLOT.to_owned());
        };
        match result {
            Ok(()) => {
                rack_slot.changes = None;
                if let Some((profile, mapping)) = before {
                    let outcome = slot.state_outcome();
                    rack_slot.changes = profile
                        .zip(slot.profile())
                        .map(|(old, new)| {
                            ChangeSummary::between(&old, &new, hint.as_ref(), outcome)
                        })
                        .filter(|summary| !summary.is_same_build());
                    if slot.last_good().is_some() {
                        rack_slot.last_good_macros = Some(mapping);
                    }
                } else {
                    rack_slot.last_good_macros = None;
                }
                rack_slot.error = None;
                // A restored session keeps the binding it saved; anything else binds to
                // what was loaded.
                if !(restoring && rack_slot.binding.bound().is_some()) {
                    rack_slot
                        .binding
                        .loaded(&source_name, &identity, &identifier);
                }
                slot.set_standby(false);
                let rebinding = match rebind {
                    Rebind::NewBuild => Rebinding::NewBuild(hint.as_ref()),
                    Rebind::Restored => Rebinding::Restored,
                    Rebind::Swapped { previous } => Rebinding::Swapped { previous },
                };
                self.place(shared, id);
                self.loaded(shared, id, rebinding);
                Ok(())
            }
            Err(error) => {
                let error = error.to_string();
                rack_slot.error = Some(error.clone());
                if restoring {
                    // Keep the session's identity (a placeholder) for saving.
                    rack_slot.settings.plugin = slot
                        .identity()
                        .map(|(d, version)| PluginIdentity::of(d, version, &gate_source));
                }
                if !rack_slot.is_placed() {
                    // A slot added for this plugin goes with it.
                    self.discard_unplaced(shared, id);
                    self.chain_error = Some(error.clone());
                } else if self.selected == Some(id)
                    && let Some((editor, slot)) = self.editor_and_slot()
                {
                    // The plugin still loaded gets its editor back.
                    editor.plugin_changed(slot, shared);
                }
                Err(error)
            }
        }
    }

    /// After a successful load into slot `id`: macros, names, the recent list, watching,
    /// the editor.
    pub(super) fn loaded(&mut self, shared: &Shared, id: SlotId, rebinding: Rebinding<'_>) {
        self.end_gestures(shared, Some(id));
        if let Some(rack_slot) = self.slots.get_mut(&id) {
            rack_slot.presets.plugin_changed();
        }
        // A plugin that sends notes on (or stops sending them) rewires the events.
        self.rewire();
        let key = self.mapping_key(id);
        let (Some(plugin), Some(rack_slot)) = (
            self.graph.slot(id).and_then(Slot::plugin),
            self.slots.get_mut(&id),
        ) else {
            return;
        };
        let params = plugin.params();
        let current = |param| plugin.param_value(param);
        match rebinding {
            Rebinding::NewBuild(hint) => {
                self.macros.rebind(id, &params, hint);
                self.macros
                    .adopt_new(id, &params, &rack_slot.known, hint, current);
            }
            Rebinding::Restored if self.macros.mappings().iter().any(|m| m.slot == id) => {
                self.macros.rebind(id, &params, None);
            }
            Rebinding::Restored => self.macros.auto_map(id, &params, current),
            Rebinding::Swapped { previous } => {
                if let Some(previous) = previous {
                    self.memory.remember(&previous, id, &self.macros);
                }
                if key.is_some_and(|key| self.memory.recall(&key, id, &mut self.macros)) {
                    self.macros.rebind(id, &params, None);
                } else {
                    self.macros.auto_map(id, &params, current);
                }
            }
        }
        rack_slot.known = params
            .iter()
            .filter(|p| is_mappable(p))
            .map(ParamShape::of)
            .collect();
        let identity = self.graph.slot(id).and_then(|slot| {
            let (description, version) = slot.identity()?;
            Some(PluginIdentity::of(
                description,
                version,
                slot.source().unwrap_or(""),
            ))
        });
        if let Some(identity) = &identity
            && identity.source == self.installed.name()
        {
            self.installed.catalog_mut().picked(&identity.identifier());
        }
        rack_slot.settings.plugin = identity;
        self.sync_macros(shared);
        self.update_watch(id);
        if self.selected == Some(id)
            && let Some((editor, slot)) = self.editor_and_slot()
        {
            editor.plugin_changed(slot, shared);
        }
        shared.host_state.mark_dirty();
    }

    /// Reloads slot `id`'s plugin from its source (a new build, or after a crash), with
    /// its state.
    pub(crate) fn reload(&mut self, shared: &Shared, id: SlotId) -> Result<(), String> {
        let slot = self.graph.slot(id).ok_or("nothing to reload")?;
        let (identifier, source) = match slot.identity() {
            Some((description, _)) => (description.identifier(), slot.source().map(str::to_owned)),
            None => return Err("nothing to reload".into()),
        };
        let hosted = slot.plugin().is_some();
        // A placeholder, or a plugin restored from a project: any source may resolve it.
        let source = source.filter(|name| self.sources(id).any(|s| s.name() == name));
        if !hosted {
            let state = self
                .graph
                .slot_mut(id)
                .map(Slot::plugin_state)
                .unwrap_or_default();
            return self.load(
                shared,
                id,
                Wanted::plugin(&identifier, None),
                Start::Session(state),
            );
        }
        let identity = self
            .slots
            .get(&id)
            .and_then(|slot| slot.binding.bound())
            .map(|bound| bound.identity.clone());
        let wanted = Wanted {
            identity: identity.as_deref(),
            ..Wanted::plugin(&identifier, source.as_deref())
        };
        self.load(shared, id, wanted, Start::Build)
    }

    /// Loads a placeholder's plugin from its saved path into slot `id`: a user's click, and
    /// only for a bundle in a standard plugin folder or one approved here.
    pub(crate) fn load_placeholder_path(
        &mut self,
        shared: &Shared,
        id: SlotId,
    ) -> Result<(), String> {
        let placeholder = self
            .graph
            .slot(id)
            .and_then(Slot::placeholder)
            .cloned()
            .ok_or("no missing plugin")?;
        let path = placeholder.description.path.clone();
        if !self.trust.may_load_path(&path) {
            return Err(format!(
                "{} is outside the plugin folders: install the plugin, or watch its build from the rack's settings",
                path.display()
            ));
        }
        let scanned = self.place_claimed_load(id, &placeholder.description);
        let resolved = Resolved {
            description: scanned
                .clone()
                .unwrap_or_else(|| placeholder.description.clone()),
            version: placeholder.version.clone(),
        };
        let loaded = self
            .graph
            .slot_mut(id)
            .ok_or(NO_SLOT)?
            .load(&resolved, SAVED_FILE, StartState::Bytes(placeholder.state))
            .map_err(|error| error.to_string());
        if let Err(error) = loaded {
            return Err(self.failed(id, error));
        }
        // Approved only as the plugin the scan found there, not on the project's word.
        if scanned.is_some() {
            self.trust.approve_bundle(&path);
        }
        if let Some(slot) = self.slots.get_mut(&id) {
            slot.error = None;
        }
        self.loaded(shared, id, Rebinding::Restored);
        Ok(())
    }

    /// Unloads slot `id`'s plugin, leaving the slot empty; its macros are unmapped, their
    /// mapping remembered for a swap back.
    pub(crate) fn unload(&mut self, shared: &Shared, id: SlotId) {
        self.end_gestures(shared, Some(id));
        self.abandon_load(id);
        self.close_child_editor(id);
        if let Some(key) = self.mapping_key(id) {
            self.memory.remember(&key, id, &self.macros);
        }
        if let Some(rack_slot) = self.slots.get_mut(&id) {
            rack_slot.known.clear();
            rack_slot.binding.unbound();
            rack_slot.settings.plugin = None;
            rack_slot.dev = None;
        }
        if let Some(slot) = self.graph.slot_mut(id) {
            slot.set_standby(false);
            slot.unload();
        }
        self.rewire();
        self.macros.clear_slot(id);
        self.sync_macros(shared);
        if self.selected == Some(id)
            && let Some((editor, slot)) = self.editor_and_slot()
        {
            editor.plugin_changed(slot, shared);
        }
    }
}
