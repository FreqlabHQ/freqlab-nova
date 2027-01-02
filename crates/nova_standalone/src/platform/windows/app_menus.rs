//! Windows' face of the menus that follow the plugin ([`crate::menu`]): popups of the menu
//! bar and the Audio menu, refilled from the app each time one opens (`WM_INITMENUPOPUP`),
//! and the context menus the editor asks for, tracked over it. Bar and Audio items' command
//! IDs start at [`FIRST_ID`], a block of [`IDS_PER_MENU`] for each menu.

use std::cell::RefCell;

use ::windows::Win32::Foundation::{HWND, POINT};
use ::windows::Win32::Graphics::Gdi::ClientToScreen;
use ::windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DeleteMenu, DestroyMenu, GetMenuItemCount, HMENU,
    MENU_ITEM_FLAGS, MF_BYPOSITION, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
};
use ::windows::core::{HSTRING, PCWSTR};

use crate::menu::{AppMenu, MenuAction, MenuEntry};

/// The first item's command ID, above the app's own commands and the settings menus'.
const FIRST_ID: u16 = 0x2000;
/// Items a menu can show, its submenus' included; more are left out, with a warning.
const IDS_PER_MENU: u16 = 0x400;

/// A menu of ours and the action of each of its items (submenus' too) by ID offset.
struct Filled {
    kind: AppMenu,
    menu: HMENU,
    actions: Vec<MenuAction>,
}

thread_local! {
    static MENUS: RefCell<Vec<Filled>> = const { RefCell::new(Vec::new()) };
}

/// Appends an empty `kind` popup to `parent`, filled as it opens.
pub(super) fn append(parent: HMENU, kind: AppMenu) -> ::windows::core::Result<()> {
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
    Ok(())
}

/// Which of our menus `menu` is, if any.
pub(super) fn kind(menu: HMENU) -> Option<AppMenu> {
    MENUS.with(|menus| {
        menus
            .borrow()
            .iter()
            .find(|filled| filled.menu == menu)
            .map(|filled| filled.kind)
    })
}

/// Appends `entries` to `menu` (submenus as new popups), each item's ID `first` plus its
/// index in `actions`, up to `limit` actions.
fn add_entries(
    menu: HMENU,
    entries: Vec<MenuEntry>,
    first: u16,
    limit: usize,
    actions: &mut Vec<MenuAction>,
) {
    for entry in entries {
        // SAFETY: a popup of ours; titles are null-terminated.
        let appended = unsafe {
            match entry {
                MenuEntry::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()),
                MenuEntry::Item {
                    title,
                    checked,
                    action,
                } => {
                    let mut flags: MENU_ITEM_FLAGS = MF_STRING;
                    if checked {
                        flags |= MF_CHECKED;
                    }
                    let id = match action {
                        Some(action) if actions.len() < limit => {
                            actions.push(action);
                            usize::from(first) + actions.len() - 1
                        }
                        Some(_) => {
                            log::warn!("a menu has more than {limit} items; \"{title}\" left out");
                            continue;
                        }
                        None => {
                            flags |= MF_GRAYED;
                            0
                        }
                    };
                    AppendMenuW(menu, flags, id, &HSTRING::from(escape(&title)))
                }
                MenuEntry::Submenu { title, entries } => match CreatePopupMenu() {
                    Ok(submenu) => {
                        add_entries(submenu, entries, first, limit, actions);
                        AppendMenuW(
                            menu,
                            MF_POPUP,
                            submenu.0 as usize,
                            &HSTRING::from(escape(&title)),
                        )
                    }
                    Err(error) => Err(error),
                },
            }
        };
        if let Err(error) = appended {
            log::warn!("a menu item wasn't added: {error}");
        }
    }
}

/// `&` starts a mnemonic in a menu title; `&&` is a literal one.
fn escape(title: &str) -> String {
    title.replace('&', "&&")
}

/// Refills `menu`, the `kind` menu, with `entries`.
pub(super) fn fill(kind: AppMenu, menu: HMENU, entries: Vec<MenuEntry>) {
    let Some(index) =
        MENUS.with(|menus| menus.borrow().iter().position(|filled| filled.kind == kind))
    else {
        return;
    };
    // SAFETY: a popup of ours; each pass removes (and, for a submenu, destroys) its first
    // item until none is left.
    unsafe {
        while GetMenuItemCount(Some(menu)) > 0 {
            if DeleteMenu(menu, 0, MF_BYPOSITION).is_err() {
                break;
            }
        }
    }
    let mut actions = Vec::new();
    let first = FIRST_ID + index as u16 * IDS_PER_MENU;
    add_entries(
        menu,
        entries,
        first,
        usize::from(IDS_PER_MENU),
        &mut actions,
    );
    MENUS.with(|menus| {
        if let Some(filled) = menus.borrow_mut().get_mut(index) {
            filled.actions = actions;
        }
    });
}

/// What the item with command `id` does, when it is one of ours.
pub(super) fn chosen(id: u16) -> Option<MenuAction> {
    let offset = id.checked_sub(FIRST_ID)?;
    let (menu, item) = (
        usize::from(offset / IDS_PER_MENU),
        usize::from(offset % IDS_PER_MENU),
    );
    MENUS.with(|menus| {
        menus
            .borrow()
            .get(menu)
            .and_then(|filled| filled.actions.get(item).cloned())
    })
}

/// Shows `entries` as a context menu at `(x, y)` (pixels from the top left of `window`'s
/// client area) and waits for the user: the action they chose, if any.
pub(super) fn popup(window: HWND, entries: Vec<MenuEntry>, x: i32, y: i32) -> Option<MenuAction> {
    // SAFETY: a fresh popup, destroyed below with its submenus.
    let menu = unsafe { CreatePopupMenu() }.ok()?;
    let mut actions = Vec::new();
    // IDs from 1: 0 is what tracking returns when nothing was chosen.
    add_entries(menu, entries, 1, usize::from(u16::MAX - 1), &mut actions);
    let mut point = POINT { x, y };
    // SAFETY: a window of this thread, the popup just built; the menu returns the chosen
    // ID rather than posting it.
    let chosen = unsafe {
        let _ = ClientToScreen(window, &mut point);
        let chosen = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON).0,
            point.x,
            point.y,
            window,
            None,
        );
        let _ = DestroyMenu(menu);
        chosen.0
    };
    let index = usize::try_from(chosen).ok()?.checked_sub(1)?;
    actions.into_iter().nth(index)
}
