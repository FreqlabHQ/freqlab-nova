//! The plugin-side extensions Nova's own plugins don't offer, against a small fixture
//! plugin (`tests/fixtures/menu_plugin.rs`): its own context menu, read through a builder
//! and acted on, the host's own items shown in it and performed, and file descriptors it
//! asks the host to watch (posix-fd-support); and the same menus through the
//! format-neutral interface.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "test-only FFI calls, not documented one by one"
)]

mod common;

use nova_plugin_host::{
    ClapInstance, ContextMenuTarget, HostError, HostInfo, HostedPlugin, MenuChoice, MenuItem,
};

#[test]
fn the_host_reads_a_plugins_own_context_menu_and_runs_its_actions() {
    let dir = common::scratch("menu");
    let (bundle, binary) = common::menu_plugin(&dir);
    let mut plugin =
        ClapInstance::load(&bundle, "com.nova.test.menu", &HostInfo::default()).unwrap();
    let menu = plugin.context_menu(ContextMenuTarget::Param(7)).unwrap();
    assert_eq!(
        menu,
        [
            MenuItem::Title {
                title: "Parameter".into(),
                enabled: true
            },
            MenuItem::Entry {
                label: "Reset".into(),
                enabled: true,
                action: 1
            },
            MenuItem::Check {
                label: "Lock".into(),
                enabled: true,
                checked: true,
                action: 2
            },
            MenuItem::Separator,
            MenuItem::Submenu {
                label: "More".into(),
                enabled: true,
                items: vec![MenuItem::Entry {
                    label: "About".into(),
                    enabled: false,
                    action: 3
                }]
            },
        ]
    );
    let global = plugin.context_menu(ContextMenuTarget::Global).unwrap();
    assert_eq!(
        global[0],
        MenuItem::Title {
            title: "Fixture".into(),
            enabled: true
        }
    );
    plugin
        .perform_context_menu_action(ContextMenuTarget::Param(7), 2)
        .unwrap();
    assert_eq!(
        plugin.perform_context_menu_action(ContextMenuTarget::Param(7), 99),
        Err(HostError::Refused("context-menu.perform"))
    );
    // SAFETY: the fixture's test hook, from the library the host already loaded.
    let library = unsafe { libloading::Library::new(&binary) }.unwrap();
    let last: libloading::Symbol<unsafe extern "C" fn() -> u32> =
        unsafe { library.get(b"nova_fixture_last_action\0") }.unwrap();
    assert_eq!(unsafe { last() }, 99, "the last action reached the plugin");
}

#[test]
fn a_plugin_shows_the_hosts_own_menu_items_and_the_host_hears_which_was_chosen() {
    use nova_plugin_host::HostRequest;
    let dir = common::scratch("host-menu");
    let (bundle, binary) = common::menu_plugin(&dir);
    let mut plugin =
        ClapInstance::load(&bundle, "com.nova.test.menu", &HostInfo::default()).unwrap();
    plugin.set_context_menu_items(vec![
        MenuItem::Title {
            title: "Host".into(),
            enabled: true,
        },
        MenuItem::Entry {
            label: "Learn MIDI".into(),
            enabled: true,
            action: 100,
        },
        MenuItem::Separator,
        MenuItem::Submenu {
            label: "Automation".into(),
            enabled: true,
            items: vec![MenuItem::Check {
                label: "Show lane".into(),
                enabled: true,
                checked: true,
                action: 101,
            }],
        },
    ]);
    // SAFETY: the fixture's test hooks.
    let library = unsafe { libloading::Library::new(&binary) }.unwrap();
    let menu: libloading::Symbol<unsafe extern "C" fn(u32, *mut u8, usize) -> isize> =
        unsafe { library.get(b"nova_fixture_host_menu\0") }.unwrap();
    let perform: libloading::Symbol<unsafe extern "C" fn(u32, u32) -> bool> =
        unsafe { library.get(b"nova_fixture_host_perform\0") }.unwrap();
    let mut text = vec![0_u8; 1024];
    let length = unsafe { menu(7, text.as_mut_ptr(), text.len()) };
    assert!(length > 0, "{length}");
    text.truncate(length as usize);
    assert_eq!(
        String::from_utf8(text).unwrap(),
        "title Host\nentry Learn MIDI true 100\nseparator\nbegin Automation\n\
         check Show lane true 101\nend\n"
    );
    plugin.poll();
    assert!(unsafe { perform(7, 101) }, "a host item, in the submenu");
    assert!(!unsafe { perform(7, 55) }, "not a host item");
    assert_eq!(
        plugin.poll(),
        [HostRequest::ContextMenuAction {
            target: ContextMenuTarget::Param(7),
            action: 101
        }]
    );
}

