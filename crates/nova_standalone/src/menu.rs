//! The app's menus that follow the plugin: its presets, its own items, the audio layout
//! and routing, and the context menus its editor asks for. One model, which each
//! platform shows as native menus with the same items in the same order: a menu in the
//! menu bar is filled from [`App::menu_entries`] each time it opens, a context menu from
//! the [`PopupMenu`] a tick hands over, and a chosen item goes to
//! [`App::perform_menu_action`].

#![cfg_attr(
    target_os = "linux",
    allow(dead_code, reason = "Linux runs without a window, so without menus")
)]

use std::path::PathBuf;

use nova_plugin_api::ContextMenuTarget;

use crate::app::App;
use crate::audio_layout::MainLayout;
use crate::routing::PortRoute;

/// One line of a menu.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MenuEntry {
    /// Shown greyed out when it has no action (a heading or a note).
    Item {
        title: String,
        checked: bool,
        action: Option<MenuAction>,
    },
    Separator,
    Submenu {
        title: String,
        entries: Vec<MenuEntry>,
    },
}

impl MenuEntry {
    pub(crate) fn item(title: impl Into<String>, checked: bool, action: MenuAction) -> Self {
        Self::Item {
            title: title.into(),
            checked,
            action: Some(action),
        }
    }

    pub(crate) fn label(title: impl Into<String>) -> Self {
        Self::Item {
            title: title.into(),
            checked: false,
            action: None,
        }
    }
}

/// What choosing an item does.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MenuAction {
    /// One of the plugin's own items.
    Plugin {
        target: ContextMenuTarget,
        action_id: u32,
    },
    /// A preset compiled into the plugin, by its load key.
    FactoryPreset(String),
    /// A preset file in the plugin's user preset folder.
    UserPreset(PathBuf),
    /// Asks where to save, then [`App::save_user_preset`].
    SavePreset,
    /// A named port configuration, by ID.
    BusConfig(u32),
    /// A main-port layout.
    MainLayout(MainLayout),
    /// Connects one port to device channels.
    Route {
        is_input: bool,
        port: usize,
        route: PortRoute,
    },
}

/// The menus filled as they open: their place is fixed when the app starts, their items
/// are what is there when they open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppMenu {
    /// In the menu bar: factory presets, user presets, Save Preset As.
    Presets,
    /// In the menu bar: the items the plugin adds to a menu on itself.
    Plugin,
    /// Audio menu: the plugin's named port configurations.
    BusConfig,
    /// Audio menu: the main ports' channel layouts.
    MainLayout,
    /// Audio menu: which device channels each input port hears.
    InputRouting,
    /// Audio menu: which device channels each output port plays on.
    OutputRouting,
}

impl AppMenu {
    /// The bar menus, in their order after the app's own (File).
    pub(crate) const BAR: [Self; 2] = [Self::Presets, Self::Plugin];
    /// The Audio menu's, below the device settings.
    pub(crate) const AUDIO: [Self; 4] = [
        Self::BusConfig,
        Self::MainLayout,
        Self::InputRouting,
        Self::OutputRouting,
    ];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Presets => "Presets",
            Self::Plugin => "Plugin",
            Self::BusConfig => "Bus Configuration",
            Self::MainLayout => "Channel Layout",
            Self::InputRouting => "Input Routing",
            Self::OutputRouting => "Output Routing",
        }
    }
}

/// A context menu the editor asked for, at `(x, y)` in the editor's view: points from its
/// top left on macOS, pixels elsewhere.
#[derive(Debug, Clone, PartialEq)]
pub struct PopupMenu {
    pub(crate) entries: Vec<MenuEntry>,
    /// Where the editor asked for it.
    pub x: i32,
    /// Where the editor asked for it.
    pub y: i32,
}

/// What a platform does after an item was chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MenuOutcome {
    Done,
    /// Ask the user where to save a preset, starting in this folder, then call
    /// [`App::save_user_preset`].
    ChoosePresetFile(Option<PathBuf>),
    /// Tell the user: (title, text).
    Failed(&'static str, String),
}

