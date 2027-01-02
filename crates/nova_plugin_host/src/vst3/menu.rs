//! The host's side of a plugin's context menus (IComponentHandler3, IContextMenu), and
//! track info for the plugin (IInfoListener).

use super::*;
use crate::{ContextMenuTarget, MenuItem, TrackInfo};

/// A context menu a plugin popped up (`IContextMenu::popup`), for the application to show.
/// Item actions are their positions in the menu: pass the chosen one to
/// [`Vst3Instance::perform_context_menu_item`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vst3ContextMenu {
    /// What the menu is for.
    pub target: ContextMenuTarget,
    /// Where, in the editor's coordinates.
    pub x: i32,
    /// Vertical position, as `x`.
    pub y: i32,
    /// The host's items first (from [`Vst3Instance::set_context_menu_items`]), then the
    /// plugin's.
    pub items: Vec<MenuItem>,
}

/// One flat VST3 menu item: name, tag, flags.
type FlatItem = (String, i32, i32);

/// A menu tree as VST3 lays it out: submenus between a group start and a group end item.
/// Titles (VST3 has none) become disabled items.
fn flatten(items: &[MenuItem], out: &mut Vec<FlatItem>) {
    for item in items {
        match item {
            MenuItem::Entry {
                label,
                enabled,
                action,
            } => out.push((
                label.clone(),
                *action as i32,
                if *enabled { 0 } else { MENU_IS_DISABLED },
            )),
            MenuItem::Check {
                label,
                enabled,
                checked,
                action,
            } => out.push((
                label.clone(),
                *action as i32,
                (if *enabled { 0 } else { MENU_IS_DISABLED })
                    | (if *checked { MENU_IS_CHECKED } else { 0 }),
            )),
            MenuItem::Separator => out.push((String::new(), 0, MENU_IS_SEPARATOR)),
            MenuItem::Title { title, .. } => out.push((title.clone(), 0, MENU_IS_DISABLED)),
            MenuItem::Submenu {
                label,
                enabled,
                items,
            } => {
                // A disabled submenu has its entries disabled (VST3's group start is
                // always "disabled", so it can't say).
                let start = out.len();
                out.push((label.clone(), 0, MENU_IS_GROUP_START));
                flatten(items, out);
                if !enabled {
                    for entry in &mut out[start + 1..] {
                        entry.2 |= MENU_IS_DISABLED;
                    }
                }
                out.push((String::new(), 0, MENU_IS_GROUP_END));
            }
        }
    }
}

/// Menu levels kept, the top one included: a deeper submenu's items join the deepest
/// kept one, bounding what a plugin's menu makes the host build.
const MENU_DEPTH_LIMIT: usize = 16;

/// The tree back from flat items; each item's action is its position.
fn unflatten(items: &[FlatItem]) -> Vec<MenuItem> {
    let mut open: Vec<(String, Vec<MenuItem>)> = vec![(String::new(), Vec::new())];
    // Group starts past the limit: their ends close nothing.
    let mut skipped = 0_usize;
    for (index, (name, _tag, flags)) in items.iter().enumerate() {
        let flags = *flags;
        let item = if flags & MENU_IS_GROUP_END == MENU_IS_GROUP_END {
            if skipped > 0 {
                skipped -= 1;
                continue;
            }
            if open.len() < 2 {
                continue;
            }
            let (label, items) = open.pop().unwrap_or_default();
            MenuItem::Submenu {
                label,
                enabled: true,
                items,
            }
        } else if flags & MENU_IS_GROUP_START == MENU_IS_GROUP_START {
            if open.len() < MENU_DEPTH_LIMIT {
                open.push((name.clone(), Vec::new()));
            } else {
                skipped += 1;
            }
            continue;
        } else if flags & MENU_IS_SEPARATOR != 0 {
            MenuItem::Separator
        } else if flags & MENU_IS_CHECKED != 0 {
            MenuItem::Check {
                label: name.clone(),
                enabled: flags & MENU_IS_DISABLED == 0,
                checked: true,
                action: index as u32,
            }
        } else {
            MenuItem::Entry {
                label: name.clone(),
                enabled: flags & MENU_IS_DISABLED == 0,
                action: index as u32,
            }
        };
        if let Some((_, items)) = open.last_mut() {
            items.push(item);
        }
    }
    while open.len() > 1 {
        let (label, items) = open.pop().unwrap_or_default();
        if let Some((_, parent)) = open.last_mut() {
            parent.push(MenuItem::Submenu {
                label,
                enabled: true,
                items,
            });
        }
    }
    open.pop().map(|(_, items)| items).unwrap_or_default()
}

