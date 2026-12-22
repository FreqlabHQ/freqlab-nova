//! The plugin's own items in the host's context menus (`IContextMenuTarget`), next to the
//! host's (automation, MIDI learn) that `IComponentHandler3::createContextMenu` lists.

use std::sync::Arc;

use nova_plugin_api::{ContextMenuItem, ContextMenuTarget, PluginContextMenuExtension};
use vst3::Steinberg::Vst::IContextMenuItem_::Flags_::{
    kIsChecked, kIsDisabled, kIsGroupEnd, kIsGroupStart, kIsSeparator,
};
use vst3::Steinberg::Vst::{
    IContextMenu, IContextMenuItem, IContextMenuTarget, IContextMenuTargetTrait, IContextMenuTrait,
};
use vst3::Steinberg::{int32, kResultFalse, kResultOk, tresult};
use vst3::{Class, ComPtr, ComWrapper};

use crate::guard;
use crate::text::copy_utf16;

struct Target {
    extension: Arc<dyn PluginContextMenuExtension>,
    target: ContextMenuTarget,
}

impl Class for Target {
    type Interfaces = (IContextMenuTarget,);
}

impl IContextMenuTargetTrait for Target {
    unsafe fn executeMenuItem(&self, tag: int32) -> tresult {
        guard(
            "vst3 IContextMenuTarget::executeMenuItem",
            kResultFalse,
            || {
                let Ok(action) = u32::try_from(tag) else {
                    return kResultFalse;
                };
                crate::guard("context menu", kResultFalse, || {
                    if self.extension.perform(self.target, action) {
                        kResultOk
                    } else {
                        kResultFalse
                    }
                })
            },
        )
    }
}

/// Appends the plugin's items for `target` to a host menu. `[main-thread]`
pub(crate) fn add_plugin_items(
    menu: &ComPtr<IContextMenu>,
    extension: &Arc<dyn PluginContextMenuExtension>,
    target: ContextMenuTarget,
) {
    let items = extension.items(target);
    if items.is_empty() {
        return;
    }
    let Some(handler) = ComWrapper::new(Target {
        extension: extension.clone(),
        target,
    })
    .to_com_ptr::<IContextMenuTarget>() else {
        return;
    };
    for item in items {
        // SAFETY: plain data.
        let mut entry: IContextMenuItem = unsafe { std::mem::zeroed() };
        match item {
            ContextMenuItem::Entry {
                label,
                action_id,
                enabled,
                checked,
            } => {
                copy_utf16(&label, &mut entry.name);
                entry.tag = action_id as int32;
                if !enabled {
                    entry.flags |= kIsDisabled as int32;
                }
                if checked {
                    entry.flags |= kIsChecked as int32;
                }
            }
            ContextMenuItem::Separator => entry.flags = kIsSeparator as int32,
            ContextMenuItem::BeginSubmenu { label } => {
                copy_utf16(&label, &mut entry.name);
                entry.flags = kIsGroupStart as int32;
            }
            ContextMenuItem::EndSubmenu => entry.flags = kIsGroupEnd as int32,
        }
        // SAFETY: the host's menu; it keeps its own reference to the target.
        unsafe { menu.addItem(&entry, handler.as_ptr()) };
    }
}