/// The plugin's context-menu items as menu entries: submenus nested, empty submenus and
/// stray separators left out, every entry calling back with `target`.
pub(crate) fn plugin_entries(
    items: Vec<nova_plugin_api::ContextMenuItem>,
    target: ContextMenuTarget,
) -> Vec<MenuEntry> {
    use nova_plugin_api::ContextMenuItem;
    // The menus being filled, innermost last, each with its title (the top one has none).
    let mut stack: Vec<(String, Vec<MenuEntry>)> = vec![(String::new(), Vec::new())];
    for item in items {
        match item {
            ContextMenuItem::Entry {
                label,
                action_id,
                enabled,
                checked,
            } => {
                let action = enabled.then_some(MenuAction::Plugin { target, action_id });
                push(
                    &mut stack,
                    MenuEntry::Item {
                        title: label,
                        checked,
                        action,
                    },
                );
            }
            ContextMenuItem::Separator => push(&mut stack, MenuEntry::Separator),
            ContextMenuItem::BeginSubmenu { label } => stack.push((label, Vec::new())),
            ContextMenuItem::EndSubmenu => close_submenu(&mut stack),
        }
    }
    // Submenus the plugin left open end with its list.
    while stack.len() > 1 {
        close_submenu(&mut stack);
    }
    stack
        .pop()
        .map(|(_, entries)| tidy(entries))
        .unwrap_or_default()
}

fn push(stack: &mut [(String, Vec<MenuEntry>)], entry: MenuEntry) {
    if let Some((_, entries)) = stack.last_mut() {
        entries.push(entry);
    }
}

fn close_submenu(stack: &mut Vec<(String, Vec<MenuEntry>)>) {
    // The top menu has no end: an unmatched end is ignored.
    if stack.len() < 2 {
        return;
    }
    if let Some((title, entries)) = stack.pop() {
        let entries = tidy(entries);
        if !entries.is_empty() {
            push(stack, MenuEntry::Submenu { title, entries });
        }
    }
}

/// `entries` without separators at either end or next to each other.
fn tidy(entries: Vec<MenuEntry>) -> Vec<MenuEntry> {
    let mut tidied: Vec<MenuEntry> = Vec::with_capacity(entries.len());
    for entry in entries {
        let separator = entry == MenuEntry::Separator;
        if separator
            && tidied
                .last()
                .is_none_or(|last| *last == MenuEntry::Separator)
        {
            continue;
        }
        tidied.push(entry);
    }
    if tidied.last() == Some(&MenuEntry::Separator) {
        tidied.pop();
    }
    tidied
}

impl App {
    /// The menus this app has, fixed when it starts: a bar or Audio menu the plugin has
    /// nothing for isn't shown.
    pub(crate) fn app_menus(&self) -> Vec<AppMenu> {
        [
            AppMenu::Presets,
            AppMenu::Plugin,
            AppMenu::BusConfig,
            AppMenu::MainLayout,
            AppMenu::InputRouting,
            AppMenu::OutputRouting,
        ]
        .into_iter()
        .filter(|&menu| self.has_menu(menu))
        .collect()
    }

    fn has_menu(&self, menu: AppMenu) -> bool {
        match menu {
            AppMenu::Presets => self.has_presets(),
            AppMenu::Plugin => self.has_plugin_menu(),
            AppMenu::BusConfig => self.bus_configs().len() > 1,
            AppMenu::MainLayout => self.layout_choices().len() > 1,
            AppMenu::InputRouting => self.takes_audio_input(),
            AppMenu::OutputRouting => self.layout().output_channels() > 0,
        }
    }

    /// The items of `menu` now.
    pub(crate) fn menu_entries(&mut self, menu: AppMenu) -> Vec<MenuEntry> {
        match menu {
            AppMenu::Presets => self.preset_entries(),
            AppMenu::Plugin => self.plugin_menu_entries(ContextMenuTarget::Global),
            AppMenu::BusConfig => self.bus_config_entries(),
            AppMenu::MainLayout => self.layout_entries(),
            AppMenu::InputRouting => self.routing_entries(true),
            AppMenu::OutputRouting => self.routing_entries(false),
        }
    }