impl Vst3Instance {
    /// The host's own items for the context menus the plugin asks for
    /// (`IComponentHandler3::createContextMenu`): the plugin can show them in a menu of its
    /// own or add its items and pop the host's up. Choosing one comes back from
    /// [`poll`](Self::poll) as [`HostRequest::ContextMenuAction`] with the item's action.
    pub fn set_context_menu_items(&mut self, items: &[MenuItem]) {
        self.host_menu = items.to_vec();
        let mut flat = Vec::new();
        flatten(items, &mut flat);
        let raw: Vec<NovaVst3MenuItem> = flat
            .into_iter()
            .map(|(name, tag, flags)| NovaVst3MenuItem {
                name: utf16_field(&name),
                tag,
                flags,
            })
            .collect();
        // SAFETY: an array of `raw.len()` items, copied by the shim.
        unsafe { nova_vst3_set_host_menu(self.raw(), raw.as_ptr(), raw.len() as i32) };
    }

    /// The menu the plugin popped up (announced by
    /// [`HostRequest::ContextMenu`] from [`poll`](Self::poll)), until it is performed or
    /// closed.
    pub fn context_menu(&self) -> Option<Vst3ContextMenu> {
        let popup = self.menu_popup?;
        // SAFETY: a live plugin.
        let count = unsafe { nova_vst3_menu_item_count(self.raw()) };
        let flat: Vec<FlatItem> = (0..count)
            .filter_map(|index| {
                // SAFETY: plain data for the shim to fill.
                let mut item: NovaVst3MenuItem = unsafe { std::mem::zeroed() };
                // SAFETY: a live plugin on the main thread; `item` is a local the shim fills during
                // the call.
                unsafe { nova_vst3_menu_item(self.raw(), index, &mut item) }
                    .then(|| (fixed_utf16(&item.name), item.tag, item.flags))
            })
            .collect();
        Some(Vst3ContextMenu {
            target: popup.0,
            x: popup.1,
            y: popup.2,
            items: unflatten(&flat),
        })
    }

    /// Runs the chosen item of the popped-up menu (its action from
    /// [`context_menu`](Self::context_menu)) and closes the menu: the plugin's own items
    /// reach the plugin, the host's come back from [`poll`](Self::poll).
    ///
    /// # Errors
    ///
    /// [`HostError::InvalidArgument`] if no menu is open; [`HostError::Refused`] if the
    /// item can't be run.
    pub fn perform_context_menu_item(&mut self, action: u32) -> Result<(), HostError> {
        if self.menu_popup.take().is_none() {
            return Err(HostError::InvalidArgument("no context menu is open".into()));
        }
        // SAFETY: main thread.
        accepted(
            unsafe { nova_vst3_menu_perform(self.raw(), action as i32) },
            "IContextMenuTarget::executeMenuItem",
        )
    }

    /// The popped-up menu as the host's items and the plugin's (the host's lead it).
    pub(crate) fn popup_menu(&self) -> Option<crate::PopupMenu> {
        let mut menu = self.context_menu()?;
        let split = self.host_menu.len().min(menu.items.len());
        let plugin = menu.items.split_off(split);
        Some(crate::PopupMenu {
            target: menu.target,
            host: menu.items,
            plugin,
        })
    }

