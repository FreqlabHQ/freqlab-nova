//! The rack following its sources: each source's events through the binding, the user's
//! answers to standby and offers, and the builds kept to roll back to.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{Main, NO_SLOT, Rebinding, Shared, Start, Wanted};
use crate::binding::{Decision, Follow};
use crate::changes::ChangeSummary;
use crate::slot_graph::SlotId;
use crate::source::PluginSource;

/// How long after a build arrives the slot shows as reloading: the crossfade, and a moment
/// for the user to see it happened.
const RELOAD_SHOWN: Duration = Duration::from_millis(600);

impl Main {
    /// Where copies of builds are kept for a rollback: in this process's folder, beside
    /// the copies in-process loads are made from.
    pub(super) fn builds_dir(&self) -> Option<PathBuf> {
        self.template
            .options
            .shadow_dir
            .as_ref()
            .map(|dir| dir.join("builds"))
    }

    /// Whether plugins from the source named `name` are builds a newer one may replace
    /// (a watched bundle, a product's source), not installed plugins.
    pub(super) fn is_build_source(&self, name: &str) -> bool {
        self.slots
            .values()
            .filter_map(|slot| slot.dev.as_ref())
            .any(|dev| dev.name() == name)
            || self.extra.iter().any(|source| source.name() == name)
    }

    /// Loads the last build that worked again into slot `id`, with its state and mapping.
    pub(crate) fn roll_back(&mut self, shared: &Shared, id: SlotId) -> Result<(), String> {
        let slot = self.graph.slot(id).ok_or(NO_SLOT)?;
        let before = slot.profile();
        if let Some(good) = slot.last_good() {
            let plugin = good.resolved.description.clone();
            // A build that came from a saved file is checked as that load was.
            if good.source == super::SAVED_FILE {
                self.place_claimed_load(id, &plugin);
            } else {
                self.place_next_load(id, &plugin);
            }
        }
        let rolled = self
            .graph
            .slot_mut(id)
            .ok_or(NO_SLOT)?
            .roll_back()
            .map_err(|error| error.to_string());
        let rack_slot = self.slots.get_mut(&id).ok_or(NO_SLOT)?;
        if let Err(error) = rolled {
            rack_slot.error = Some(error.clone());
            return Err(error);
        }
        rack_slot.error = None;
        if let Some((mappings, values, known)) = rack_slot.last_good_macros.take() {
            self.macros.restore_slot(id, &mappings, &values);
            rack_slot.known = known;
        }
        if let Some(slot) = self.graph.slot_mut(id) {
            slot.set_standby(false);
        }
        self.loaded(shared, id, Rebinding::Restored);
        let changes = self.graph.slot(id).and_then(|slot| {
            let outcome = slot.state_outcome();
            before
                .zip(slot.profile())
                .map(|(old, new)| ChangeSummary::between(&old, &new, None, outcome))
        });
        if let Some(rack_slot) = self.slots.get_mut(&id) {
            rack_slot.changes = changes;
        }
        Ok(())
    }

    /// Every source's events, through each slot's binding: a slot's watched build reaches
    /// that slot, the product's sources every slot.
    pub(super) fn poll_sources(&mut self, shared: &Shared) {
        self.installed.poll();
        let mut events = Vec::new();
        for (id, slot) in &mut self.slots {
            if let Some(dev) = slot.dev.as_mut() {
                let name = dev.name().to_owned();
                events.extend(
                    dev.poll()
                        .into_iter()
                        .map(|event| (Some(*id), name.clone(), event)),
                );
            }
        }
        for source in &mut self.extra {
            let name = source.name().to_owned();
            events.extend(
                source
                    .poll()
                    .into_iter()
                    .map(|event| (None, name.clone(), event)),
            );
        }
        let ids: Vec<SlotId> = self.slots.keys().copied().collect();
        for (to, source, event) in events {
            for &id in ids.iter().filter(|id| to.is_none_or(|to| to == **id)) {
                let Some(slot) = self.slots.get_mut(&id) else {
                    continue;
                };
                let decision = slot.binding.on_event(&source, &event);
                self.decided(shared, id, decision);
            }
        }
    }

    fn decided(&mut self, shared: &Shared, id: SlotId, decision: Decision) {
        match decision {
            Decision::Ignore | Decision::Offered => {}
            Decision::StandbyChanged => {
                let standby = self
                    .slots
                    .get(&id)
                    .is_some_and(|slot| slot.binding.standby().is_some());
                if let Some(slot) = self.graph.slot_mut(id) {
                    slot.set_standby(standby);
                }
            }
            Decision::Failed(reason) => {
                if let Some(slot) = self.slots.get_mut(&id) {
                    slot.error = Some(reason);
                }
            }
            Decision::Load(follow) => {
                if let Err(error) = self.follow(shared, id, follow) {
                    log::warn!("rack: {id}: {error}");
                }
            }
        }
    }

    /// Loads what slot `id`'s binding follows: a build of the bound identity with its
    /// state, or another identity afresh (or from its remembered mapping).
    fn follow(&mut self, shared: &Shared, id: SlotId, follow: Follow) -> Result<(), String> {
        if let Some(slot) = self.slots.get_mut(&id) {
            slot.reloading_until = Some(Instant::now() + RELOAD_SHOWN);
        }
        let wanted = Wanted {
            identifier: &follow.identifier,
            source: Some(&follow.source),
            identity: Some(&follow.identity),
            hint: follow.hint.as_ref(),
        };
        let start = if follow.same_identity {
            Start::Build
        } else {
            Start::Pick
        };
        self.load(shared, id, wanted, start)
    }

    /// The user's answer to standby or an offer in slot `id`: follow the source.
    pub(crate) fn follow_source(&mut self, shared: &Shared, id: SlotId) -> Result<(), String> {
        match self
            .slots
            .get_mut(&id)
            .and_then(|slot| slot.binding.follow())
        {
            Some(follow) => self.follow(shared, id, follow),
            // Nothing else on offer: keep waiting for the bound identity.
            None => Ok(()),
        }
    }

    /// The user's answer to standby or an offer in slot `id`: stay with the current build.
    pub(crate) fn stay(&mut self, id: SlotId) {
        if let Some(slot) = self.slots.get_mut(&id) {
            slot.binding.stay();
        }
        if let Some(slot) = self.graph.slot_mut(id) {
            slot.set_standby(false);
        }
    }
}