    /// Does what a chosen item says.
    pub(crate) fn perform_menu_action(&mut self, action: MenuAction) -> MenuOutcome {
        match action {
            MenuAction::Plugin { target, action_id } => {
                if let Some(menu) = self.context_menu.as_ref()
                    && !menu.perform(target, action_id)
                {
                    log::warn!("the plugin didn't take its menu item {action_id}");
                }
                MenuOutcome::Done
            }
            MenuAction::FactoryPreset(key) => self.load_preset(None, &key),
            MenuAction::UserPreset(path) => {
                let location = path.to_string_lossy().into_owned();
                self.load_preset(Some(&location), "")
            }
            MenuAction::SavePreset => MenuOutcome::ChoosePresetFile(self.user_preset_folder()),
            MenuAction::BusConfig(id) => self.select_bus_config(id),
            MenuAction::MainLayout(layout) => self.select_main_layout(layout),
            MenuAction::Route {
                is_input,
                port,
                route,
            } => {
                self.set_route(is_input, port, route);
                MenuOutcome::Done
            }
        }
    }

    /// The items of the plugin's own menu for `target`.
    pub(crate) fn plugin_menu_entries(&self, target: ContextMenuTarget) -> Vec<MenuEntry> {
        self.context_menu
            .as_ref()
            .map(|menu| plugin_entries(menu.items(target), target))
            .unwrap_or_default()
    }

    /// Whether the bar has a Plugin menu: the plugin adds items to a menu on itself. Asked
    /// once, as the app starts.
    fn has_plugin_menu(&self) -> bool {
        self.has_global_items
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nova_plugin_api::ContextMenuItem;

    fn entry(label: &str, action_id: u32) -> ContextMenuItem {
        ContextMenuItem::Entry {
            label: label.into(),
            action_id,
            enabled: true,
            checked: false,
        }
    }

    #[test]
    fn the_plugins_items_keep_their_order_nesting_and_state() {
        let target = ContextMenuTarget::Param(7);
        let items = vec![
            ContextMenuItem::Entry {
                label: "MIDI Learn".into(),
                action_id: 1,
                enabled: true,
                checked: true,
            },
            ContextMenuItem::Separator,
            ContextMenuItem::BeginSubmenu {
                label: "More".into(),
            },
            entry("Inner", 2),
            ContextMenuItem::Entry {
                label: "Greyed".into(),
                action_id: 3,
                enabled: false,
                checked: false,
            },
            ContextMenuItem::EndSubmenu,
        ];
        assert_eq!(
            plugin_entries(items, target),
            vec![
                MenuEntry::item(
                    "MIDI Learn",
                    true,
                    MenuAction::Plugin {
                        target,
                        action_id: 1
                    }
                ),
                MenuEntry::Separator,
                MenuEntry::Submenu {
                    title: "More".into(),
                    entries: vec![
                        MenuEntry::item(
                            "Inner",
                            false,
                            MenuAction::Plugin {
                                target,
                                action_id: 2
                            }
                        ),
                        MenuEntry::label("Greyed"),
                    ],
                },
            ]
        );
    }

    #[test]
    fn stray_separators_empty_submenus_and_unmatched_ends_are_dropped() {
        let target = ContextMenuTarget::Global;
        let items = vec![
            ContextMenuItem::Separator,
            ContextMenuItem::EndSubmenu,
            entry("One", 1),
            ContextMenuItem::Separator,
            ContextMenuItem::Separator,
            ContextMenuItem::BeginSubmenu {
                label: "Empty".into(),
            },
            ContextMenuItem::Separator,
            ContextMenuItem::EndSubmenu,
            entry("Two", 2),
            ContextMenuItem::BeginSubmenu {
                label: "Left open".into(),
            },
            entry("Three", 3),
            ContextMenuItem::Separator,
        ];
        let action = |action_id| MenuAction::Plugin { target, action_id };
        assert_eq!(
            plugin_entries(items, target),
            vec![
                MenuEntry::item("One", false, action(1)),
                MenuEntry::Separator,
                MenuEntry::item("Two", false, action(2)),
                MenuEntry::Submenu {
                    title: "Left open".into(),
                    entries: vec![MenuEntry::item("Three", false, action(3))],
                },
            ]
        );
    }
}