    /// Closes the popped-up menu without choosing anything.
    pub fn close_context_menu(&mut self) {
        self.menu_popup = None;
        // SAFETY: main thread.
        unsafe { nova_vst3_menu_close(self.raw()) };
    }

    /// Tells the plugin about its track (IInfoListener::setChannelContextInfos): name,
    /// colour (RGBA) and, as `index`, the track's position.
    ///
    /// # Errors
    ///
    /// [`HostError::Unsupported`] if the controller doesn't implement IInfoListener;
    /// [`HostError::Refused`] if it refuses the info.
    pub fn set_track_info(
        &mut self,
        info: &TrackInfo,
        index: Option<i64>,
    ) -> Result<(), HostError> {
        let name: Option<ffi::Text> = info.name.as_deref().map(utf16_field);
        let argb = info.color.map_or(0, |[r, g, b, a]| {
            (u32::from(a) << 24) | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
        });
        // SAFETY: a live plugin; the name outlives the call.
        match unsafe {
            nova_vst3_set_channel_context(
                self.raw(),
                name.as_ref().map_or(ptr::null(), ptr::from_ref),
                info.color.is_some(),
                argb,
                index.unwrap_or(-1),
            )
        } {
            1 => Ok(()),
            0 => Err(HostError::Refused("IInfoListener::setChannelContextInfos")),
            _ => Err(HostError::Unsupported("IInfoListener")),
        }
    }

    pub(super) fn take_menu_requests(&mut self, requests: &mut Vec<HostRequest>) {
        let target = |has_param: bool, param: u32| {
            if has_param {
                ContextMenuTarget::Param(param)
            } else {
                ContextMenuTarget::Global
            }
        };
        let (mut has_param, mut param, mut x, mut y) = (false, 0, 0, 0);
        // SAFETY: main thread.
        if unsafe {
            nova_vst3_take_menu_popup(self.raw(), &mut has_param, &mut param, &mut x, &mut y)
        } {
            let menu_target = target(has_param, param);
            self.menu_popup = Some((menu_target, x, y));
            requests.push(HostRequest::ContextMenu {
                target: menu_target,
                screen: 0,
                x,
                y,
            });
        }
        let mut tag = 0;
        // SAFETY: a live plugin on the main thread; `tag`, `has_param` and `param` are locals the
        // shim writes during the call.
        while unsafe {
            nova_vst3_take_menu_action(self.raw(), &mut tag, &mut has_param, &mut param)
        } {
            requests.push(HostRequest::ContextMenuAction {
                target: target(has_param, param),
                action: tag as u32,
            });
        }
    }

    /// Opens a context menu the way a plugin's editor does (IComponentHandler3: ask for the
    /// host's menu, add an item of its own, pop it up), for testing a host's menu handling
    /// without a plugin that opens one by itself. The plugin-side item is "Plugin Item"
    /// (tag 42); returns how many host items the menu came with.
    #[cfg(feature = "vst3-test-support")]
    #[cfg_attr(docsrs, doc(cfg(feature = "vst3-test-support")))]
    pub fn emulate_plugin_context_menu(
        &mut self,
        target: ContextMenuTarget,
        x: i32,
        y: i32,
    ) -> i32 {
        let (has_param, param) = match target {
            ContextMenuTarget::Global => (false, 0),
            ContextMenuTarget::Param(id) => (true, id),
        };
        // SAFETY: main thread.
        unsafe { nova_vst3_emulate_plugin_menu(self.raw(), has_param, param, x, y) }
    }

