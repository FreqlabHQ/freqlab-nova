//! CLAP's context-menu extension, plugin side: the items the plugin adds to a host's menu
//! for a parameter or the editor (`PluginContextMenuExtension`), and the one picked.

use std::ffi::{CString, c_void};

use clap_sys::ext::context_menu::{
    CLAP_CONTEXT_MENU_ITEM_BEGIN_SUBMENU, CLAP_CONTEXT_MENU_ITEM_CHECK_ENTRY,
    CLAP_CONTEXT_MENU_ITEM_END_SUBMENU, CLAP_CONTEXT_MENU_ITEM_ENTRY,
    CLAP_CONTEXT_MENU_ITEM_SEPARATOR, CLAP_CONTEXT_MENU_TARGET_KIND_GLOBAL,
    CLAP_CONTEXT_MENU_TARGET_KIND_PARAM, clap_context_menu_builder, clap_context_menu_check_entry,
    clap_context_menu_entry, clap_context_menu_submenu, clap_context_menu_target,
    clap_plugin_context_menu,
};
use clap_sys::id::clap_id;
use clap_sys::plugin::clap_plugin;
use nova_plugin_api::{ContextMenuItem, ContextMenuTarget, PluginContextMenuExtension};

use super::ffi::ffi_bool;
use super::{PluginInstanceState, Via};

pub(super) static CONTEXT_MENU: clap_plugin_context_menu = clap_plugin_context_menu {
    populate: Some(populate),
    perform: Some(perform),
};

/// The plugin's context-menu capability, for `callback`.
///
/// # Safety
///
/// As [`PluginInstanceState::from_plugin`].
unsafe fn extension<'a>(
    plugin: *const clap_plugin,
    callback: &str,
) -> Option<&'a dyn PluginContextMenuExtension> {
    // SAFETY: guaranteed by the caller.
    unsafe {
        PluginInstanceState::extension(plugin, callback, Via::MainThread, |runtime| {
            runtime.context_menu.as_ref()
        })
    }
    .map(|(_, extension)| extension)
}

/// The host's target as the core's: null is the global context, as CLAP says of both
/// `populate` and `perform`. `None` for a kind CLAP adds later.
///
/// # Safety
///
/// `target` must be null or a `clap_context_menu_target` valid for the call.
unsafe fn target_of(target: *const clap_context_menu_target) -> Option<ContextMenuTarget> {
    // SAFETY: guaranteed by the caller.
    let Some(target) = (unsafe { target.as_ref() }) else {
        return Some(ContextMenuTarget::Global);
    };
    match target.kind {
        CLAP_CONTEXT_MENU_TARGET_KIND_GLOBAL => Some(ContextMenuTarget::Global),
        CLAP_CONTEXT_MENU_TARGET_KIND_PARAM => Some(ContextMenuTarget::Param(target.id)),
        _ => None,
    }
}

/// Adds one item through the host's builder. The label lives for the call, as CLAP asks.
///
/// # Safety
///
/// `builder` must be the host's builder for the running `populate` call.
unsafe fn add(builder: &clap_context_menu_builder, item: &ContextMenuItem) -> bool {
    let Some(add_item) = builder.add_item else {
        return false;
    };
    let label = |text: &str| CString::new(text.replace('\0', "")).unwrap_or_default();
    match item {
        // The core's entry has no "checkable" of its own, so an entry is a check entry
        // exactly while it is checked.
        ContextMenuItem::Entry {
            label: text,
            action_id,
            enabled,
            checked: true,
        } => {
            let text = label(text);
            let entry = clap_context_menu_check_entry {
                label: text.as_ptr(),
                is_enabled: *enabled,
                is_checked: true,
                action_id: *action_id as clap_id,
            };
            // SAFETY: the host's builder (caller), with the item data CLAP defines for a
            // check entry; `entry` and its label outlive the call.
            unsafe {
                add_item(
                    builder,
                    CLAP_CONTEXT_MENU_ITEM_CHECK_ENTRY,
                    (&raw const entry).cast::<c_void>(),
                )
            }
        }
        ContextMenuItem::Entry {
            label: text,
            action_id,
            enabled,
            checked: false,
        } => {
            let text = label(text);
            let entry = clap_context_menu_entry {
                label: text.as_ptr(),
                is_enabled: *enabled,
                action_id: *action_id as clap_id,
            };
            // SAFETY: as above, with the item data CLAP defines for an entry.
            unsafe {
                add_item(
                    builder,
                    CLAP_CONTEXT_MENU_ITEM_ENTRY,
                    (&raw const entry).cast::<c_void>(),
                )
            }
        }
        // SAFETY: the host's builder (caller); a separator carries no item data.
        ContextMenuItem::Separator => unsafe {
            add_item(builder, CLAP_CONTEXT_MENU_ITEM_SEPARATOR, std::ptr::null())
        },
        ContextMenuItem::BeginSubmenu { label: text } => {
            let text = label(text);
            let submenu = clap_context_menu_submenu {
                label: text.as_ptr(),
                is_enabled: true,
            };
            // SAFETY: as above, with the item data CLAP defines for a submenu.
            unsafe {
                add_item(
                    builder,
                    CLAP_CONTEXT_MENU_ITEM_BEGIN_SUBMENU,
                    (&raw const submenu).cast::<c_void>(),
                )
            }
        }
        // SAFETY: the host's builder (caller); ending a submenu carries no item data.
        ContextMenuItem::EndSubmenu => unsafe {
            add_item(
                builder,
                CLAP_CONTEXT_MENU_ITEM_END_SUBMENU,
                std::ptr::null(),
            )
        },
    }
}

