//! Nova's own parameter menu, for where the host has none: AU and LV2 hosts (their formats
//! have no host menu for a plugin to open), the standalone, and hosts that refuse.
//!
//! One model for every format, platform and editor, so the items, their order and what
//! they do are the same everywhere:
//!
//! 1. **Enter Value…**: the editor asks for text and sets it (`nova.param.setText`, or
//!    `EditorContext::parse_param` and `set_param` in a native editor).
//! 2. **Reset to Default**, greyed while the parameter is at its default.
//! 3. A separator, then Nova's MIDI learn items (`[midi] learn`) and the plugin's own
//!    ([`MainThread::context_menu`](crate::MainThread::context_menu)), as a host's menu
//!    shows them.
//!
//! A read-only (output) parameter has neither of the first two. The web editor draws the
//! menu itself (`client.showParamMenu`); a native editor gets it from
//! `EditorContext::param_menu` and draws it in its own toolkit.

use nova_plugin_api::{ContextMenuItem, ContextMenuTarget, PluginContextMenuExtension};
use serde_json::{Value, json};

use crate::shared::{ContextMenuExtension, Shared};

/// One item of Nova's parameter menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamMenuItem {
    /// A command the user can pick.
    Entry {
        /// The text shown.
        label: String,
        /// What picking it does.
        action: ParamMenuAction,
        /// False greys it out.
        enabled: bool,
        /// Shown with a tick.
        checked: bool,
    },
    /// A dividing line between groups of items.
    Separator,
    /// An item that opens a submenu.
    Submenu {
        /// The text of the item.
        label: String,
        /// The submenu's items.
        items: Vec<ParamMenuItem>,
    },
}

/// What picking a [`ParamMenuItem::Entry`] does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamMenuAction {
    /// The editor asks for the value as text and sets it.
    EnterValue,
    /// The parameter goes back to its default, as one gesture.
    Reset,
    /// Nova's MIDI learn items and the plugin's own: performed with this ID
    /// (`EditorContext::perform_param_menu`, `nova.param.menuAction`).
    Perform(u32),
}

/// The text of the first two items.
const ENTER_VALUE: &str = "Enter Value…";
const RESET: &str = "Reset to Default";

/// `[main-thread]` The menu for the parameter at `index`.
pub(crate) fn items(shared: &std::sync::Arc<Shared>, index: usize) -> Vec<ParamMenuItem> {
    let spec = &shared.info.params[index];
    let mut menu = Vec::new();
    if !spec.readonly {
        let at_default = shared.params.get_at(index) == spec.default;
        menu.push(entry(ENTER_VALUE, ParamMenuAction::EnterValue, true));
        menu.push(entry(RESET, ParamMenuAction::Reset, !at_default));
    }
    let more = nest(ContextMenuExtension(shared.clone()).items(ContextMenuTarget::Param(spec.id)));
    if !menu.is_empty() && !more.is_empty() {
        menu.push(ParamMenuItem::Separator);
    }
    menu.extend(more);
    menu
}

/// `[main-thread]` Performs a [`ParamMenuAction::Perform`] item for the parameter at
/// `index`. False for an action the menu doesn't have.
pub(crate) fn perform(shared: &std::sync::Arc<Shared>, index: usize, action: u32) -> bool {
    let id = shared.info.params[index].id;
    ContextMenuExtension(shared.clone()).perform(ContextMenuTarget::Param(id), action)
}

fn entry(label: &str, action: ParamMenuAction, enabled: bool) -> ParamMenuItem {
    ParamMenuItem::Entry {
        label: label.to_string(),
        action,
        enabled,
        checked: false,
    }
}

