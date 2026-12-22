/// What a context menu was opened on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContextMenuTarget {
    /// The editor as a whole.
    Global,
    /// The parameter with this ID.
    Param(u32),
}

/// One entry of the plugin's part of a context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextMenuItem {
    /// A command the user can pick.
    Entry {
        /// The text shown for the command.
        label: String,
        /// Passed back to [`PluginContextMenuExtension::perform`].
        action_id: u32,
        /// False greys it out.
        enabled: bool,
        /// Shown with a tick.
        checked: bool,
    },
    /// A dividing line between groups of items.
    Separator,
    /// The items up to the matching [`EndSubmenu`](Self::EndSubmenu) form a submenu.
    BeginSubmenu {
        /// The text of the item that opens the submenu.
        label: String,
    },
    /// Closes the innermost open submenu.
    EndSubmenu,
}

/// Items the plugin adds to the host's context menu for a target (CLAP context-menu's
/// plugin side, VST3 `IContextMenu` items with an `IContextMenuTarget`). The host's own
/// menu comes from [`HostGui::popup_param_menu`](crate::HostGui::popup_param_menu).
pub trait PluginContextMenuExtension: Send + Sync + 'static {
    /// `[main-thread]`
    fn items(&self, target: ContextMenuTarget) -> Vec<ContextMenuItem>;

    /// The user picked the item with `action_id`. False for an unknown action.
    /// `[main-thread]`
    fn perform(&self, target: ContextMenuTarget, action_id: u32) -> bool;
}