/// The host's items for the menu tests.
pub(crate) fn host_items() -> Vec<MenuItem> {
    vec![
        MenuItem::Entry {
            label: "Map to Macro 1".into(),
            enabled: true,
            action: 100,
        },
        MenuItem::Entry {
            label: "Learn MIDI".into(),
            enabled: true,
            action: 101,
        },
    ]
}

#[test]
fn a_menu_the_plugin_asks_the_host_for_has_the_hosts_items_then_the_plugins() {
    use nova_plugin_host::HostRequest;
    let dir = common::scratch("popup-menu");
    let (bundle, binary) = common::menu_plugin(&dir);
    let mut plugin =
        ClapInstance::load(&bundle, "com.nova.test.menu", &HostInfo::default()).unwrap();
    let hosted: &mut dyn HostedPlugin = &mut plugin;
    hosted.set_context_menu_items(&host_items());
    let target = ContextMenuTarget::Param(7);
    let menu = hosted.popup_menu(target).unwrap();
    assert_eq!(menu.target, target);
    assert_eq!(menu.host, host_items());
    assert_eq!(menu.plugin.len(), 5, "{:?}", menu.plugin);
    hosted
        .choose_context_menu_item(target, MenuChoice::Plugin(2))
        .unwrap();
    // SAFETY: the fixture's test hook, from the library the host already loaded.
    let library = unsafe { libloading::Library::new(&binary) }.unwrap();
    let last: libloading::Symbol<unsafe extern "C" fn() -> u32> =
        unsafe { library.get(b"nova_fixture_last_action\0") }.unwrap();
    assert_eq!(unsafe { last() }, 2, "the plugin's item reached the plugin");
    hosted.poll();
    hosted
        .choose_context_menu_item(target, MenuChoice::Host(101))
        .unwrap();
    hosted
        .choose_context_menu_item(target, MenuChoice::Dismissed)
        .unwrap();
    assert_eq!(
        hosted.poll(),
        [HostRequest::ContextMenuAction {
            target,
            action: 101
        }],
        "the host's item comes back as when the plugin's own menu runs it"
    );
}

#[cfg(unix)]
#[test]
fn poll_calls_a_plugin_back_when_a_watched_fd_is_ready() {
    use std::io::Write;
    let dir = common::scratch("fds");
    let (bundle, binary) = common::menu_plugin(&dir);
    let mut plugin =
        ClapInstance::load(&bundle, "com.nova.test.menu", &HostInfo::default()).unwrap();
    // SAFETY: the fixture's test hooks.
    let library = unsafe { libloading::Library::new(&binary) }.unwrap();
    let register: libloading::Symbol<unsafe extern "C" fn(i32) -> bool> =
        unsafe { library.get(b"nova_fixture_register_fd\0") }.unwrap();
    let unregister: libloading::Symbol<unsafe extern "C" fn(i32) -> bool> =
        unsafe { library.get(b"nova_fixture_unregister_fd\0") }.unwrap();
    let events: libloading::Symbol<unsafe extern "C" fn() -> u64> =
        unsafe { library.get(b"nova_fixture_fd_events\0") }.unwrap();
    let (reader, mut writer) = std::io::pipe().unwrap();
    use std::os::fd::AsRawFd;
    let fd = reader.as_raw_fd();
    assert!(unsafe { register(fd) });
    assert!(!unsafe { register(fd) }, "an fd is registered once");
    assert_eq!(plugin.posix_fds(), [(fd, 1 | 4)]);
    plugin.poll();
    assert_eq!(unsafe { events() } >> 32, 0, "nothing to read yet");
    writer.write_all(b"x").unwrap();
    plugin.poll();
    let seen = unsafe { events() };
    assert_eq!(seen >> 32, 1, "on_fd ran once");
    assert_eq!(seen & 0xffff_ffff, 1, "readable");
    assert!(unsafe { unregister(fd) });
    assert!(plugin.posix_fds().is_empty());
    plugin.poll();
    assert_eq!(unsafe { events() } >> 32, 1, "no calls once unregistered");
}