/// The host menu's flat items, with their submenu marks made into nested submenus. An
/// unclosed submenu ends with the list; a stray end is dropped.
fn nest(flat: Vec<ContextMenuItem>) -> Vec<ParamMenuItem> {
    let mut stack: Vec<(String, Vec<ParamMenuItem>)> = Vec::new();
    let mut top = Vec::new();
    for item in flat {
        let made = match item {
            ContextMenuItem::Entry {
                label,
                action_id,
                enabled,
                checked,
            } => ParamMenuItem::Entry {
                label,
                action: ParamMenuAction::Perform(action_id),
                enabled,
                checked,
            },
            ContextMenuItem::Separator => ParamMenuItem::Separator,
            ContextMenuItem::BeginSubmenu { label } => {
                stack.push((label, Vec::new()));
                continue;
            }
            ContextMenuItem::EndSubmenu => match stack.pop() {
                Some((label, items)) => ParamMenuItem::Submenu { label, items },
                None => continue,
            },
        };
        match stack.last_mut() {
            Some((_, items)) => items.push(made),
            None => top.push(made),
        }
    }
    while let Some((label, items)) = stack.pop() {
        let made = ParamMenuItem::Submenu { label, items };
        match stack.last_mut() {
            Some((_, items)) => items.push(made),
            None => top.push(made),
        }
    }
    top
}

/// The menu as the web editor and the C editor API take it:
/// `[{ type: "entry", label, action, enabled, checked } | { type: "separator" } |
/// { type: "submenu", label, items }]`, `action` being `"enterValue"`, `"reset"` or the ID
/// to perform.
pub(crate) fn to_json(items: &[ParamMenuItem]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|item| match item {
                ParamMenuItem::Entry {
                    label,
                    action,
                    enabled,
                    checked,
                } => json!({
                    "type": "entry",
                    "label": label,
                    "action": match action {
                        ParamMenuAction::EnterValue => json!("enterValue"),
                        ParamMenuAction::Reset => json!("reset"),
                        ParamMenuAction::Perform(id) => json!(id),
                    },
                    "enabled": enabled,
                    "checked": checked,
                }),
                ParamMenuItem::Separator => json!({ "type": "separator" }),
                ParamMenuItem::Submenu { label, items } => json!({
                    "type": "submenu",
                    "label": label,
                    "items": to_json(items),
                }),
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn perform(label: &str, id: u32) -> ContextMenuItem {
        ContextMenuItem::Entry {
            label: label.into(),
            action_id: id,
            enabled: true,
            checked: false,
        }
    }

    #[test]
    fn submenu_marks_become_nested_submenus() {
        let nested = nest(vec![
            perform("A", 1),
            ContextMenuItem::BeginSubmenu {
                label: "More".into(),
            },
            perform("B", 2),
            ContextMenuItem::BeginSubmenu {
                label: "Even more".into(),
            },
            perform("C", 3),
            ContextMenuItem::EndSubmenu,
            ContextMenuItem::EndSubmenu,
            ContextMenuItem::EndSubmenu,
            ContextMenuItem::Separator,
            ContextMenuItem::BeginSubmenu {
                label: "Unclosed".into(),
            },
            perform("D", 4),
        ]);
        let entry = |label: &str, id| ParamMenuItem::Entry {
            label: label.into(),
            action: ParamMenuAction::Perform(id),
            enabled: true,
            checked: false,
        };
        assert_eq!(
            nested,
            [
                entry("A", 1),
                ParamMenuItem::Submenu {
                    label: "More".into(),
                    items: vec![
                        entry("B", 2),
                        ParamMenuItem::Submenu {
                            label: "Even more".into(),
                            items: vec![entry("C", 3)],
                        },
                    ],
                },
                ParamMenuItem::Separator,
                ParamMenuItem::Submenu {
                    label: "Unclosed".into(),
                    items: vec![entry("D", 4)],
                },
            ]
        );
    }

    #[test]
    fn the_json_names_the_editors_own_actions() {
        let json = to_json(&[
            entry(ENTER_VALUE, ParamMenuAction::EnterValue, true),
            entry(RESET, ParamMenuAction::Reset, false),
            ParamMenuItem::Separator,
            ParamMenuItem::Submenu {
                label: "More".into(),
                items: vec![entry("Learn", ParamMenuAction::Perform(7), true)],
            },
        ]);
        assert_eq!(
            json,
            json!([
                { "type": "entry", "label": "Enter Value…", "action": "enterValue", "enabled": true, "checked": false },
                { "type": "entry", "label": "Reset to Default", "action": "reset", "enabled": false, "checked": false },
                { "type": "separator" },
                { "type": "submenu", "label": "More", "items": [
                    { "type": "entry", "label": "Learn", "action": 7, "enabled": true, "checked": false },
                ] },
            ])
        );
    }
}
