//! The rack following its sources: each source's events through the binding, the user's
//! answers to standby and offers, and the builds kept to roll back to.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{Main, NO_SLOT, Rebinding, Shared, Start, Wanted};
use crate::binding::{Decision, Follow};
use crate::changes::ChangeSummary;
use crate::source::PluginSource;

/// How long after a build arrives the slot shows as reloading: the crossfade, and a moment
/// for the user to see it happened.
const RELOAD_SHOWN: Duration = Duration::from_millis(600);

impl Main {
    /// Where copies of builds are kept for a rollback: in this process's folder, beside
    /// the copies in-process loads are made from.
    pub(super) fn builds_dir(&self) -> Option<PathBuf> {
        self.slot()?
            .options()
            .shadow_dir
            .as_ref()
            .map(|dir| dir.join("builds"))
    }
    /// Whether plugins from the source named `name` are builds a newer one may replace
    /// (a watched bundle, a product's source), not installed plugins.
    pub(super) fn is_build_source(&self, name: &str) -> bool {
        self.dev.as_ref().is_some_and(|dev| dev.name() == name)
            || self.extra.iter().any(|source| source.name() == name)
    }
    /// Loads the last build that worked again, with its state and mapping.
    pub(crate) fn roll_back(&mut self, shared: &Shared) -> Result<(), String> {
        let slot = self.slot().ok_or(NO_SLOT)?;
        let before = slot.profile();
        if let Some(good) = slot.last_good() {
            let plugin = good.resolved.description.clone();
            // A build that came from a saved file is checked as that load was.
            if good.source == super::SAVED_FILE {
                self.place_claimed_load(&plugin);
            } else {
                self.place_next_load(&plugin);
            }
        }
        self.slot_mut()
            .ok_or(NO_SLOT)?
            .roll_back()
            .map_err(|error| error.to_string())
            .inspect_err(|error| self.error = Some(error.clone()))?;
        self.error = None;
        if let Some((mappings, values, known)) = self.last_good_macros.take() {
            self.macros.restore(&mappings, &values);
            self.known = known;
        }
        if let Some(slot) = self.slot_mut() {
            slot.set_standby(false);
        }
        self.loaded(shared, Rebinding::Restored);
        self.changes = self.slot().and_then(|slot| {
            let outcome = slot.state_outcome();
            before
                .zip(slot.profile())
                .map(|(old, new)| ChangeSummary::between(&old, &new, None, outcome))
        });
        Ok(())
    }

    /// Every source's events, through the binding.
    pub(super) fn poll_sources(&mut self, shared: &Shared) {
        self.installed.poll();
        let mut events = Vec::new();
        if let Some(dev) = self.dev.as_mut() {
            let name = dev.name().to_owned();
            events.extend(dev.poll().into_iter().map(|event| (name.clone(), event)));
        }
        for source in &mut self.extra {
            let name = source.name().to_owned();
            events.extend(source.poll().into_iter().map(|event| (name.clone(), event)));
        }
        for (source, event) in events {
            let decision = self.binding.on_event(&source, &event);
            self.decided(shared, decision);
        }
    }

    fn decided(&mut self, shared: &Shared, decision: Decision) {
        match decision {
            Decision::Ignore | Decision::Offered => {}
            Decision::StandbyChanged => {
                let standby = self.binding.standby().is_some();
                if let Some(slot) = self.slot_mut() {
                    slot.set_standby(standby);
                }
            }
            Decision::Failed(reason) => self.error = Some(reason),
            Decision::Load(follow) => {
                if let Err(error) = self.follow(shared, follow) {
                    log::warn!("rack: {error}");
                }
            }
        }
    }

    /// Loads what the binding follows: a build of the bound identity with its state, or
    /// another identity afresh (or from its remembered mapping).
    fn follow(&mut self, shared: &Shared, follow: Follow) -> Result<(), String> {
        self.reloading_until = Some(Instant::now() + RELOAD_SHOWN);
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
        self.load(shared, wanted, start)
    }

    /// The user's answer to standby or an offer: follow the source.
    pub(crate) fn follow_source(&mut self, shared: &Shared) -> Result<(), String> {
        match self.binding.follow() {
            Some(follow) => self.follow(shared, follow),
            // Nothing else on offer: keep waiting for the bound identity.
            None => Ok(()),
        }
    }

    /// The user's answer to standby or an offer: stay with the current build.
    pub(crate) fn stay(&mut self) {
        self.binding.stay();
        if let Some(slot) = self.slot_mut() {
            slot.set_standby(false);
        }
    }
}
