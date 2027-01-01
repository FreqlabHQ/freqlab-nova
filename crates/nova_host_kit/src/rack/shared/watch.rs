//! Watching a development build: the bundle the slot plays, or one the user picked.

use std::path::PathBuf;

use super::{Main, NO_SLOT, Shared, Start, Wanted};
use crate::source::{PluginSource, WatchedBundleSource};

impl Main {
    pub(crate) fn set_watch(&mut self, watch: bool) {
        self.settings.watch = watch;
        self.update_watch();
        if watch {
            // Copy the running build now: the first rebuild overwrites its bundle.
            let copies = self.builds_dir();
            if let Some(slot) = self.slot_mut() {
                slot.set_build_copies(copies);
                slot.keep_build();
            }
        }
    }

    /// Watches the hosted plugin's bundle while watching is on.
    pub(super) fn update_watch(&mut self) {
        // No slot hosts nothing: there is nothing to watch.
        let Some(slot) = self.slot() else {
            self.dev = None;
            return;
        };
        let path = slot.plugin().map(|p| p.description().path.clone());
        if path.as_deref().is_some_and(|path| slot.is_build_copy(path)) {
            // A rolled-back build runs from its copy: keep watching the project's bundle.
            return;
        }
        let wanted = path.filter(|path| self.settings.watch && !path.as_os_str().is_empty());
        match wanted {
            Some(path) if self.dev.as_ref().is_none_or(|dev| dev.path() != path) => {
                let helper = slot.options().helper.as_deref();
                self.dev = Some(WatchedBundleSource::new(path, helper));
            }
            Some(_) => {}
            None => self.dev = None,
        }
        // The watcher builds what the slot plays, whichever source it was loaded from:
        // the slot follows the watcher's builds from here on.
        if let Some(dev) = &self.dev {
            self.binding.rebind(dev.name());
        }
    }

    /// Watches a bundle the user picked (a `nova build` output) and loads it.
    pub(crate) fn watch_bundle(&mut self, shared: &Shared, path: PathBuf) -> Result<(), String> {
        let helper = self.slot().ok_or(NO_SLOT)?.options().helper.as_deref();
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
        let previous = (self.dev.replace(source), self.settings.watch);
        self.settings.watch = true;
        if let Err(error) = self.load(
            shared,
            Wanted::plugin(&identifier, Some(&name)),
            Start::Pick,
        ) {
            (self.dev, self.settings.watch) = previous;
            return Err(error);
        }
        self.trust.approve_bundle(&path);
        Ok(())
    }
}
