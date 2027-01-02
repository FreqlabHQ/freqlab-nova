//! Where the hosted plugins run and where the selected one's editor shows (on the main
//! thread).

use nova_plugin_host::PluginDescription;

use super::{Main, NO_SLOT, Shared};
use crate::plugin::{EditorWindow, Isolation};
use crate::slot::Slot;
use crate::slot_graph::SlotId;

impl Main {
    /// Where `plugin` runs when the product's hosting policy decides it.
    pub(crate) fn decided_isolation(&self, plugin: &PluginDescription) -> Option<Isolation> {
        self.hosting.as_ref()?.isolation(plugin)
    }

    /// Where `plugin` runs in slot `id`: as the product's policy decides, or as the user
    /// chose for the slot. In a rack whose editor can reach the network, in process only
    /// for a plugin the local user allowed in process on this machine: the script may have
    /// asked for the load, and it doesn't stand for the user's choice.
    fn isolation_for(&self, id: SlotId, plugin: &PluginDescription) -> Isolation {
        if let Some(decided) = self.decided_isolation(plugin) {
            return decided;
        }
        let chosen = self
            .slots
            .get(&id)
            .map_or(self.settings.isolation, |slot| slot.settings.isolation);
        if self.online
            && chosen == Isolation::InProcess
            && !self.trust.allows_in_process(&plugin.identifier())
        {
            return Isolation::OutOfProcess;
        }
        chosen
    }

    /// Sets where slot `id`'s next load of `plugin` runs. Every load the rack makes goes
    /// through here first, so none escapes the product's policy.
    pub(super) fn place_next_load(&mut self, id: SlotId, plugin: &PluginDescription) {
        let isolation = self.isolation_for(id, plugin);
        if let Some(slot) = self.graph.slot_mut(id) {
            slot.options_mut().isolation = isolation;
        }
    }

    /// [`place_next_load`](Self::place_next_load) for a plugin only a project describes (a
    /// placeholder's saved file). The description is the project's claim: when the scanned
    /// plugin list has that plugin at that path, its scanned description is placed and
    /// returned, to load in the claim's stead; otherwise the plugin runs out of process,
    /// whatever the policy or the session's setting would allow a plugin with that
    /// identifier, and `None` says the claim wasn't backed.
    pub(super) fn place_claimed_load(
        &mut self,
        id: SlotId,
        claimed: &PluginDescription,
    ) -> Option<PluginDescription> {
        let identifier = claimed.identifier();
        let scanned = self
            .installed
            .catalog()
            .plugins()
            .iter()
            .find(|plugin| plugin.path == claimed.path && plugin.identifier() == identifier)
            .cloned();
        match &scanned {
            Some(plugin) => self.place_next_load(id, plugin),
            None => {
                if let Some(slot) = self.graph.slot_mut(id) {
                    slot.options_mut().isolation = Isolation::OutOfProcess;
                }
            }
        }
        scanned
    }

    /// Whether the user may choose where slot `id`'s plugin runs.
    pub(crate) fn isolation_is_a_choice(&self, id: SlotId) -> bool {
        self.graph
            .slot(id)
            .and_then(Slot::identity)
            .is_none_or(|(plugin, _)| self.decided_isolation(plugin).is_none())
    }

    /// Whether the user may choose where an editor that can't embed shows.
    pub(crate) fn editor_window_is_a_choice(&self) -> bool {
        self.hosting
            .as_ref()
            .is_none_or(|policy| policy.editor_window().is_none())
    }

    /// Hosts slot `id`'s plugin in the other isolation mode (reloaded with its state),
    /// unless the product's policy decides where it runs.
    pub(crate) fn set_isolation(
        &mut self,
        shared: &Shared,
        id: SlotId,
        isolation: Isolation,
    ) -> Result<(), String> {
        if !self.isolation_is_a_choice(id) {
            return Err(format!(
                "{} decides where this plugin runs",
                shared.spec.name
            ));
        }
        let rack_slot = self.slots.get_mut(&id).ok_or(NO_SLOT)?;
        let previous = std::mem::replace(&mut rack_slot.settings.isolation, isolation);
        let Some(slot) = self.graph.slot_mut(id) else {
            return Ok(());
        };
        let was = std::mem::replace(&mut slot.options_mut().isolation, isolation);
        if slot.plugin().is_some()
            && let Err(error) = self.reload(shared, id)
        {
            // The plugin still runs as it did: the setting says so.
            if let Some(rack_slot) = self.slots.get_mut(&id) {
                rack_slot.settings.isolation = previous;
            }
            if let Some(slot) = self.graph.slot_mut(id) {
                slot.options_mut().isolation = was;
            }
            return Err(error);
        }
        // The user's choice, remembered on this machine for this plugin (a project can't
        // make it).
        let identifier = self
            .graph
            .slot(id)
            .and_then(Slot::identity)
            .map(|(description, _)| description.identifier());
        if let Some(identifier) = identifier {
            self.trust
                .set_in_process(&identifier, isolation == Isolation::InProcess);
        }
        Ok(())
    }

    /// Shows the hosted editor in the rack's window (embedded, or kept over it when it can't
    /// be) or in a window of its own, at once if one is open, unless the product's policy
    /// decides where it shows.
    pub(crate) fn set_editor_window(
        &mut self,
        shared: &Shared,
        mode: EditorWindow,
    ) -> Result<(), String> {
        if !self.editor_window_is_a_choice() {
            return Err(format!(
                "{} decides where plugin windows show",
                shared.spec.name
            ));
        }
        self.show_editor_window(shared, mode);
        Ok(())
    }

    /// Shows the hosted editor as `mode` says, or as the product's policy decides (a
    /// session restoring its choice).
    pub(super) fn show_editor_window(&mut self, shared: &Shared, mode: EditorWindow) {
        let mode = self
            .hosting
            .as_ref()
            .and_then(|policy| policy.editor_window())
            .unwrap_or(mode);
        self.settings.editor_window = mode;
        if let Some((editor, slot)) = self.editor_and_slot() {
            editor.set_window_mode(slot, shared, mode);
        }
    }

    /// Moves an attached floating editor with the rack's window (the follow timer's call;
    /// on Linux an editor out of process embeds, so none floats).
    #[cfg(any(target_os = "macos", windows))]
    pub(crate) fn follow_floating_editor(&mut self) {
        if let Some((editor, slot)) = self.editor_and_slot() {
            editor.follow(slot);
        }
    }

    /// Closes slot `id`'s plugin's editor.
    pub(super) fn close_child_editor(&mut self, id: SlotId) {
        if let Some(plugin) = self.graph.slot_mut(id).and_then(Slot::plugin_mut) {
            plugin.close_editor();
        }
    }

    pub(crate) fn close_editor(&mut self) {
        self.bypass_box = None;
        if let Some(mut editor) = self.editor.take()
            && let Some(at) = editor.close(self.slot_mut())
        {
            self.separate_at = Some(at);
        }
    }
}