/// Adds `items` in order, stopping at the first one the host refuses. Whatever happens, the
/// host's menu is left balanced: submenus still open when the items run out or one is
/// refused are closed, and an end with no submenu open is skipped. False when the host
/// refused an item.
///
/// # Safety
///
/// `builder` must be the host's builder for the running `populate` call.
unsafe fn add_all(builder: &clap_context_menu_builder, items: &[ContextMenuItem]) -> bool {
    let mut open_submenus = 0_u32;
    let mut complete = true;
    for item in items {
        if matches!(item, ContextMenuItem::EndSubmenu) && open_submenus == 0 {
            log::warn!("context_menu.populate: the plugin ended a submenu it never began");
            continue;
        }
        // SAFETY: guaranteed by the caller.
        if !unsafe { add(builder, item) } {
            complete = false;
            break;
        }
        match item {
            ContextMenuItem::BeginSubmenu { .. } => open_submenus += 1,
            ContextMenuItem::EndSubmenu => open_submenus -= 1,
            ContextMenuItem::Entry { .. } | ContextMenuItem::Separator => {}
        }
    }
    for _ in 0..open_submenus {
        // SAFETY: guaranteed by the caller.
        unsafe { add(builder, &ContextMenuItem::EndSubmenu) };
    }
    complete
}

unsafe extern "C" fn populate(
    plugin: *const clap_plugin,
    target: *const clap_context_menu_target,
    builder: *const clap_context_menu_builder,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(extension) = (unsafe { extension(plugin, "context_menu.populate") }) else {
            return false;
        };
        // SAFETY: the host's target and builder for the call, or null.
        let (Some(target), Some(builder)) = (unsafe { (target_of(target), builder.as_ref()) })
        else {
            log::warn!("context_menu.populate: unknown target kind or null builder");
            return false;
        };
        // SAFETY: `builder` is the host's for this call.
        unsafe { add_all(builder, &extension.items(target)) }
    })
}

