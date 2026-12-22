//! Windows' Audio/MIDI settings menus ([`crate::settings_menu`]) for a plugin without a web
//! editor: popups of the Audio menu, refilled from the app each time one opens
//! (`WM_INITMENUPOPUP`). Their items' command IDs start at [`FIRST_ID`], a block of
//! [`IDS_PER_MENU`] for each menu.

use std::cell::RefCell;

use ::windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DeleteMenu, GetMenuItemCount, HMENU, MENU_ITEM_FLAGS,
    MF_BYPOSITION, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
};
use ::windows::core::{HSTRING, PCWSTR};

use crate::settings_menu::{Entry, SettingsAction, SettingsMenu, entries};
use crate::settings_view::SettingsView;

/// The first settings item's command ID, above the app's own commands.
const FIRST_ID: u16 = 0x1000;
/// Items a settings menu can show; more (a system with hundreds of MIDI ports) are left
/// out, with a warning.
const IDS_PER_MENU: u16 = 0x100;

/// A settings popup, and the action of each of its items by position.
struct Filled {
    kind: SettingsMenu,
    menu: HMENU,
    actions: Vec<Option<SettingsAction>>,
}

thread_local! {
    static MENUS: RefCell<Vec<Filled>> = const { RefCell::new(Vec::new()) };
}

/// Appends the `kinds` popups to `parent` (the Audio menu), empty until they open.
pub(super) fn append(parent: HMENU, kinds: &[SettingsMenu]) -> ::windows::core::Result<()> {
    for &kind in kinds {
        // SAFETY: a fresh popup, owned by `parent` once appended.
        let menu = unsafe { CreatePopupMenu()? };
        // SAFETY: `parent` is a menu the caller made; the title is null-terminated.
        unsafe {
            AppendMenuW(
                parent,
                MF_POPUP,
                menu.0 as usize,
                &HSTRING::from(kind.title()),
            )?;
        }
        MENUS.with(|menus| {
            menus.borrow_mut().push(Filled {
                kind,
                menu,
                actions: Vec::new(),
            });
        });
    }
    Ok(())
}

/// Which settings menu `menu` is, if any.
pub(super) fn kind(menu: HMENU) -> Option<SettingsMenu> {
    MENUS.with(|menus| {
        menus
            .borrow()
            .iter()
            .find(|filled| filled.menu == menu)
            .map(|filled| filled.kind)
    })
}

/// Refills `menu`, the `kind` settings menu, for `view`.
pub(super) fn fill(kind: SettingsMenu, menu: HMENU, view: &SettingsView) {
    let Some(index) =
        MENUS.with(|menus| menus.borrow().iter().position(|filled| filled.kind == kind))
    else {
        return;
    };
    // SAFETY: a popup of ours; each pass removes its first item until none is left.
    unsafe {
        while GetMenuItemCount(Some(menu)) > 0 {
            if DeleteMenu(menu, 0, MF_BYPOSITION).is_err() {
                break;
            }
        }
    }
    let first = FIRST_ID + index as u16 * IDS_PER_MENU;
    let entries = entries(kind, view);
    if entries.len() > usize::from(IDS_PER_MENU) {
        log::warn!(
            "{}: showing {IDS_PER_MENU} of {} items",
            kind.title(),
            entries.len()
        );
    }
    let mut actions = Vec::new();
    for entry in entries.into_iter().take(usize::from(IDS_PER_MENU)) {
        let id = first + actions.len() as u16;
        // SAFETY: a popup of ours; titles are null-terminated.
        let appended = unsafe {
            match &entry {
                Entry::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()),
                Entry::Item {
                    title,
                    checked,
                    action,
                } => {
                    let mut flags: MENU_ITEM_FLAGS = MF_STRING;
                    if *checked {
                        flags |= MF_CHECKED;
                    }
                    if action.is_none() {
                        flags |= MF_GRAYED;
                    }
                    // `&` starts a mnemonic in a menu title; `&&` is a literal one.
                    let title = title.replace('&', "&&");
                    AppendMenuW(menu, flags, usize::from(id), &HSTRING::from(title))
                }
            }
        };
        if let Err(error) = appended {
            log::warn!("{}: an item wasn't added: {error}", kind.title());
        }
        actions.push(match entry {
            Entry::Item { action, .. } => action,
            Entry::Separator => None,
        });
    }
    MENUS.with(|menus| {
        if let Some(filled) = menus.borrow_mut().get_mut(index) {
            filled.actions = actions;
        }
    });
}

/// What the item with command `id` does, when it is a settings item.
pub(super) fn chosen(id: u16) -> Option<SettingsAction> {
    let offset = id.checked_sub(FIRST_ID)?;
    let (menu, item) = (
        usize::from(offset / IDS_PER_MENU),
        usize::from(offset % IDS_PER_MENU),
    );
    MENUS.with(|menus| {
        menus
            .borrow()
            .get(menu)
            .and_then(|filled| filled.actions.get(item).cloned().flatten())
    })
}
