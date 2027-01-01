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

use super::{Main, NO_SLOT, Rebinding, SESSION, Shared, Start, Wanted};
use crate::changes::{BuildProfile, ChangeSummary};
use crate::macros::MacroMapping;
use crate::plugin::Isolation;
use crate::rematch::{MappingHint, ParamShape};
use crate::slot::{Slot, SlotError, StartState};
use crate::snapshot::PluginIdentity;
use crate::source::Resolved;

/// How long a pick in process waits before it loads, for the editor to draw that it is
/// loading: the load holds the host's main thread, and the editor's window with it.
pub(super) const DRAW_FIRST: Duration = Duration::from_millis(100);

/// [`Rebinding`], kept until a load finishes.
enum Rebind {
    NewBuild,
    Restored,
    Swapped { previous: Option<String> },
}

/// A running build's macro mapping: the mappings, the macros' values, and the build's
/// mappable parameters.
type Mapping = (Vec<MacroMapping>, Vec<f64>, Vec<ParamShape>);

/// What finishing a load needs from its start.
pub(super) struct LoadContext {
    rebind: Rebind,
    hint: Option<MappingHint>,
    /// The running build's profile and mapping, for a new build's changes.
    before: Option<(Option<BuildProfile>, Mapping)>,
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
    /// Loads a plugin from a source and swaps it in, at once.
    pub(crate) fn load(
        &mut self,
        shared: &Shared,
        wanted: Wanted<'_>,
        start: Start,
    ) -> Result<(), String> {
        let (resolved, state, context) = self.prepare_load(shared, wanted, start)?;
        let slot = self.slot_mut().ok_or(NO_SLOT)?;
        let result = slot.load(&resolved, &context.gate_source, state);
        self.finish_load(shared, context, result)
    }

    /// Loads the plugin the user picked without holding up the host where it can (see the
    /// module's notes); [`poll_load`](Self::poll_load) finishes it. Errors known at once
    /// are returned; later ones land in [`Main::error`].
    pub(crate) fn pick(&mut self, shared: &Shared, wanted: Wanted<'_>) -> Result<(), String> {
        let (resolved, state, context) = self.prepare_load(shared, wanted, Start::Pick)?;
        let slot = self.slot_mut().ok_or(NO_SLOT)?;
        if slot.options().isolation == Isolation::InProcess {
            self.loading = Some(Loading::Queued(Box::new(Queued {
                resolved,
                state,
                context,
                since: Instant::now(),
            })));
            return Ok(());
        }
        match slot.begin_load(&resolved, &context.gate_source, state) {
            Ok(true) => {
                self.loading = Some(Loading::Background(Box::new(context)));
                Ok(())
            }
            Ok(false) => self.finish_load(shared, context, Ok(())),
            Err(error) => self.finish_load(shared, context, Err(error)),
        }
    }

    /// Finishes a pick that has loaded, or starts one that waited for the editor (call on
    /// every main-thread callback).
    pub(crate) fn poll_load(&mut self, shared: &Shared) {
        let finished = match self.loading.take() {
            Some(Loading::Background(context)) => match self.slot_mut().map(Slot::poll_load) {
                Some(Some(result)) => (*context, result),
                // No slot: it was given up with it.
                None => return,
                Some(None) => {
                    self.loading = Some(Loading::Background(context));
                    return;
                }
            },
            Some(Loading::Queued(queued)) if queued.since.elapsed() >= DRAW_FIRST => {
                let Queued {
                    resolved,
                    state,
                    context,
                    ..
                } = *queued;
                let Some(slot) = self.slot_mut() else {
                    return;
                };
                let result = slot.load(&resolved, &context.gate_source, state);
                (context, result)
            }
            waiting => {
                self.loading = waiting;
                return;
            }
        };
        let (context, result) = finished;
        if self.finish_load(shared, context, result).is_ok() {
            // The pick marked the project changed when it started; what it saves changed
            // again now.
            shared.host_state.mark_dirty();
        }
    }

    /// Gives up a pick still loading: the current plugin stays, with its editor. True
    /// when there was one.
    pub(crate) fn cancel_load(&mut self, shared: &Shared) -> bool {
        if !self.abandon_load() {
            return false;
        }
        if let Some((editor, slot)) = self.editor_and_slot() {
            editor.plugin_changed(slot, shared);
        }
        true
    }

