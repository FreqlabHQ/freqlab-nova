//! The hosted plugins' context menus: the rack's own items in them (map the parameter to
//! a macro, learn a MIDI controller for it, remove its mapping), and a menu a plugin asks
//! the rack to show, which the strip shows until the user picks from it.

use nova_plugin_host::{ContextMenuTarget, MenuChoice, MenuItem, PopupMenu};
use serde_json::{Value, json};

use super::{Main, Shared};
use crate::slot::Slot;
use crate::slot_graph::SlotId;

/// The rack's actions, apart from any a plugin would pick for its own items: mapping to
/// macro `n` is `MAP_TO_MACRO + n`.
const MAP_TO_MACRO: u32 = 0x4e6f_0000;
const LEARN_MIDI: u32 = 0x4e6f_8000;
const REMOVE_MAPPING: u32 = 0x4e6f_8001;

/// The rack's items, for a bank of `macros` macros.
pub(crate) fn items(macros: usize) -> Vec<MenuItem> {
    vec![
        MenuItem::Submenu {
            label: "Map to Macro".into(),
            enabled: macros > 0,
            items: (0..macros)
                .map(|index| MenuItem::Entry {
                    label: format!("Macro {}", index + 1),
                    enabled: true,
                    action: MAP_TO_MACRO + index as u32,
                })
                .collect(),
        },
        MenuItem::Entry {
            label: "Learn MIDI".into(),
            enabled: macros > 0,
            action: LEARN_MIDI,
        },
        MenuItem::Entry {
            label: "Remove Mapping".into(),
            enabled: true,
            action: REMOVE_MAPPING,
        },
    ]
}

/// A menu a plugin asked for, shown by the strip.
#[derive(Debug, Clone)]
pub(crate) struct OpenMenu {
    pub(crate) slot: SlotId,
    pub(crate) menu: PopupMenu,
    /// Where across the embedded editor it was asked for (see [`SlotEvent::ContextMenu`]).
    ///
    /// [`SlotEvent::ContextMenu`]: crate::slot::SlotEvent::ContextMenu
    pub(crate) x: Option<i32>,
}

impl OpenMenu {
    pub(crate) fn status(&self) -> Value {
        json!({
            "slot": self.slot,
            "target": self.menu.target,
            "host": self.menu.host,
            "plugin": self.menu.plugin,
            "x": self.x,
        })
    }
}

impl Main {
    /// Maps macro `index` to parameter `param` of slot `id`'s plugin, from its value now.
    ///
    /// # Errors
    ///
    /// When there is no such macro, plugin or parameter.
    pub(crate) fn map_macro(
        &mut self,
        shared: &Shared,
        index: usize,
        id: SlotId,
        param: u32,
    ) -> Result<(), String> {
        if index >= self.macros.len() {
            return Err(format!("no macro {index}"));
        }
        let plugin = self
            .graph
            .slot(id)
            .and_then(Slot::plugin)
            .ok_or("no plugin loaded")?;
        let info = plugin
            .params()
            .into_iter()
            .find(|p| p.id == param)
            .ok_or_else(|| format!("the plugin has no parameter {param}"))?;
        let current = plugin.param_value(param);
        self.macros.map(index, id, &info, current);
        self.sync_macros(shared);
        Ok(())
    }

