//! Where the hosted plugin runs and where its editor shows (on the main thread).

use super::{Main, Shared};
use crate::plugin::{EditorWindow, Isolation};

impl Main {
    /// Hosts the plugin in the other isolation mode (reloaded with its state).
    pub(crate) fn set_isolation(
        &mut self,
        shared: &Shared,
        isolation: Isolation,
    ) -> Result<(), String> {
        let previous = (self.settings.isolation, self.slot.options().isolation);
        self.settings.isolation = isolation;
        self.slot.options_mut().isolation = isolation;
        if self.slot.plugin().is_some()
            && let Err(error) = self.reload(shared)
        {
            // The plugin still runs as it did: the setting says so.
            (self.settings.isolation, self.slot.options_mut().isolation) = previous;
            return Err(error);
        }
        // The user's choice, remembered on this machine for this plugin (a project can't
        // make it).
        if let Some((description, _)) = self.slot.identity() {
            let identifier = description.identifier();
            self.trust
                .set_in_process(&identifier, isolation == Isolation::InProcess);
        }
        Ok(())
    }

    /// Shows an editor that can't be embedded over the rack or in a window of its own, at
    /// once if one is open.
    pub(crate) fn set_editor_window(&mut self, mode: EditorWindow) {
        self.settings.editor_window = mode;
        if let Some(editor) = self.editor.as_mut() {
            editor.set_window_mode(&mut self.slot, mode);
        }
    }

    /// Moves an attached floating editor with the rack's window (the follow timer's call).
    pub(crate) fn follow_floating_editor(&mut self) {
        if let Some(editor) = self.editor.as_mut() {
            editor.follow(&mut self.slot);
        }
    }

    pub(super) fn close_child_editor(&mut self) {
        if let Some(plugin) = self.slot.plugin_mut() {
            plugin.close_editor();
        }
    }

    pub(crate) fn close_editor(&mut self) {
        self.bypass_box = None;
        if let Some(mut editor) = self.editor.take()
            && let Some(at) = editor.close(&mut self.slot)
        {
            self.separate_at = Some(at);
        }
    }
}