    /// The pick loading, for the editor: its name, the whole seconds it has taken, and
    /// whether it loads in the background. `null` when none is.
    pub(crate) fn loading_status(&self) -> Value {
        match &self.loading {
            None => Value::Null,
            Some(Loading::Background(_)) => self.slot().and_then(Slot::loading).map_or(Value::Null, |(plugin, taken)| {
                json!({ "name": plugin.name, "seconds": taken.as_secs(), "background": true })
            }),
            Some(Loading::Queued(queued)) => {
                json!({ "name": queued.resolved.description.name, "seconds": 0, "background": false })
            }
        }
    }

    /// Drops a pick still loading, without touching the editor. True when there was one.
    pub(super) fn abandon_load(&mut self) -> bool {
        let Some(loading) = self.loading.take() else {
            return false;
        };
        if matches!(loading, Loading::Background(_))
            && let Some(slot) = self.slot_mut()
        {
            slot.cancel_load();
        }
        true
    }

    /// Everything before the slot loads: the source resolves the plugin, the rack's kind
    /// and the gate's source are checked, the starting state is chosen, and the old
    /// plugin's editor closes (a load takes seconds for some plugins, and the old editor
    /// would show until it ended). A pick still loading is given up.
    fn prepare_load(
        &mut self,
        shared: &Shared,
        wanted: Wanted<'_>,
        start: Start,
    ) -> Result<(Resolved, StartState, LoadContext), String> {
        self.abandon_load();
        if self.slot().is_none() {
            self.error = Some(NO_SLOT.to_owned());
            return Err(NO_SLOT.to_owned());
        }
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
        self.place_next_load(&resolved.description);
        // A gate sees where the request came from, not what the project claims.
        let gate_source = match start {
            Start::Session(_) => SESSION.to_owned(),
            Start::Pick | Start::Build => source_name.clone(),
        };
        let identity = wanted.identity.unwrap_or(wanted.identifier).to_owned();
        let previous = self.mapping_key();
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
            let mapping = (
                self.macros.mappings(),
                self.macros.values(),
                self.known.clone(),
            );
            (self.slot().and_then(Slot::profile), mapping)
        });
        let copies = self
            .builds_dir()
            .filter(|_| self.is_build_source(&source_name));
        if let Some(slot) = self.slot_mut() {
            slot.set_build_copies(copies);
        }
        if let Some((editor, slot)) = self.editor_and_slot() {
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

    /// Everything after the slot loaded, or failed to.
    fn finish_load(
        &mut self,
        shared: &Shared,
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
        match result {
            Ok(()) => {
                self.changes = None;
                if let Some((profile, mapping)) = before
                    && let Some(slot) = self.slot()
                {
                    let outcome = slot.state_outcome();
                    let rolls_back = slot.last_good().is_some();
                    self.changes = profile
                        .zip(slot.profile())
                        .map(|(old, new)| {
                            ChangeSummary::between(&old, &new, hint.as_ref(), outcome)
                        })
                        .filter(|summary| !summary.is_same_build());
                    if rolls_back {
                        self.last_good_macros = Some(mapping);
                    }
                } else {
                    self.last_good_macros = None;
                }
                self.error = None;
                // A restored session keeps the binding it saved; anything else binds to
                // what was loaded.
                if !(restoring && self.binding.bound().is_some()) {
                    self.binding.loaded(&source_name, &identity, &identifier);
                }
                if let Some(slot) = self.slot_mut() {
                    slot.set_standby(false);
                }
                let rebinding = match rebind {
                    Rebind::NewBuild => Rebinding::NewBuild(hint.as_ref()),
                    Rebind::Restored => Rebinding::Restored,
                    Rebind::Swapped { previous } => Rebinding::Swapped { previous },
                };
                self.loaded(shared, rebinding);
                Ok(())
            }
            Err(error) => {
                let error = error.to_string();
                self.error = Some(error.clone());
                // The plugin still loaded gets its editor back.
                if let Some((editor, slot)) = self.editor_and_slot() {
                    editor.plugin_changed(slot, shared);
                }
                if restoring {
                    // Keep the session's identity (a placeholder) for saving.
                    self.settings.plugin = self
                        .slot()
                        .and_then(Slot::identity)
                        .map(|(d, version)| PluginIdentity::of(d, version, &gate_source));
                }
                Err(error)
            }
        }
    }
}