unsafe extern "C" fn perform(
    plugin: *const clap_plugin,
    target: *const clap_context_menu_target,
    action_id: clap_id,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(extension) = (unsafe { extension(plugin, "context_menu.perform") }) else {
            return false;
        };
        // SAFETY: the host's target for the call, or null.
        let Some(target) = (unsafe { target_of(target) }) else {
            log::warn!("context_menu.perform: unknown target kind");
            return false;
        };
        extension.perform(target, action_id)
    })
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use clap_sys::ext::context_menu::clap_context_menu_item_kind;

    use super::*;

    /// A host builder that records each item's kind and refuses the `refuse_at`th call.
    struct Recorder {
        kinds: RefCell<Vec<clap_context_menu_item_kind>>,
        calls: Cell<usize>,
        refuse_at: Option<usize>,
    }

    unsafe extern "C" fn record(
        builder: *const clap_context_menu_builder,
        kind: clap_context_menu_item_kind,
        _data: *const c_void,
    ) -> bool {
        // SAFETY: `ctx` is the `Recorder` the test put there, alive for the test.
        let recorder = unsafe { &*(*builder).ctx.cast::<Recorder>() };
        let call = recorder.calls.replace(recorder.calls.get() + 1);
        if recorder.refuse_at == Some(call) {
            return false;
        }
        recorder.kinds.borrow_mut().push(kind);
        true
    }

    fn populate_with(
        items: &[ContextMenuItem],
        refuse_at: Option<usize>,
    ) -> (bool, Vec<clap_context_menu_item_kind>) {
        let recorder = Recorder {
            kinds: RefCell::new(Vec::new()),
            calls: Cell::new(0),
            refuse_at,
        };
        let builder = clap_context_menu_builder {
            ctx: (&raw const recorder).cast_mut().cast(),
            add_item: Some(record),
            supports: None,
        };
        // SAFETY: `builder` is a complete builder whose callback only touches `recorder`.
        let complete = unsafe { add_all(&builder, items) };
        (complete, recorder.kinds.into_inner())
    }

    fn entry(checked: bool) -> ContextMenuItem {
        ContextMenuItem::Entry {
            label: "Item".to_string(),
            action_id: 1,
            enabled: true,
            checked,
        }
    }

    fn submenu() -> ContextMenuItem {
        ContextMenuItem::BeginSubmenu {
            label: "More".to_string(),
        }
    }

    #[test]
    fn a_null_target_is_the_global_context() {
        let target = |kind, id| clap_context_menu_target { kind, id };
        let param = target(CLAP_CONTEXT_MENU_TARGET_KIND_PARAM, 7);
        let global = target(CLAP_CONTEXT_MENU_TARGET_KIND_GLOBAL, 7);
        let unknown = target(99, 7);
        // SAFETY: null, or a target that lives for the call.
        unsafe {
            assert_eq!(target_of(std::ptr::null()), Some(ContextMenuTarget::Global));
            assert_eq!(
                target_of(&raw const global),
                Some(ContextMenuTarget::Global)
            );
            assert_eq!(
                target_of(&raw const param),
                Some(ContextMenuTarget::Param(7))
            );
            assert_eq!(target_of(&raw const unknown), None);
        }
    }

    #[test]
    fn items_reach_the_host_in_order_with_their_kinds() {
        let items = [
            entry(false),
            entry(true),
            ContextMenuItem::Separator,
            submenu(),
            entry(false),
            ContextMenuItem::EndSubmenu,
        ];
        let (complete, kinds) = populate_with(&items, None);
        assert!(complete);
        assert_eq!(
            kinds,
            [
                CLAP_CONTEXT_MENU_ITEM_ENTRY,
                CLAP_CONTEXT_MENU_ITEM_CHECK_ENTRY,
                CLAP_CONTEXT_MENU_ITEM_SEPARATOR,
                CLAP_CONTEXT_MENU_ITEM_BEGIN_SUBMENU,
                CLAP_CONTEXT_MENU_ITEM_ENTRY,
                CLAP_CONTEXT_MENU_ITEM_END_SUBMENU,
            ]
        );
    }

    #[test]
    fn a_refused_item_inside_a_submenu_still_closes_the_submenu() {
        let items = [
            submenu(),
            submenu(),
            entry(false),
            ContextMenuItem::EndSubmenu,
            ContextMenuItem::EndSubmenu,
        ];
        // The host takes both submenu openings and refuses the entry.
        let (complete, kinds) = populate_with(&items, Some(2));
        assert!(!complete);
        assert_eq!(
            kinds,
            [
                CLAP_CONTEXT_MENU_ITEM_BEGIN_SUBMENU,
                CLAP_CONTEXT_MENU_ITEM_BEGIN_SUBMENU,
                CLAP_CONTEXT_MENU_ITEM_END_SUBMENU,
                CLAP_CONTEXT_MENU_ITEM_END_SUBMENU,
            ]
        );
    }

    #[test]
    fn unbalanced_plugin_items_leave_the_host_menu_balanced() {
        let (complete, kinds) = populate_with(
            &[ContextMenuItem::EndSubmenu, submenu(), entry(false)],
            None,
        );
        assert!(complete);
        assert_eq!(
            kinds,
            [
                CLAP_CONTEXT_MENU_ITEM_BEGIN_SUBMENU,
                CLAP_CONTEXT_MENU_ITEM_ENTRY,
                CLAP_CONTEXT_MENU_ITEM_END_SUBMENU,
            ]
        );
    }
}
