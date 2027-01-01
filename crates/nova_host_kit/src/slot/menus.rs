//! The hosted plugin's context menus: the host's own items in them, and a menu the plugin
//! asks the host to show.

use nova_plugin_host::{ContextMenuTarget, HostError, MenuChoice, MenuItem, PopupMenu};

use super::Slot;

impl Slot {
    /// The host's items for the context menus of this plugin and every one the slot loads
    /// after it; picking one is a [`SlotEvent::ContextMenuAction`](super::SlotEvent).
    pub fn set_context_menu_items(&mut self, items: Vec<MenuItem>) {
        self.menu_items = items;
        if let Some(current) = &mut self.current {
            current
                .plugin
                .hosted_mut()
                .set_context_menu_items(&self.menu_items);
        }
    }

    /// The menu to show after a [`SlotEvent::ContextMenu`](super::SlotEvent): the host's
    /// items and the plugin's own.
    pub fn popup_menu(&mut self, target: ContextMenuTarget) -> Option<PopupMenu> {
        self.current
            .as_mut()
            .and_then(|current| current.plugin.hosted_mut().popup_menu(target))
    }

    /// Carries out what the user did with [`popup_menu`](Self::popup_menu)'s menu.
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] without a plugin; the plugin's refusal otherwise.
    pub fn choose_context_menu_item(
        &mut self,
        target: ContextMenuTarget,
        choice: MenuChoice,
    ) -> Result<(), HostError> {
        let current = self
            .current
            .as_mut()
            .ok_or_else(|| HostError::InvalidArgument("no plugin loaded".into()))?;
        current
            .plugin
            .hosted_mut()
            .choose_context_menu_item(target, choice)
    }
}
