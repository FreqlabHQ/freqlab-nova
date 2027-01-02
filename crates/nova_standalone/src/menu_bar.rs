//! The menu bar the app draws itself (Linux): its menus and their items, as the Windows
//! window's bar has them (File, Presets, Plugin, Audio, Help), built from the same models:
//! the app's commands, the menus that follow the plugin ([`crate::menu`]) and the settings
//! menus ([`crate::settings_menu`]). A menu's items are read each time it opens, so they
//! are current.

#![cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "Linux's; compiled elsewhere for its tests")
)]

use crate::app::App;
use crate::drawn_menu::Row;
use crate::menu::{AppMenu, MenuAction, MenuEntry};
use crate::settings_menu::{self, SettingsAction, SettingsMenu};

/// The app's own commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    LoadState,
    SaveState,
    ResetState,
    Quit,
    MuteInput,
    PlayStop,
    Rewind,
    Loop,
    Record,
    About,
}

/// What choosing an item of the bar's menus does.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum BarAction {
    Command(Command),
    /// An item of a menu that follows the plugin, or of a context menu.
    Menu(MenuAction),
    Settings(SettingsAction),
    /// Closes a notice.
    Dismiss,
}

/// A menu of the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BarMenu {
    File,
    App(AppMenu),
    Audio,
    Help,
}

impl BarMenu {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::App(menu) => menu.title(),
            Self::Audio => "Audio",
            Self::Help => "Help",
        }
    }
}

/// The bar's menus for an app with `menus` ([`App::app_menus`]), in order.
pub(crate) fn bar_menus(menus: &[AppMenu]) -> Vec<BarMenu> {
    let mut bar = vec![BarMenu::File];
    bar.extend(
        AppMenu::BAR
            .into_iter()
            .filter(|menu| menus.contains(menu))
            .map(BarMenu::App),
    );
    bar.extend([BarMenu::Audio, BarMenu::Help]);
    bar
}

/// A key with Ctrl (and Shift) held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shortcut {
    /// The key's letter, lower case.
    pub(crate) key: char,
    pub(crate) shift: bool,
}

/// The menus' shortcuts, as the items show them.
pub(crate) const SHORTCUTS: [(Shortcut, Command, &str); 3] = [
    (
        Shortcut {
            key: 'o',
            shift: false,
        },
        Command::LoadState,
        "Ctrl+O",
    ),
    (
        Shortcut {
            key: 's',
            shift: true,
        },
        Command::SaveState,
        "Ctrl+Shift+S",
    ),
    (
        Shortcut {
            key: 'q',
            shift: false,
        },
        Command::Quit,
        "Ctrl+Q",
    ),
];

/// The command a shortcut runs.
pub(crate) fn command_for(shortcut: Shortcut) -> Option<Command> {
    SHORTCUTS
        .iter()
        .find(|(taken, ..)| *taken == shortcut)
        .map(|&(_, command, _)| command)
}

fn command(title: impl Into<String>, command: Command) -> Row<BarAction> {
    let shortcut = SHORTCUTS
        .iter()
        .find(|(_, taken, _)| *taken == command)
        .map(|&(.., text)| text);
    Row::Item {
        title: title.into(),
        shortcut,
        checked: false,
        action: Some(BarAction::Command(command)),
    }
}

fn switch(title: &str, on: bool, command: Command) -> Row<BarAction> {
    Row::item(title, on, BarAction::Command(command))
}

/// A menu that follows the plugin, as rows.
pub(crate) fn menu_rows(entries: Vec<MenuEntry>) -> Vec<Row<BarAction>> {
    entries
        .into_iter()
        .map(|entry| match entry {
            MenuEntry::Item {
                title,
                checked,
                action,
            } => Row::Item {
                title,
                shortcut: None,
                checked,
                action: action.map(BarAction::Menu),
            },
            MenuEntry::Separator => Row::Separator,
            MenuEntry::Submenu { title, entries } => Row::Submenu {
                title,
                rows: menu_rows(entries),
            },
        })
        .collect()
}

/// A settings menu as a submenu.
fn settings_submenu(menu: SettingsMenu, entries: Vec<settings_menu::Entry>) -> Row<BarAction> {
    let rows = entries
        .into_iter()
        .map(|entry| match entry {
            settings_menu::Entry::Item {
                title,
                checked,
                action,
            } => Row::Item {
                title,
                shortcut: None,
                checked,
                action: action.map(BarAction::Settings),
            },
            settings_menu::Entry::Separator => Row::Separator,
        })
        .collect();
    Row::Submenu {
        title: menu.title().to_string(),
        rows,
    }
}

/// What the Audio menu shows, read from the app as it opens.
pub(crate) struct AudioMenu {
    pub(crate) device_menus: Vec<(SettingsMenu, Vec<settings_menu::Entry>)>,
    /// `None` when the app takes no input.
    pub(crate) mute_input: Option<bool>,
    pub(crate) port_menus: Vec<(AppMenu, Vec<MenuEntry>)>,
    pub(crate) looping: bool,
    pub(crate) recording: bool,
    pub(crate) transport_menus: Vec<(SettingsMenu, Vec<settings_menu::Entry>)>,
}

