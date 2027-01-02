//! The CLAP context-menu extension, both ways: the plugin's own menu items for the host to
//! show, the host's items for a plugin that builds its own menu, and running an action.

use std::ffi::c_void;

use crate::error::{HostError, accepted};
use crate::instance::ClapInstance;
use crate::strings::text;

/// An item of a context menu: a plugin's own, or the host's for a plugin to show.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum MenuItem {
    /// A plain item that runs an action.
    Entry {
        /// The text shown.
        label: String,
        /// Whether it can be picked (shown greyed out otherwise).
        enabled: bool,
        /// The action ID to pass back when it's picked.
        action: u32,
    },
    /// An item with a check mark that runs an action.
    Check {
        /// The text shown.
        label: String,
        /// Whether it can be picked (shown greyed out otherwise).
        enabled: bool,
        /// Whether the check mark is shown.
        checked: bool,
        /// The action ID to pass back when it's picked.
        action: u32,
    },
    /// A dividing line.
    Separator,
    /// A nested menu.
    Submenu {
        /// The submenu's label.
        label: String,
        /// Whether it can be opened.
        enabled: bool,
        /// Its items, in order.
        items: Vec<MenuItem>,
    },
    /// A heading that can't be picked.
    Title {
        /// The text shown.
        title: String,
        /// Whether it's shown enabled.
        enabled: bool,
    },
}

/// A context menu a plugin asked the host to show
/// ([`HostRequest::ContextMenu`](crate::HostRequest::ContextMenu)): the host's items and
/// the plugin's own, which the host shows together (its own first, as hosts do).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PopupMenu {
    /// What the menu is for.
    pub target: crate::ContextMenuTarget,
    /// The host's items (see [`HostedPlugin::set_context_menu_items`]).
    ///
    /// [`HostedPlugin::set_context_menu_items`]: crate::HostedPlugin::set_context_menu_items
    pub host: Vec<MenuItem>,
    /// The plugin's own items.
    pub plugin: Vec<MenuItem>,
}

/// What the user did with a [`PopupMenu`]. Actions are the items' as the menu gives them
/// (a format may number a menu's items its own way); a host item then comes back from
/// `poll` with the host's own action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum MenuChoice {
    /// Picked one of the host's items: its action.
    Host(u32),
    /// Picked one of the plugin's items: its action.
    Plugin(u32),
    /// Closed the menu without picking anything.
    Dismissed,
}

/// Builds the menu tree as the plugin adds items: one list per open submenu.
struct MenuCollector {
    open: Vec<(String, bool, Vec<MenuItem>)>,
}

unsafe extern "C" fn menu_add(
    builder: *const clap_sys::ext::context_menu::clap_context_menu_builder,
    kind: u32,
    data: *const c_void,
) -> bool {
    use clap_sys::ext::context_menu::*;
    // SAFETY: the builder this module made; ctx is its collector.
    let Some(collector) = (unsafe { builder.as_ref() })
        .and_then(|builder| unsafe { (builder.ctx as *mut MenuCollector).as_mut() })
    else {
        return false;
    };
    let item = match kind {
        CLAP_CONTEXT_MENU_ITEM_ENTRY => {
            // SAFETY: `kind` says `data` points at this struct, which the plugin keeps valid for
            // the call; null is refused.
            match unsafe { (data as *const clap_context_menu_entry).as_ref() } {
                Some(entry) => MenuItem::Entry {
                    label: text(entry.label),
                    enabled: entry.is_enabled,
                    action: entry.action_id,
                },
                None => return false,
            }
        }
        CLAP_CONTEXT_MENU_ITEM_CHECK_ENTRY => {
            // SAFETY: `kind` says `data` points at this struct, which the plugin keeps valid for
            // the call; null is refused.
            match unsafe { (data as *const clap_context_menu_check_entry).as_ref() } {
                Some(entry) => MenuItem::Check {
                    label: text(entry.label),
                    enabled: entry.is_enabled,
                    checked: entry.is_checked,
                    action: entry.action_id,
                },
                None => return false,
            }
        }
        CLAP_CONTEXT_MENU_ITEM_SEPARATOR => MenuItem::Separator,
        CLAP_CONTEXT_MENU_ITEM_TITLE => {
            // SAFETY: `kind` says `data` points at this struct, which the plugin keeps valid for
            // the call; null is refused.
            match unsafe { (data as *const clap_context_menu_item_title).as_ref() } {
                Some(title) => MenuItem::Title {
                    title: text(title.title),
                    enabled: title.is_enabled,
                },
                None => return false,
            }
        }
        CLAP_CONTEXT_MENU_ITEM_BEGIN_SUBMENU => {
            // SAFETY: `kind` says `data` points at this struct, which the plugin keeps valid for
            // the call; null is refused.
            let Some(submenu) = (unsafe { (data as *const clap_context_menu_submenu).as_ref() })
            else {
                return false;
            };
            if collector.open.len() >= 16 {
                return false;
            }
            collector
                .open
                .push((text(submenu.label), submenu.is_enabled, Vec::new()));
            return true;
        }
        CLAP_CONTEXT_MENU_ITEM_END_SUBMENU => {
            if collector.open.len() < 2 {
                return false;
            }
            let (label, enabled, items) = collector.open.pop().unwrap_or_default();
            MenuItem::Submenu {
                label,
                enabled,
                items,
            }
        }
        _ => return false,
    };
    match collector.open.last_mut() {
        Some((_, _, items)) if items.len() < 1024 => {
            items.push(item);
            true
        }
        _ => false,
    }
}