    /// The macros mapped to parameter `param` of slot `id`'s plugin.
    fn macros_of(&self, id: SlotId, param: u32) -> Vec<usize> {
        self.macros
            .slots()
            .iter()
            .enumerate()
            .filter(|(_, slot)| {
                slot.target
                    .as_ref()
                    .is_some_and(|target| target.slot == id && target.param_id() == param)
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// One of the rack's items was picked from slot `id`'s plugin's menu.
    pub(super) fn menu_action(
        &mut self,
        shared: &Shared,
        id: SlotId,
        target: ContextMenuTarget,
        action: u32,
    ) {
        let ContextMenuTarget::Param(param) = target else {
            // Every item is about a parameter.
            return;
        };
        match self.param_action(shared, id, param, action) {
            Ok(true) => shared.host_state.mark_dirty(),
            Ok(false) => {}
            Err(error) => {
                if let Some(slot) = self.slots.get_mut(&id) {
                    slot.error = Some(error);
                }
            }
        }
    }

    /// Does one of the rack's items ([`items`]) for parameter `param` of slot `id`'s
    /// plugin, whether picked from the plugin's menu or from the rack's parameter list (for
    /// plugins whose editors show no host items). False for an action the rack doesn't have.
    ///
    /// # Errors
    ///
    /// When there is no such plugin or parameter, or no macro left to learn with.
    pub(crate) fn param_action(
        &mut self,
        shared: &Shared,
        id: SlotId,
        param: u32,
        action: u32,
    ) -> Result<bool, String> {
        let macros = self.macros.len() as u32;
        match action {
            _ if (MAP_TO_MACRO..MAP_TO_MACRO + macros).contains(&action) => {
                self.map_macro(shared, (action - MAP_TO_MACRO) as usize, id, param)?;
            }
            LEARN_MIDI => {
                // The macro the parameter has, else the first free one, learns.
                let mapped = self.macros_of(id, param).first().copied();
                let free = || {
                    self.macros
                        .slots()
                        .iter()
                        .position(|slot| slot.target.is_none())
                };
                let index = mapped
                    .or_else(free)
                    .ok_or("every macro is mapped: remove one first")?;
                if mapped.is_none() {
                    self.map_macro(shared, index, id, param)?;
                }
                shared.midi_learn.learn(index);
            }
            REMOVE_MAPPING => {
                for index in self.macros_of(id, param) {
                    self.macros.unmap(index);
                    shared.midi_learn.unbind(index);
                }
                self.sync_macros(shared);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Slot `id`'s plugin asks for its context menu: the strip shows it.
    pub(super) fn open_menu(&mut self, id: SlotId, target: ContextMenuTarget, x: Option<i32>) {
        self.menu = self
            .graph
            .slot_mut(id)
            .and_then(|slot| slot.popup_menu(target))
            .map(|menu| OpenMenu { slot: id, menu, x });
    }

    /// What the user did with the menu the strip shows.
    ///
    /// # Errors
    ///
    /// When no menu is open, or the plugin refuses its item.
    pub(crate) fn choose_menu(&mut self, choice: MenuChoice) -> Result<(), String> {
        let open = self.menu.take().ok_or("no menu is open")?;
        let slot = self
            .graph
            .slot_mut(open.slot)
            .ok_or("the menu's slot is gone")?;
        slot.choose_context_menu_item(open.menu.target, choice)
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rack::shared::{Start, Wanted};
    use crate::rack::testing::{SPEC, rack};
    use crate::testing::{GAIN, example, helper, scratch};

    /// Nova Gain's `gain`.
    const GAIN_DB: u32 = 0x1b54_26fe;

    #[test]
    fn the_racks_items_map_a_parameter_learn_midi_for_it_and_remove_its_mapping() {
        let (shared, _, _) = rack(&SPEC, "menu-items");
        let gain = example(&scratch("menu-items-bundle"), &GAIN);
        shared
            .with_main(|main, shared| {
                main.template.options.helper = Ok(helper());
                main.installed.catalog_mut().add(gain.clone());
                main.load(
                    shared,
                    SlotId::FIRST,
                    Wanted::plugin(&gain.identifier(), None),
                    Start::Pick,
                )
                .expect("Gain loads");
                // Loading mapped the first macro to Gain's one parameter; the second joins it.
                let target = ContextMenuTarget::Param(GAIN_DB);
                main.menu_action(shared, SlotId::FIRST, target, MAP_TO_MACRO + 1);
                assert_eq!(main.macros_of(SlotId::FIRST, GAIN_DB), [0, 1]);
                // Learning uses a macro it has.
                main.menu_action(shared, SlotId::FIRST, target, LEARN_MIDI);
                assert_eq!(shared.midi_learn.learning(), Some(0));
                main.menu_action(shared, SlotId::FIRST, target, REMOVE_MAPPING);
                assert!(main.macros_of(SlotId::FIRST, GAIN_DB).is_empty());
                // An action the rack doesn't have, or a menu not about a parameter: nothing.
                main.menu_action(shared, SlotId::FIRST, target, MAP_TO_MACRO + 999);
                main.menu_action(
                    shared,
                    SlotId::FIRST,
                    ContextMenuTarget::Global,
                    MAP_TO_MACRO,
                );
                assert!(main.macros_of(SlotId::FIRST, GAIN_DB).is_empty());
                // From the rack's parameter list, the same items do the same.
                assert_eq!(
                    main.param_action(shared, SlotId::FIRST, GAIN_DB, MAP_TO_MACRO + 1),
                    Ok(true)
                );
                assert_eq!(main.macros_of(SlotId::FIRST, GAIN_DB), [1]);
                assert_eq!(
                    main.param_action(shared, SlotId::FIRST, GAIN_DB, 7),
                    Ok(false)
                );
                assert!(
                    main.param_action(shared, SlotId::FIRST, 0xdead, MAP_TO_MACRO)
                        .is_err(),
                    "no such parameter"
                );
            })
            .unwrap();
        let labels: Vec<_> = items(8)
            .into_iter()
            .map(|item| match item {
                MenuItem::Submenu { label, items, .. } => format!("{label} ({})", items.len()),
                MenuItem::Entry { label, .. } => label,
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(labels, ["Map to Macro (8)", "Learn MIDI", "Remove Mapping"]);
    }
}