/// The Audio menu's rows, in the Windows menu's order: the device settings, Mute Input,
/// the port menus, then the transport.
pub(crate) fn audio_rows(menu: AudioMenu) -> Vec<Row<BarAction>> {
    let mut rows: Vec<Row<BarAction>> = menu
        .device_menus
        .into_iter()
        .map(|(kind, entries)| settings_submenu(kind, entries))
        .collect();
    if let Some(muted) = menu.mute_input {
        rows.push(switch("Mute Input", muted, Command::MuteInput));
    }
    if !menu.port_menus.is_empty() {
        rows.push(Row::Separator);
        rows.extend(
            menu.port_menus
                .into_iter()
                .map(|(kind, entries)| Row::Submenu {
                    title: kind.title().to_string(),
                    rows: menu_rows(entries),
                }),
        );
    }
    rows.push(Row::Separator);
    rows.push(command("Play/Stop", Command::PlayStop));
    rows.push(command("Rewind to Start", Command::Rewind));
    rows.push(switch("Loop", menu.looping, Command::Loop));
    rows.push(switch("Record", menu.recording, Command::Record));
    rows.extend(
        menu.transport_menus
            .into_iter()
            .map(|(kind, entries)| settings_submenu(kind, entries)),
    );
    rows
}

/// The File menu's rows.
pub(crate) fn file_rows() -> Vec<Row<BarAction>> {
    vec![
        command("Load State…", Command::LoadState),
        command("Save State As…", Command::SaveState),
        command("Reset State", Command::ResetState),
        Row::Separator,
        command("Quit", Command::Quit),
    ]
}

/// A notice's rows: its title and text, then OK.
pub(crate) fn notice_rows(title: &str, lines: Vec<String>) -> Vec<Row<BarAction>> {
    let mut rows = vec![Row::Text(title.to_string()), Row::Separator];
    rows.extend(lines.into_iter().map(Row::Text));
    rows.push(Row::Separator);
    rows.push(Row::item("OK", false, BarAction::Dismiss));
    rows
}

