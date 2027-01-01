//! The rack's state: what a session saves, and restoring it (on the main thread).

use std::sync::atomic::Ordering;

use super::{Main, Shared, Start, Wanted};
use crate::macros::MappingMemory;
use crate::plugin::Isolation;
use crate::snapshot::{HostSnapshot, PluginIdentity};
use crate::source::WatchedBundleSource;

impl Main {
    pub(crate) fn snapshot(&mut self, shared: &Shared) -> HostSnapshot {
        self.take_macro_values(shared);
        let (input, output) = self.slot.user_matrices();
        let mut settings = self.settings.clone();
        settings.input_matrix = input.cloned();
        settings.output_matrix = output.cloned();
        settings.macros = self.macros.mappings();
        settings.macro_values = self.macros.values();
        settings.remembered = self.memory.entries().to_vec();
        settings.bound = self.binding.bound().cloned();
        settings.bypass = shared.bypass.load(Ordering::Acquire);
        HostSnapshot {
            settings,
            plugin_state: self.slot.plugin_state(),
        }
    }

    pub(crate) fn apply_snapshot(&mut self, shared: &Shared, snapshot: HostSnapshot) {
        let HostSnapshot {
            settings,
            plugin_state,
        } = snapshot;
        self.slot.set_latency_mode(settings.latency);
        self.slot.restore_matrices(
            settings.input_matrix.clone(),
            settings.output_matrix.clone(),
        );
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
        self.slot.set_standby(false);
        let identity = settings.plugin.clone();
        // In process only where the user allowed this plugin in process on this machine.
        let isolation = match &identity {
            Some(identity) if self.trust.allows_in_process(&identity.identifier()) => {
                settings.isolation
            }
            _ => Isolation::OutOfProcess,
        };
        self.slot.options_mut().isolation = isolation;
        shared.publish_values(self.values_generation, || {
            shared.bypass.store(settings.bypass, Ordering::Release);
        });
        self.slot
            .set_bypassed(shared.bypass.load(Ordering::Acquire));
        let editor_window = settings.editor_window;
        self.settings = settings;
        self.settings.isolation = isolation;
        self.show_editor_window(editor_window);
        self.announce_names = true;
        self.close_child_editor();
        self.slot.unload();
        self.dev = None;
        // A watched build resumes only for a bundle the user chose here.
        if self.settings.watch
            && let Some(identity) = &identity
            && self.trust.is_approved_bundle(&identity.path)
        {
            let helper = self.slot.options().helper.as_deref();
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
                    if self.slot.placeholder().is_none() {
                        self.slot.set_placeholder(Some(crate::slot::Placeholder {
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
        if let Some(editor) = self.editor.as_mut() {
            editor.plugin_changed(&mut self.slot, shared);
        }
    }
}
