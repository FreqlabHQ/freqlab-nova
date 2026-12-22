//! macOS's Audio/MIDI settings menus ([`crate::settings_menu`]) for a plugin without a web
//! editor: submenus of the Audio menu, refilled from the app each time one opens
//! (`menuNeedsUpdate:`), whose items send `chooseSetting:` with their index as the tag.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{
    NSControlStateValueOff, NSControlStateValueOn, NSEventModifierFlags, NSMenu, NSMenuDelegate,
    NSMenuItem,
};
use objc2_foundation::NSString;

use crate::settings_menu::{Entry, SettingsAction, SettingsMenu, entries};
use crate::settings_view::SettingsView;

/// A settings submenu, and the action of each of its items by index.
struct Filled {
    kind: SettingsMenu,
    menu: Retained<NSMenu>,
    actions: Vec<Option<SettingsAction>>,
}

thread_local! {
    static MENUS: RefCell<Vec<Filled>> = const { RefCell::new(Vec::new()) };
}

/// Items holding the `kinds` submenus, for the Audio menu. `delegate` fills them as they
/// open and receives their items' `chooseSetting:`.
pub(super) fn holders(
    mtm: MainThreadMarker,
    kinds: &[SettingsMenu],
    delegate: &ProtocolObject<dyn NSMenuDelegate>,
) -> Vec<Retained<NSMenuItem>> {
    kinds
        .iter()
        .map(|&kind| {
            let title = NSString::from_str(kind.title());
            let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &title);
            menu.setDelegate(Some(delegate));
            let holder = NSMenuItem::new(mtm);
            holder.setTitle(&title);
            holder.setSubmenu(Some(&menu));
            MENUS.with(|menus| {
                menus.borrow_mut().push(Filled {
                    kind,
                    menu,
                    actions: Vec::new(),
                });
            });
            holder
        })
        .collect()
}

/// Which settings menu `menu` is, if any.
pub(super) fn kind(menu: &NSMenu) -> Option<SettingsMenu> {
    MENUS.with(|menus| {
        menus
            .borrow()
            .iter()
            .find(|filled| std::ptr::eq(&*filled.menu, menu))
            .map(|filled| filled.kind)
    })
}

/// Refills `menu`, the `kind` settings menu, for `view`; its items send `chooseSetting:`
/// to `target`.
pub(super) fn fill(
    mtm: MainThreadMarker,
    kind: SettingsMenu,
    menu: &NSMenu,
    target: &AnyObject,
    view: &SettingsView,
) {
    menu.removeAllItems();
    let mut actions = Vec::new();
    for entry in entries(kind, view) {
        let item = match entry {
            Entry::Separator => {
                actions.push(None);
                NSMenuItem::separatorItem(mtm)
            }
            Entry::Item {
                title,
                checked,
                action,
            } => {
                let selector = action.is_some().then_some(sel!(chooseSetting:));
                let item = super::macos::item(
                    mtm,
                    &title,
                    selector,
                    "",
                    NSEventModifierFlags::empty(),
                    selector.map(|_| target),
                );
                item.setTag(actions.len() as isize);
                item.setState(if checked {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
                actions.push(action);
                item
            }
        };
        menu.addItem(&item);
    }
    MENUS.with(|menus| {
        if let Some(filled) = menus
            .borrow_mut()
            .iter_mut()
            .find(|filled| filled.kind == kind)
        {
            filled.actions = actions;
        }
    });
}

/// `chooseSetting:`: what `item` does.
pub(super) fn chosen(item: &NSMenuItem) -> Option<SettingsAction> {
    // SAFETY: the menu an item of ours is in, read on the main thread.
    let menu = unsafe { item.menu() }?;
    let index = usize::try_from(item.tag()).ok()?;
    MENUS.with(|menus| {
        menus
            .borrow()
            .iter()
            .find(|filled| std::ptr::eq(&*filled.menu, &*menu))
            .and_then(|filled| filled.actions.get(index).cloned().flatten())
    })
}
