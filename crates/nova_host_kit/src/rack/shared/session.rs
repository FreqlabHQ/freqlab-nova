//! The rack's state: what a session saves, and restoring it (on the main thread).

use std::sync::atomic::Ordering;

use super::{Main, Shared, Start, Wanted};
use crate::macros::MappingMemory;
use crate::plugin::Isolation;
use crate::slot::Slot;
use crate::snapshot::{HostSnapshot, PluginIdentity, RackSnapshot};
use crate::source::WatchedBundleSource;

impl Main {
    /// The rack's state, in the format with room for several slots.
    pub(crate) fn snapshot(&mut self, shared: &Shared) -> RackSnapshot {
        let mut snapshot = RackSnapshot::from(self.single_snapshot(shared));
        let settings = &mut snapshot.settings;
        match self.selected {
            Some(id) => {
                for slot in &mut settings.slots {
                    slot.id = id;
                }
                for mapping in &mut settings.macros {
                    mapping.slot = id;
                }
                settings.selected = Some(id);
            }
            None => {
                settings.slots.clear();
                settings.selected = None;
                snapshot.states.clear();
            }
        }
        snapshot.settings.topology = self.topology.clone();
        snapshot
    }

    fn single_snapshot(&mut self, shared: &Shared) -> HostSnapshot {
        self.take_macro_values(shared);
        let mut settings = self.settings.clone();
        (settings.input_matrix, settings.output_matrix) =
            self.slot().map_or((None, None), |slot| {
                let (input, output) = slot.user_matrices();
                (input.cloned(), output.cloned())
            });
        settings.macros = self.macros.mappings();
        settings.macro_values = self.macros.values();
        settings.remembered = self.memory.entries().to_vec();
        settings.bound = self.binding.bound().cloned();
        settings.bypass = shared.bypass.load(Ordering::Acquire);
        HostSnapshot {
            settings,
            plugin_state: self.slot_mut().map(Slot::plugin_state).unwrap_or_default(),
        }
    }

    pub(crate) fn apply_snapshot(&mut self, shared: &Shared, snapshot: HostSnapshot) {
        let HostSnapshot {
            settings,
            plugin_state,
        } = snapshot;
        self.graph.set_latency_mode(settings.latency);
        if let Some(slot) = self.slot_mut() {
            slot.restore_matrices(
                settings.input_matrix.clone(),
                settings.output_matrix.clone(),
            );
            slot.set_standby(false);
        }
        self.macros
            .restore(&settings.macros, &settings.macro_values);
        self.memory = MappingMemory::from_saved(settings.remembered.clone());
        self.known.clear();
        self.binding.restore(
            settings.bound.clone(),
            settings.plugin.as_ref().map(PluginIdentity::identifier),
        );
        self.binding.pinned = settings.pinned;
        self.binding.auto_follow = settings.auto_follow;
        let identity = settings.plugin.clone();
        // In process only where the user allowed this plugin in process on this machine.
        let isolation = match &identity {
            Some(identity) if self.trust.allows_in_process(&identity.identifier()) => {
                settings.isolation
            }
            _ => Isolation::OutOfProcess,
        };
        shared.publish_values(self.values_generation, || {
            shared.bypass.store(settings.bypass, Ordering::Release);
        });
        if let Some(slot) = self.slot_mut() {
            slot.options_mut().isolation = isolation;
            slot.set_bypassed(shared.bypass.load(Ordering::Acquire));
        }
        let editor_window = settings.editor_window;
        self.settings = settings;
        self.settings.isolation = isolation;
        self.show_editor_window(editor_window);
        self.announce_names = true;
        self.close_child_editor();
        if let Some(slot) = self.slot_mut() {
            slot.unload();
        }
        self.dev = None;
        // A watched build resumes only for a bundle the user chose here.
        if self.settings.watch
            && let Some(identity) = &identity
            && self.trust.is_approved_bundle(&identity.path)
            && let Some(slot) = self.slot()
        {
            let helper = slot.options().helper.as_deref();
            self.dev = Some(WatchedBundleSource::new(identity.path.clone(), helper));
        }
        match identity {
            Some(identity) => {
                let identifier = identity.identifier();
                if let Err(error) = self.load(
                    shared,
                    Wanted::plugin(&identifier, None),
                    Start::Session(plugin_state.clone()),
                ) {
                    log::warn!("rack: {error}");
                    if let Some(slot) = self.slot_mut()
                        && slot.placeholder().is_none()
                    {
                        slot.set_placeholder(Some(crate::slot::Placeholder {
                            description: identity.to_description(),
                            version: identity.version.clone(),
                            state: plugin_state,
                            reason: error,
                        }));
                    }
                    self.settings.plugin = Some(identity);
                    self.sync_macros(shared);
                }
            }
            None => self.sync_macros(shared),
        }
        self.rewire();
        if let Some((editor, slot)) = self.editor_and_slot() {
            editor.plugin_changed(slot, shared);
        }
    }
}
