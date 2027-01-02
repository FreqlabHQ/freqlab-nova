//! macOS's face of the menus that follow the plugin ([`crate::menu`]): menu-bar and Audio
//! submenus refilled from the app each time one opens (`menuNeedsUpdate:`), and the
//! context menus the editor asks for, popped up over it. Their items send
//! `chooseMenuItem:` with their index among the menu's actions as the tag.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSEventModifierFlags, NSMenu, NSMenuDelegate,
    NSMenuItem, NSView,
};
use objc2_foundation::{NSPoint, NSString};

use crate::menu::{AppMenu, MenuAction, MenuEntry};

/// A menu of ours and the action of each of its items (submenus' too) by tag.
struct Filled {
    /// `None` for a context menu.
    kind: Option<AppMenu>,
    menu: Retained<NSMenu>,
    actions: Vec<MenuAction>,
}

thread_local! {
    static MENUS: RefCell<Vec<Filled>> = const { RefCell::new(Vec::new()) };
}

/// An item holding an empty `kind` menu, filled as it opens by `delegate`.
pub(super) fn holder(
    mtm: MainThreadMarker,
    kind: AppMenu,
    delegate: &ProtocolObject<dyn NSMenuDelegate>,
) -> (Retained<NSMenuItem>, Retained<NSMenu>) {
    let title = NSString::from_str(kind.title());
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &title);
    menu.setDelegate(Some(delegate));
    let holder = NSMenuItem::new(mtm);
    holder.setTitle(&title);
    holder.setSubmenu(Some(&menu));
    MENUS.with(|menus| {
        menus.borrow_mut().push(Filled {
            kind: Some(kind),
            menu: menu.clone(),
            actions: Vec::new(),
        });
    });
    (holder, menu)
}

/// Which of our menus `menu` is, if any.
pub(super) fn kind(menu: &NSMenu) -> Option<AppMenu> {
    MENUS.with(|menus| {
        menus
            .borrow()
            .iter()
            .find(|filled| std::ptr::eq(&*filled.menu, menu))
            .and_then(|filled| filled.kind)
    })
}

/// Adds `entries` to `menu`, items sending `chooseMenuItem:` to `target`, their actions
/// onto `actions`.
fn add_entries(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    entries: Vec<MenuEntry>,
    target: &AnyObject,
    actions: &mut Vec<MenuAction>,
) {
    for entry in entries {
        let item = match entry {
            MenuEntry::Separator => NSMenuItem::separatorItem(mtm),
            MenuEntry::Item {
                title,
                checked,
                action,
            } => {
                let selector = action.is_some().then_some(sel!(chooseMenuItem:));
                let item = super::macos::item(
                    mtm,
                    &title,
                    selector,
                    "",
                    NSEventModifierFlags::empty(),
                    selector.map(|_| target),
                );
                item.setState(if checked {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                if let Some(action) = action {
                    item.setTag(actions.len() as isize);
                    actions.push(action);
                }
                item
            }
            MenuEntry::Submenu { title, entries } => {
                let title = NSString::from_str(&title);
                let submenu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &title);
                add_entries(mtm, &submenu, entries, target, actions);
                let holder = NSMenuItem::new(mtm);
                holder.setTitle(&title);
                holder.setSubmenu(Some(&submenu));
                holder
            }
        };
        menu.addItem(&item);
    }
}

/// Refills `menu`, the `kind` menu, with `entries`.
pub(super) fn fill(
    mtm: MainThreadMarker,
    kind: AppMenu,
    menu: &NSMenu,
    target: &AnyObject,
    entries: Vec<MenuEntry>,
) {
    menu.removeAllItems();
    let mut actions = Vec::new();
    add_entries(mtm, menu, entries, target, &mut actions);
    MENUS.with(|menus| {
        if let Some(filled) = menus
            .borrow_mut()
            .iter_mut()
            .find(|filled| filled.kind == Some(kind))
        {
            filled.actions = actions;
        }
    });
}

/// `chooseMenuItem:`: what `item` does, looked up in the menu of ours it is in (through
/// its submenus).
pub(super) fn chosen(item: &NSMenuItem) -> Option<MenuAction> {
    let index = usize::try_from(item.tag()).ok()?;
    // SAFETY: the menus an item of ours is in, read on the main thread while it shows.
    let mut menu = unsafe { item.menu() };
    while let Some(current) = menu {
        let found = MENUS.with(|menus| {
            menus
                .borrow()
                .iter()
                .find(|filled| std::ptr::eq(&*filled.menu, &*current))
                .map(|filled| filled.actions.get(index).cloned())
        });
        if let Some(action) = found {
            return action;
        }
        // SAFETY: as above.
        menu = unsafe { current.supermenu() };
    }
    None
}

/// Shows `entries` as a context menu at `(x, y)` (points from the top left of `view`).
/// A chosen item sends `chooseMenuItem:` like any other; the menu's actions are kept
/// until the next context menu, however late AppKit sends it.
pub(super) fn popup(
    mtm: MainThreadMarker,
    view: &NSView,
    target: &AnyObject,
    entries: Vec<MenuEntry>,
    x: i32,
    y: i32,
) {
    let menu = NSMenu::new(mtm);
    let mut actions = Vec::new();
    add_entries(mtm, &menu, entries, target, &mut actions);
    MENUS.with(|menus| {
        let mut menus = menus.borrow_mut();
        menus.retain(|filled| filled.kind.is_some());
        menus.push(Filled {
            kind: None,
            menu: menu.clone(),
            actions,
        });
    });
    let height = view.bounds().size.height;
    let y = if view.isFlipped() {
        f64::from(y)
    } else {
        height - f64::from(y)
    };
    menu.popUpMenuPositioningItem_atLocation_inView(
        None,
        NSPoint::new(f64::from(x), y),
        Some(view),
    );
}