impl App {
    /// The items of the bar's `menu` now.
    pub(crate) fn bar_rows(&mut self, menu: BarMenu) -> Vec<Row<BarAction>> {
        match menu {
            BarMenu::File => file_rows(),
            BarMenu::App(kind) => menu_rows(self.menu_entries(kind)),
            BarMenu::Audio => {
                let view = self.settings_view();
                let read = |kinds: &[SettingsMenu]| {
                    kinds
                        .iter()
                        .map(|&kind| (kind, settings_menu::entries(kind, &view)))
                        .collect()
                };
                let menus = self.app_menus();
                let port_menus = AppMenu::AUDIO
                    .into_iter()
                    .filter(|kind| menus.contains(kind))
                    .map(|kind| (kind, self.menu_entries(kind)))
                    .collect();
                audio_rows(AudioMenu {
                    device_menus: read(&SettingsMenu::DEVICE_MENUS),
                    mute_input: self.takes_audio_input().then_some(self.settings.mute_input),
                    port_menus,
                    looping: self.transport.is_looping(),
                    recording: self.transport.is_recording(),
                    transport_menus: read(&SettingsMenu::TRANSPORT_MENUS),
                })
            }
            BarMenu::Help => vec![Row::item(
                format!("About {}", self.descriptor.name),
                false,
                BarAction::Command(Command::About),
            )],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(rows: &[Row<BarAction>]) -> Vec<&str> {
        rows.iter()
            .map(|row| match row {
                Row::Item { title, .. } | Row::Submenu { title, .. } | Row::Text(title) => {
                    title.as_str()
                }
                Row::Separator => "—",
            })
            .collect()
    }

    #[test]
    fn the_bar_has_the_windows_menus_in_their_order() {
        let titles = |menus: &[AppMenu]| {
            bar_menus(menus)
                .into_iter()
                .map(BarMenu::title)
                .collect::<Vec<_>>()
        };
        assert_eq!(titles(&[]), ["File", "Audio", "Help"]);
        assert_eq!(
            titles(&[AppMenu::Plugin, AppMenu::BusConfig, AppMenu::Presets]),
            ["File", "Presets", "Plugin", "Audio", "Help"]
        );
    }

    #[test]
    fn the_file_menu_has_the_state_commands_with_their_shortcuts() {
        let rows = file_rows();
        assert_eq!(
            titles(&rows),
            ["Load State…", "Save State As…", "Reset State", "—", "Quit"]
        );
        let shortcuts: Vec<Option<&str>> = rows
            .iter()
            .map(|row| match row {
                Row::Item { shortcut, .. } => *shortcut,
                _ => None,
            })
            .collect();
        assert_eq!(
            shortcuts,
            [
                Some("Ctrl+O"),
                Some("Ctrl+Shift+S"),
                None,
                None,
                Some("Ctrl+Q")
            ]
        );
    }

    #[test]
    fn shortcuts_run_their_commands() {
        let shortcut = |key, shift| command_for(Shortcut { key, shift });
        assert_eq!(shortcut('o', false), Some(Command::LoadState));
        assert_eq!(shortcut('s', true), Some(Command::SaveState));
        assert_eq!(shortcut('s', false), None);
        assert_eq!(shortcut('q', false), Some(Command::Quit));
    }

    #[test]
    fn the_audio_menu_has_the_windows_menus_items_in_their_order() {
        let label = |text: &str| {
            vec![settings_menu::Entry::Item {
                title: text.into(),
                checked: false,
                action: None,
            }]
        };
        let rows = audio_rows(AudioMenu {
            device_menus: SettingsMenu::DEVICE_MENUS
                .into_iter()
                .map(|kind| (kind, label("x")))
                .collect(),
            mute_input: Some(true),
            port_menus: vec![(
                AppMenu::OutputRouting,
                vec![MenuEntry::item("Off", false, MenuAction::BusConfig(1))],
            )],
            looping: true,
            recording: false,
            transport_menus: SettingsMenu::TRANSPORT_MENUS
                .into_iter()
                .map(|kind| (kind, label("y")))
                .collect(),
        });
        assert_eq!(
            titles(&rows),
            [
                "Audio Device",
                "Sample Rate",
                "Buffer Size",
                "MIDI Inputs",
                "MIDI Outputs",
                "Mute Input",
                "—",
                "Output Routing",
                "—",
                "Play/Stop",
                "Rewind to Start",
                "Loop",
                "Record",
                "Tempo",
                "Time Signature",
            ]
        );
        let checked = |title: &str| {
            rows.iter()
                .any(|row| matches!(row, Row::Item { title: t, checked: true, .. } if t == title))
        };
        assert!(checked("Mute Input") && checked("Loop") && !checked("Record"));
    }

    #[test]
    fn without_input_or_port_menus_the_audio_menu_leaves_them_out() {
        let rows = audio_rows(AudioMenu {
            device_menus: Vec::new(),
            mute_input: None,
            port_menus: Vec::new(),
            looping: false,
            recording: false,
            transport_menus: Vec::new(),
        });
        assert_eq!(
            titles(&rows),
            ["—", "Play/Stop", "Rewind to Start", "Loop", "Record"]
        );
    }

    #[test]
    fn menus_that_follow_the_plugin_keep_their_nesting_and_actions() {
        let rows = menu_rows(vec![
            MenuEntry::item("One", true, MenuAction::SavePreset),
            MenuEntry::label("Heading"),
            MenuEntry::Submenu {
                title: "More".into(),
                entries: vec![MenuEntry::item("Two", false, MenuAction::BusConfig(2))],
            },
        ]);
        assert_eq!(
            rows,
            vec![
                Row::item("One", true, BarAction::Menu(MenuAction::SavePreset)),
                Row::label("Heading"),
                Row::Submenu {
                    title: "More".into(),
                    rows: vec![Row::item(
                        "Two",
                        false,
                        BarAction::Menu(MenuAction::BusConfig(2))
                    )],
                },
            ]
        );
    }

    #[test]
    fn an_app_with_every_menu_fills_the_bar_from_its_models() {
        let folders = crate::app::tests::Folders::new("bar");
        let (mut app, _plugin) = crate::app::tests::launch(&folders);
        let bar: Vec<&str> = bar_menus(&app.app_menus())
            .into_iter()
            .map(BarMenu::title)
            .collect();
        assert_eq!(bar, ["File", "Presets", "Plugin", "Audio", "Help"]);
        let presets = app.bar_rows(BarMenu::App(AppMenu::Presets));
        assert_eq!(presets, menu_rows(app.menu_entries(AppMenu::Presets)));
        let audio = app.bar_rows(BarMenu::Audio);
        let audio = titles(&audio);
        let mute = audio.iter().position(|title| *title == "Mute Input");
        assert_eq!(
            mute.map(|at| &audio[at..at + 6]),
            Some(
                &[
                    "Mute Input",
                    "—",
                    "Bus Configuration",
                    "Channel Layout",
                    "Input Routing",
                    "Output Routing",
                ][..]
            )
        );
        let help = app.bar_rows(BarMenu::Help);
        assert_eq!(titles(&help), [format!("About {}", app.descriptor.name)]);
        app.shutdown();
    }

    #[test]
    fn a_notice_is_its_text_and_ok() {
        let rows = notice_rows("Title", vec!["Line".into()]);
        assert_eq!(titles(&rows), ["Title", "—", "Line", "—", "OK"]);
        assert!(matches!(
            rows.last(),
            Some(Row::Item {
                action: Some(BarAction::Dismiss),
                ..
            })
        ));
    }
}