unsafe extern "C" fn menu_supports(
    _builder: *const clap_sys::ext::context_menu::clap_context_menu_builder,
    kind: u32,
) -> bool {
    kind <= clap_sys::ext::context_menu::CLAP_CONTEXT_MENU_ITEM_TITLE
}

/// A target as CLAP passes it to the plugin.
fn target_to_clap(
    target: crate::ContextMenuTarget,
) -> clap_sys::ext::context_menu::clap_context_menu_target {
    use clap_sys::ext::context_menu::*;
    match target {
        crate::ContextMenuTarget::Global => clap_context_menu_target {
            kind: CLAP_CONTEXT_MENU_TARGET_KIND_GLOBAL,
            id: 0,
        },
        crate::ContextMenuTarget::Param(id) => clap_context_menu_target {
            kind: CLAP_CONTEXT_MENU_TARGET_KIND_PARAM,
            id,
        },
    }
}

impl ClapInstance {
    fn context_menu_ext(&self) -> Option<&clap_sys::ext::context_menu::clap_plugin_context_menu> {
        use clap_sys::ext::context_menu::{CLAP_EXT_CONTEXT_MENU, CLAP_EXT_CONTEXT_MENU_COMPAT};
        self.ext_either(CLAP_EXT_CONTEXT_MENU, CLAP_EXT_CONTEXT_MENU_COMPAT)
    }

    /// The plugin's own menu items for a target, for the host to show in its context menu
    /// (CLAP context-menu: the host asks the plugin to populate a builder). Items keep
    /// their nesting.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the plugin lacks context-menu or its `populate`;
    /// [`HostError::Refused`] if `populate` fails.
    pub fn context_menu(
        &self,
        target: crate::ContextMenuTarget,
    ) -> Result<Vec<MenuItem>, HostError> {
        let populate = self
            .context_menu_ext()
            .and_then(|ext| ext.populate)
            .ok_or(HostError::Unsupported("clap.context-menu"))?;
        let mut collector = MenuCollector {
            open: vec![(String::new(), true, Vec::new())],
        };
        let builder = clap_sys::ext::context_menu::clap_context_menu_builder {
            ctx: &mut collector as *mut MenuCollector as *mut c_void,
            add_item: Some(menu_add),
            supports: Some(menu_supports),
        };
        let target = target_to_clap(target);
        accepted(
            // SAFETY: main thread, a live plugin; the target, the builder and the collector
            // its context points at outlive the call.
            unsafe { populate(self.plugin(), &target, &builder) },
            "context-menu.populate",
        )?;
        // An unclosed submenu still counts, closed at the end.
        while collector.open.len() > 1 {
            let (label, enabled, items) = collector.open.pop().unwrap_or_default();
            if let Some((_, _, parent)) = collector.open.last_mut() {
                parent.push(MenuItem::Submenu {
                    label,
                    enabled,
                    items,
                });
            }
        }
        Ok(collector
            .open
            .pop()
            .map(|(_, _, items)| items)
            .unwrap_or_default())
    }

    /// Sets the host's own context-menu items, which a plugin that builds its own menu
    /// shows with its items.
    ///
    /// The plugin asks for them with `context-menu.populate` on the host side. When the
    /// user picks one, the plugin asks the host to perform it, and [`poll`](Self::poll)
    /// returns [`HostRequest::ContextMenuAction`](crate::HostRequest::ContextMenuAction)
    /// with the item's action. Every menu gets the same items; the request names the
    /// target.
    pub fn set_context_menu_items(&mut self, items: Vec<MenuItem>) {
        *self
            .handle
            .shared
            .menu
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = items;
    }

    /// The host's own items, as last set.
    pub(crate) fn host_menu_items(&self) -> Vec<MenuItem> {
        self.handle
            .shared
            .menu
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// A host item was picked from a menu the host showed: it comes back from
    /// [`poll`](Self::poll) as when the plugin's own menu runs it.
    pub(crate) fn host_menu_action(&self, target: crate::ContextMenuTarget, action: u32) {
        self.handle
            .shared
            .request(crate::HostRequest::ContextMenuAction { target, action });
    }

    /// Runs the action of one of the plugin's menu items (from
    /// [`context_menu`](Self::context_menu)).
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the plugin lacks context-menu or its `perform`;
    /// [`HostError::Refused`] if it refuses the action.
    pub fn perform_context_menu_action(
        &mut self,
        target: crate::ContextMenuTarget,
        action: u32,
    ) -> Result<(), HostError> {
        let perform = self
            .context_menu_ext()
            .and_then(|ext| ext.perform)
            .ok_or(HostError::Unsupported("clap.context-menu"))?;
        let target = target_to_clap(target);
        // SAFETY: main thread.
        accepted(
            unsafe { perform(self.plugin(), &target, action) },
            "context-menu.perform",
        )
    }
}
