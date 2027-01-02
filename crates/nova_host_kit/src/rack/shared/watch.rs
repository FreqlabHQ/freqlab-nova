//! Watching a development build: the bundle the slot plays, or one the user picked.

use std::path::PathBuf;

use super::{Main, NO_SLOT, Shared, Start, Wanted};
use crate::slot_graph::SlotId;
use crate::source::{PluginSource, WatchedBundleSource};

impl Main {
    /// Turns watching slot `id`'s plugin's bundle on or off.
    pub(crate) fn set_watch(&mut self, id: SlotId, watch: bool) {
        if let Some(slot) = self.slots.get_mut(&id) {
            slot.settings.watch = watch;
        }
        self.update_watch(id);
        if watch {
            // Copy the running build now: the first rebuild overwrites its bundle.
            let copies = self.builds_dir();
            if let Some(slot) = self.graph.slot_mut(id) {
                slot.set_build_copies(copies);
                slot.keep_build();
            }
        }
    }

    /// Watches slot `id`'s plugin's bundle while watching is on.
    pub(super) fn update_watch(&mut self, id: SlotId) {
        let (Some(slot), Some(rack_slot)) = (self.graph.slot(id), self.slots.get_mut(&id)) else {
            return;
        };
        let path = slot.plugin().map(|p| p.description().path.clone());
        if path.as_deref().is_some_and(|path| slot.is_build_copy(path)) {
            // A rolled-back build runs from its copy: keep watching the project's bundle.
            return;
        }
        let wanted = path.filter(|path| rack_slot.settings.watch && !path.as_os_str().is_empty());
        match wanted {
            Some(path) if rack_slot.dev.as_ref().is_none_or(|dev| dev.path() != path) => {
                let helper = slot.options().helper.as_deref();
                rack_slot.dev = Some(WatchedBundleSource::new(path, helper));
            }
            Some(_) => {}
            None => rack_slot.dev = None,
        }
        // The watcher builds what the slot plays, whichever source it was loaded from:
        // the slot follows the watcher's builds from here on.
        if let Some(dev) = &rack_slot.dev {
            rack_slot.binding.rebind(dev.name());
        }
    }

    /// Watches a bundle the user picked (a `nova build` output) and loads it into slot
    /// `id`.
    pub(crate) fn watch_bundle(
        &mut self,
        shared: &Shared,
        id: SlotId,
        path: PathBuf,
    ) -> Result<(), String> {
        let helper = self
            .graph
            .slot(id)
            .ok_or(NO_SLOT)?
            .options()
            .helper
            .as_deref();
        let source = WatchedBundleSource::new(path.clone(), helper);
        if let Some(error) = source.error() {
            return Err(error.to_owned());
        }
        let identifier = source
            .entries()
            .first()
            .map(|entry| entry.entry.identifier.clone())
            .ok_or("the bundle holds no plugin")?;
        let name = source.name().to_owned();
        // The load resolves the plugin through the new source. Until it succeeds nothing
        // else changes: what was watched before comes back, and the bundle isn't approved.
        let rack_slot = self.slots.get_mut(&id).ok_or(NO_SLOT)?;
        let previous = (rack_slot.dev.replace(source), rack_slot.settings.watch);
        rack_slot.settings.watch = true;
        if let Err(error) = self.load(
            shared,
            id,
            Wanted::plugin(&identifier, Some(&name)),
            Start::Pick,
        ) {
            if let Some(rack_slot) = self.slots.get_mut(&id) {
                (rack_slot.dev, rack_slot.settings.watch) = previous;
            }
            return Err(error);
        }
        self.trust.approve_bundle(&path);
        Ok(())
    }
}