    /// The tag of the emulated plugin item last executed, if any (and forgets it).
    #[cfg(feature = "vst3-test-support")]
    #[cfg_attr(docsrs, doc(cfg(feature = "vst3-test-support")))]
    pub fn emulated_plugin_menu_executed() -> Option<i32> {
        // SAFETY: an atomic read in the shim.
        let tag = unsafe { nova_vst3_emulated_plugin_menu_executed() };
        (tag >= 0).then_some(tag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_flatten_into_vst3_groups_and_come_back_with_positions_as_actions() {
        let tree = vec![
            MenuItem::Entry {
                label: "Learn".into(),
                enabled: true,
                action: 7,
            },
            MenuItem::Separator,
            MenuItem::Submenu {
                label: "Automation".into(),
                enabled: true,
                items: vec![MenuItem::Check {
                    label: "Show".into(),
                    enabled: true,
                    checked: true,
                    action: 8,
                }],
            },
            MenuItem::Title {
                title: "Host".into(),
                enabled: true,
            },
        ];
        let mut flat = Vec::new();
        flatten(&tree, &mut flat);
        assert_eq!(
            flat,
            [
                ("Learn".into(), 7, 0),
                (String::new(), 0, MENU_IS_SEPARATOR),
                ("Automation".into(), 0, MENU_IS_GROUP_START),
                ("Show".into(), 8, MENU_IS_CHECKED),
                (String::new(), 0, MENU_IS_GROUP_END),
                ("Host".into(), 0, MENU_IS_DISABLED),
            ]
        );
        assert_eq!(
            unflatten(&flat),
            [
                MenuItem::Entry {
                    label: "Learn".into(),
                    enabled: true,
                    action: 0
                },
                MenuItem::Separator,
                MenuItem::Submenu {
                    label: "Automation".into(),
                    enabled: true,
                    items: vec![MenuItem::Check {
                        label: "Show".into(),
                        enabled: true,
                        checked: true,
                        action: 3
                    }]
                },
                MenuItem::Entry {
                    label: "Host".into(),
                    enabled: false,
                    action: 5
                },
            ]
        );
        // An unclosed group still ends up in the tree; a stray group end is ignored.
        let open = unflatten(&[
            (String::new(), 0, MENU_IS_GROUP_END),
            ("Sub".into(), 0, MENU_IS_GROUP_START),
            ("Item".into(), 1, 0),
        ]);
        assert_eq!(
            open,
            [MenuItem::Submenu {
                label: "Sub".into(),
                enabled: true,
                items: vec![MenuItem::Entry {
                    label: "Item".into(),
                    enabled: true,
                    action: 2
                }]
            }]
        );
    }

    #[test]
    fn submenus_past_the_depth_limit_join_the_deepest_one_and_close_in_step() {
        // Each level: a submenu one deeper, then an entry naming the level.
        fn nested(level: usize, levels: usize) -> Vec<MenuItem> {
            let mut items = Vec::new();
            if level < levels {
                items.push(MenuItem::Submenu {
                    label: format!("{}", level + 1),
                    enabled: true,
                    items: nested(level + 1, levels),
                });
            }
            items.push(MenuItem::Entry {
                label: format!("after {level}"),
                enabled: true,
                action: 0,
            });
            items
        }
        fn depths(items: &[MenuItem], depth: usize, out: &mut Vec<(String, usize)>) {
            for item in items {
                match item {
                    MenuItem::Entry { label, .. } => out.push((label.clone(), depth)),
                    MenuItem::Submenu { items, .. } => depths(items, depth + 1, out),
                    _ => {}
                }
            }
        }
        let levels = MENU_DEPTH_LIMIT + 2;
        let mut flat = Vec::new();
        flatten(&nested(0, levels), &mut flat);
        let mut found = Vec::new();
        depths(&unflatten(&flat), 0, &mut found);
        let deepest = MENU_DEPTH_LIMIT - 1;
        let expected: Vec<(String, usize)> = (0..=levels)
            .rev()
            .map(|level| (format!("after {level}"), level.min(deepest)))
            .collect();
        assert_eq!(found, expected);
    }
}
