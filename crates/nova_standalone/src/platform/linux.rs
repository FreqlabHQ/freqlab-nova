//! Linux: an X11 window with the menu bar the app draws itself (File, Presets, Plugin,
//! Audio, Help: the Windows window's menus, from the same models) and, below it, the
//! plugin's editor, which runs in its helper process and embeds its view in the window.
//! The editor's context menus are drawn the same way, over it. File dialogs are the
//! desktop's chooser program (`file_chooser`); messages are drawn like menus.
//!
//! No toolkit is linked: libX11 and libXft are opened at run time. Without a display
//! (a server, CI, a Wayland session without Xwayland) the app runs without a window, as
//! `headless` does.
//!
//! One loop waits on the X connection and the plugin's file descriptors at once, serves
//! the plugin's timers, and runs [`App::tick`] every 10 ms.

mod paint;
mod x11;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use nova_plugin_api::{GuiSize, HostWindow};
use x11_dl::xlib;

use super::linux_layout::{
    content_size, desktop_scale, menu_key, opens_menus, restored_position, shortcut,
    shortcut_keysym, snap_to,
};
use super::{STATE_EXTENSION, StateNotice};
use crate::app::{App, EMPTY_SIZE, TICK};
use crate::drawn_menu::{Anchor, BarLayout, MenuStack, Metrics, Outcome, Rect, wrap};
use crate::file_chooser::{FileRequest, OpenDialog};
use crate::menu::{MenuOutcome, PopupMenu};
use crate::menu_bar::{
    BarAction, BarMenu, Command, SHORTCUTS, bar_menus, command_for, notice_rows,
};
use crate::presets::PRESET_EXTENSION;
use crate::settings::WindowFrame;
use paint::Painter;
use x11::{Connection, MainWindow};

pub(crate) fn run(mut app: App) -> ExitCode {
    match Connection::open() {
        Ok(connection) => {
            app.start();
            Session::new(app, connection).run()
        }
        Err(reason) => {
            log::warn!("running without a window: {reason}");
            super::headless::run(app)
        }
    }
}

/// What a file dialog is open for.
enum Purpose {
    LoadState,
    SaveState(Vec<u8>),
    SavePreset,
}

impl Purpose {
    /// What the user is told when it fails.
    fn failure(&self) -> &'static str {
        match self {
            Self::LoadState => "The state didn't load",
            Self::SaveState(_) => "The state wasn't saved",
            Self::SavePreset => "The preset wasn't saved",
        }
    }
}

/// The menus open now.
struct OpenMenus {
    stack: MenuStack<BarAction>,
    /// The bar menu they are, or `None` for a context menu or a notice.
    bar: Option<usize>,
    /// Their windows, one a menu, outermost first.
    windows: Vec<xlib::Window>,
    /// Whether the pointer and keyboard are held for them; asked again each tick until
    /// they are.
    grabbed: bool,
}

struct Session {
    app: App,
    x: Connection,
    window: MainWindow,
    painter: Painter,
    bar_menus: Vec<BarMenu>,
    bar: BarLayout,
    /// The editor's size as last given to it, under the bar.
    content: GuiSize,
    /// A size the window manager kept the window at after the window asked for the
    /// editor's: not asked again, or a tiling window manager and the window would go back
    /// and forth.
    refused: Option<GuiSize>,
    resizable: bool,
    menus: Option<OpenMenus>,
    dialog: Option<(OpenDialog, Purpose)>,
    quit: bool,
}

impl Session {
    /// The window for `app`, started, with its editor in it.
    fn new(mut app: App, x: Connection) -> Self {
        let metrics = Metrics {
            scale: desktop_scale(x.resources().as_deref()),
        };
        let painter = Painter::new(&x, metrics);
        let bar_menus = bar_menus(&app.app_menus());
        let bar = BarLayout::new(
            bar_menus.iter().map(|menu| menu.title().to_string()),
            &|text| painter.measure(&x, text),
            metrics,
        );
        let window = x.main_window(
            app.descriptor.name,
            metrics.bar_height(),
            Rect {
                x: 0,
                y: 0,
                width: EMPTY_SIZE.width as i32,
                height: EMPTY_SIZE.height as i32,
            },
        );
        for (shortcut, ..) in SHORTCUTS {
            x.grab_shortcut(window.frame, shortcut_keysym(shortcut), shortcut.shift);
        }
        // The helper embeds the editor in a window it must find on the server.
        x.sync();
        let content = HostWindow::x11(window_id(window.editor))
            .and_then(|parent| app.open_editor(parent))
            .unwrap_or(EMPTY_SIZE);
        let resizable = app.editor_can_resize();
        let position = restored_position(app.settings.window, x.screen_rect());
        x.size_main_window(
            &window,
            (content.width as i32, content.height as i32),
            metrics.bar_height(),
            resizable,
            position,
        );
        x.map(window.frame);
        x.flush();
        Self {
            app,
            x,
            window,
            painter,
            bar_menus,
            bar,
            content,
            refused: None,
            resizable,
            menus: None,
            dialog: None,
            quit: false,
        }
    }

    fn run(mut self) -> ExitCode {
        super::install_quit_signals();
        let mut next_tick = Instant::now();
        while !self.quit {
            if super::quit_requested() {
                break;
            }
            while let Some(event) = self.x.next_event() {
                self.event(&event);
            }
            let now = Instant::now();
            if now >= next_tick {
                self.tick();
                next_tick = now + TICK;
            }
            self.x.flush();
            let timeout = next_tick.saturating_duration_since(Instant::now());
            if !self.app.plugin_run_loop_waking(timeout, Some(self.x.fd())) {
                std::thread::sleep(timeout);
            }
        }
        self.shutdown();
        ExitCode::SUCCESS
    }

    fn metrics(&self) -> Metrics {
        self.painter.metrics
    }

    fn tick(&mut self) {
        let outcome = self.app.tick();
        if let Some(size) = outcome.resize {
            self.set_content(size);
            self.app.editor_resized(size);
        }
        if let Some(popup) = outcome.popup {
            self.context_menu(popup);
        }
        if let Some(menus) = self.menus.as_mut()
            && !menus.grabbed
        {
            menus.grabbed = self.x.grab(self.window.bar);
        }
        self.poll_dialog();
    }

    fn event(&mut self, event: &xlib::XEvent) {
        if self.x.is_close_request(event) {
            self.quit = true;
            return;
        }
        // SAFETY: each union member is read only for its event's type.
        unsafe {
            match event.get_type() {
                xlib::Expose if event.expose.count == 0 => self.expose(event.expose.window),
                xlib::ConfigureNotify if event.configure.window == self.window.frame => {
                    self.configured(event.configure.width, event.configure.height);
                }
                xlib::ButtonPress => {
                    let button = event.button;
                    self.button(button.x_root, button.y_root, button.button, true);
                }
                xlib::ButtonRelease => {
                    let button = event.button;
                    self.button(button.x_root, button.y_root, button.button, false);
                }
                xlib::MotionNotify => {
                    let motion = event.motion;
                    self.pointer_moved(motion.x_root, motion.y_root);
                }
                xlib::KeyPress => {
                    let mut key = event.key;
                    let keysym = u64::from((self.x.xlib.XLookupKeysym)(&mut key, 0) as u32);
                    self.key(keysym, key.state);
                }
                _ => {}
            }
        }
    }

    fn expose(&self, window: xlib::Window) {
        if window == self.window.bar {
            self.draw_bar();
        } else if let Some(menus) = &self.menus
            && let Some(index) = menus.windows.iter().position(|&w| w == window)
            && let Some(panel) = menus.stack.panels.get(index)
        {
            self.painter.panel(&self.x, window, panel);
        }
    }

    fn draw_bar(&self) {
        let width = self
            .x
            .frame_of(self.window.bar)
            .map_or(0, |frame| frame.width);
        let open = self.menus.as_ref().and_then(|menus| menus.bar);
        self.painter
            .bar(&self.x, self.window.bar, &self.bar, width, open);
    }

    /// The window is `width` × `height` now: the bar and the editor follow, and the window
    /// snaps to the size the editor takes.
    fn configured(&mut self, width: i32, height: i32) {
        let bar_height = self.metrics().bar_height();
        self.x.fit_children(&self.window, width, height, bar_height);
        let size = content_size(width, height, bar_height);
        if size == self.content {
            return;
        }
        self.content = size;
        let taken = self.app.editor_resized(size);
        if let Some(taken) = snap_to(size, taken, self.refused) {
            self.refused = Some(size);
            self.set_content(taken);
        }
        self.draw_bar();
    }

    /// Sizes the window for an editor of `size`.
    fn set_content(&mut self, size: GuiSize) {
        self.content = size;
        self.x.size_main_window(
            &self.window,
            (size.width as i32, size.height as i32),
            self.metrics().bar_height(),
            self.resizable,
            None,
        );
    }

    fn measure(&self) -> impl Fn(&str) -> i32 + '_ {
        |text| self.painter.measure(&self.x, text)
    }

    /// Opens bar menu `index`, below its title.
    fn open_bar_menu(&mut self, index: usize, from_keyboard: bool) {
        let Some((&kind, (_, title))) = self.bar_menus.get(index).zip(self.bar.titles.get(index))
        else {
            return;
        };
        let rows = self.app.bar_rows(kind);
        let (x, y) = self.x.to_screen(self.window.bar, title.x, title.y);
        let anchor = Anchor::Below(Rect { x, y, ..*title });
        let mut stack = MenuStack::open(
            rows,
            anchor,
            &self.measure(),
            self.metrics(),
            self.x.screen_rect(),
        );
        if from_keyboard {
            stack.hover_first();
        }
        self.show_menus(stack, Some(index));
    }

    /// The editor asked for a context menu at a point in its view.
    fn context_menu(&mut self, popup: PopupMenu) {
        let rows = crate::menu_bar::menu_rows(popup.entries);
        let (x, y) = self.x.to_screen(self.window.editor, popup.x, popup.y);
        let stack = MenuStack::open(
            rows,
            Anchor::At {
                x,
                y,
                centred: false,
            },
            &self.measure(),
            self.metrics(),
            self.x.screen_rect(),
        );
        self.show_menus(stack, None);
    }

    /// Tells the user something, in a box drawn like a menu over the window.
    fn notice(&mut self, title: &str, text: &str) {
        let lines = wrap(text, self.metrics().text_width(), &self.measure());
        let centre = self.x.frame_of(self.window.frame).map_or((0, 0), |frame| {
            (frame.x + frame.width / 2, frame.y + frame.height / 2)
        });
        let mut stack = MenuStack::open(
            notice_rows(title, lines),
            Anchor::At {
                x: centre.0,
                y: centre.1,
                centred: true,
            },
            &self.measure(),
            self.metrics(),
            self.x.screen_rect(),
        );
        stack.hover_first();
        self.show_menus(stack, None);
    }

    fn show_notice(&mut self, notice: &StateNotice) {
        self.notice(notice.title(), notice.text());
    }

    fn show_menus(&mut self, stack: MenuStack<BarAction>, bar: Option<usize>) {
        self.close_menus();
        let grabbed = self.x.grab(self.window.bar);
        self.menus = Some(OpenMenus {
            stack,
            bar,
            windows: Vec::new(),
            grabbed,
        });
        self.sync_menus();
        self.draw_bar();
    }

    /// Gives each open menu its window, where it is laid out, and draws them.
    fn sync_menus(&mut self) {
        let Some(menus) = self.menus.as_mut() else {
            return;
        };
        let panels = &menus.stack.panels;
        while menus.windows.len() > panels.len() {
            if let Some(window) = menus.windows.pop() {
                self.x.destroy(window);
            }
        }
        for (index, panel) in panels.iter().enumerate() {
            match menus.windows.get(index) {
                Some(&window) => self.x.move_resize(window, panel.frame),
                None => menus.windows.push(self.x.popup(panel.frame)),
            }
        }
        for (window, panel) in menus.windows.iter().zip(panels) {
            self.painter.panel(&self.x, *window, panel);
        }
    }

    fn close_menus(&mut self) {
        if let Some(menus) = self.menus.take() {
            for window in menus.windows {
                self.x.destroy(window);
            }
            self.x.ungrab();
            self.draw_bar();
        }
    }

    /// Does what an event did to the open menus.
    fn menu_outcome(&mut self, outcome: Outcome<BarAction>) {
        match outcome {
            Outcome::Nothing => {}
            Outcome::Changed => self.sync_menus(),
            Outcome::Close => self.close_menus(),
            Outcome::Chosen(action) => {
                self.close_menus();
                self.perform(action);
            }
            Outcome::SwitchBar(step) => {
                if let Some(open) = self.menus.as_ref().and_then(|menus| menus.bar) {
                    let count = self.bar_menus.len() as i32;
                    let next = (open as i32 + step).rem_euclid(count) as usize;
                    self.open_bar_menu(next, true);
                }
            }
        }
    }

    /// The bar title at `(x, y)` on the screen.
    fn bar_title_at(&self, x: i32, y: i32) -> Option<usize> {
        let (left, top) = self.x.to_screen(self.window.bar, 0, 0);
        self.bar.hit(x - left, y - top)
    }

    fn button(&mut self, x: i32, y: i32, button: u32, pressed: bool) {
        // Wheel "buttons" don't choose.
        if !(xlib::Button1..=xlib::Button3).contains(&button) {
            return;
        }
        let title = self.bar_title_at(x, y);
        let Some(menus) = &self.menus else {
            if pressed && let Some(index) = title {
                self.open_bar_menu(index, false);
            }
            return;
        };
        if pressed {
            match title {
                Some(index) if menus.bar == Some(index) => self.close_menus(),
                Some(index) => self.open_bar_menu(index, false),
                None => {
                    let outcome = menus.stack.pressed(x, y);
                    self.menu_outcome(outcome);
                }
            }
        } else {
            let outcome = menus.stack.released(x, y);
            self.menu_outcome(outcome);
        }
    }

    fn pointer_moved(&mut self, x: i32, y: i32) {
        let title = self.bar_title_at(x, y);
        // Moving along the bar with a menu open opens the one under the pointer.
        let open = self.menus.as_ref().and_then(|menus| menus.bar);
        if let (Some(open), Some(index)) = (open, title)
            && open != index
        {
            self.open_bar_menu(index, false);
            return;
        }
        let Some(menus) = self.menus.as_mut() else {
            return;
        };
        let measure = |text: &str| self.painter.measure(&self.x, text);
        let outcome = menus.stack.pointer_moved(x, y, &measure);
        self.menu_outcome(outcome);
    }

    fn key(&mut self, keysym: u64, state: u32) {
        if let Some(menus) = self.menus.as_mut() {
            if let Some(key) = menu_key(keysym) {
                let measure = |text: &str| self.painter.measure(&self.x, text);
                let outcome = menus.stack.key(key, &measure);
                self.menu_outcome(outcome);
            } else if keysym == u64::from(b'\t') {
                self.menu_outcome(Outcome::<BarAction>::Close);
            }
            return;
        }
        if opens_menus(keysym, state) {
            self.open_bar_menu(0, true);
        } else if let Some(command) = shortcut(keysym, state).and_then(command_for) {
            self.command(command);
        }
    }

    fn perform(&mut self, action: BarAction) {
        match action {
            BarAction::Command(command) => self.command(command),
            BarAction::Settings(action) => self.app.apply_settings_action(action),
            BarAction::Menu(action) => match self.app.perform_menu_action(action) {
                MenuOutcome::Done => {}
                MenuOutcome::Failed(title, text) => self.notice(title, &text),
                MenuOutcome::ChoosePresetFile(folder) => self.choose_preset_file(folder),
            },
            BarAction::Dismiss => {}
        }
    }

    fn command(&mut self, command: Command) {
        let transport = self.app.transport.clone();
        match command {
            Command::LoadState => {
                self.choose_file(STATE_FILE, "Load State", None, None, Purpose::LoadState)
            }
            Command::SaveState => match super::state_to_save(self.app.plugin_state()) {
                Ok(state) => {
                    let name = format!("{}.{STATE_EXTENSION}", self.app.descriptor.name);
                    self.choose_file(
                        STATE_FILE,
                        "Save State As",
                        Some(name),
                        None,
                        Purpose::SaveState(state),
                    );
                }
                Err(notice) => self.show_notice(&notice),
            },
            Command::ResetState => {
                if let Err(error) = self.app.reset_plugin_state() {
                    self.notice("The state wasn't reset", &error);
                }
            }
            Command::Quit => self.quit = true,
            Command::MuteInput => {
                let mute = !self.app.settings.mute_input;
                self.app.set_mute_input(mute);
            }
            Command::PlayStop => transport.set_playing(!transport.is_playing()),
            Command::Rewind => transport.rewind(),
            Command::Loop => transport.set_looping(!transport.is_looping()),
            Command::Record => transport.set_recording(!transport.is_recording()),
            Command::About => {
                let descriptor = &self.app.descriptor;
                let title = format!("About {}", descriptor.name);
                let text = format!(
                    "{} {}\n{}\n\nMade with Freqlab Nova.",
                    descriptor.name, descriptor.version, descriptor.vendor
                );
                self.notice(&title, &text);
            }
        }
    }

    fn choose_preset_file(&mut self, folder: Option<PathBuf>) {
        if let Some(folder) = &folder {
            // The folder is made for the first preset saved into it.
            let _ = std::fs::create_dir_all(folder);
        }
        let name = format!("Preset.{PRESET_EXTENSION}");
        self.choose_file(
            PRESET_FILE,
            "Save Preset As",
            Some(name),
            folder,
            Purpose::SavePreset,
        );
    }

    /// Opens the desktop's file dialog; its answer is handled as a tick finds it.
    fn choose_file(
        &mut self,
        kind: FileKind,
        title: &str,
        save_as: Option<String>,
        folder: Option<PathBuf>,
        purpose: Purpose,
    ) {
        if self.dialog.is_some() {
            log::info!("a file dialog is open already");
            return;
        }
        let request = FileRequest {
            title: title.to_string(),
            save_as,
            folder,
            label: kind.label,
            extension: kind.extension,
            parent: Some(window_id(self.window.frame)),
        };
        match OpenDialog::start(request) {
            Ok(dialog) => self.dialog = Some((dialog, purpose)),
            Err(error) => self.notice(purpose.failure(), &error),
        }
    }

    fn poll_dialog(&mut self) {
        let Some(answer) = self.dialog.as_mut().and_then(|(dialog, _)| dialog.poll()) else {
            return;
        };
        if let Some((_, purpose)) = self.dialog.take()
            && let Some(path) = answer
        {
            self.file_chosen(purpose, &path);
        }
    }

    fn file_chosen(&mut self, purpose: Purpose, path: &Path) {
        match purpose {
            Purpose::LoadState => {
                let loaded =
                    super::load_state_file(path, |bytes| Some(self.app.load_plugin_state(bytes)));
                if let Err(notice) = loaded {
                    self.show_notice(&notice);
                }
            }
            Purpose::SaveState(state) => {
                if let Err(notice) = super::save_state_file(path, &state) {
                    self.show_notice(&notice);
                }
            }
            Purpose::SavePreset => {
                if let Err(error) = self.app.save_user_preset(path) {
                    self.notice("The preset wasn't saved", &error);
                }
            }
        }
    }

    /// Saves where the window is, shuts the app down (the editor first) and closes the
    /// window.
    fn shutdown(mut self) {
        self.dialog = None;
        self.close_menus();
        if let Some(frame) = self.x.frame_of(self.window.frame) {
            self.app.settings.window = Some(WindowFrame {
                x: f64::from(frame.x),
                y: f64::from(frame.y),
                width: f64::from(frame.width),
                height: f64::from(frame.height),
            });
        }
        self.app.shutdown();
        self.painter.close(&self.x);
        self.x.destroy(self.window.frame);
        self.x.flush();
    }
}

/// An X11 window's ID as the editor and the dialogs take it.
#[allow(
    clippy::useless_conversion,
    reason = "an X11 window ID is a C `unsigned long`, 32 bits on some targets"
)]
fn window_id(window: xlib::Window) -> u64 {
    u64::from(window)
}

/// A kind of file the dialogs offer.
#[derive(Clone, Copy)]
struct FileKind {
    label: &'static str,
    extension: &'static str,
}

const STATE_FILE: FileKind = FileKind {
    label: "Plugin state",
    extension: STATE_EXTENSION,
};

const PRESET_FILE: FileKind = FileKind {
    label: "Preset",
    extension: PRESET_EXTENSION,
};

#[cfg(test)]
mod tests {
    use nova_plugin_api::ContextMenuTarget;

    use super::*;
    use crate::app::tests::{Folders, launch};
    use crate::drawn_menu::Row;

    /// A session on the display `DISPLAY` names; `None` without one (the test then has
    /// nothing to check).
    fn session(folders: &Folders) -> Option<Session> {
        let x = Connection::open()
            .inspect_err(|reason| eprintln!("skipped: {reason}"))
            .ok()?;
        let (app, _plugin) = launch(folders);
        let mut session = Session::new(app, x);
        session.settle();
        Some(session)
    }

    impl Session {
        /// Handles what the server has sent, after it has answered everything asked.
        fn settle(&mut self) {
            self.x.sync();
            while let Some(event) = self.x.next_event() {
                self.event(&event);
            }
        }

        fn open_panels(&self) -> usize {
            self.menus
                .as_ref()
                .map_or(0, |menus| menus.stack.panels.len())
        }

        /// The centre, on the screen, of the row titled `title` in open menu `depth`.
        fn row_centre(&self, depth: usize, title: &str) -> (i32, i32) {
            let panel = &self.menus.as_ref().expect("a menu is open").stack.panels[depth];
            let index = panel
                .rows
                .iter()
                .position(|row| matches!(row, Row::Item { title: t, .. } | Row::Submenu { title: t, .. } if t == title))
                .unwrap_or_else(|| panic!("no row {title}"));
            let rect = panel.row_rects[index];
            (
                panel.frame.x + rect.x + rect.width / 2,
                panel.frame.y + rect.y + rect.height / 2,
            )
        }
    }

    #[test]
    fn the_bar_opens_its_menus_and_an_item_clicked_is_done() {
        let folders = Folders::new("x11-bar");
        let Some(mut session) = session(&folders) else {
            return;
        };
        let titles: Vec<&str> = session
            .bar
            .titles
            .iter()
            .map(|(title, _)| title.as_str())
            .collect();
        assert_eq!(titles, ["File", "Presets", "Plugin", "Audio", "Help"]);

        // A press on Audio's title opens it, with a window of its own.
        let audio = session.bar.titles[3].1;
        let (left, top) = session.x.to_screen(session.window.bar, 0, 0);
        let (x, y) = (left + audio.x + 4, top + audio.y + 4);
        session.button(x, y, xlib::Button1, true);
        session.settle();
        assert_eq!(session.menus.as_ref().and_then(|menus| menus.bar), Some(3));
        assert_eq!(
            session.menus.as_ref().map(|menus| menus.windows.len()),
            Some(1)
        );

        // Over a submenu's row, the submenu opens beside it.
        let (x, y) = session.row_centre(0, "Output Routing");
        session.pointer_moved(x, y);
        assert_eq!(session.open_panels(), 2);

        // Loop, clicked, loops the transport and closes the menus.
        let (x, y) = session.row_centre(0, "Loop");
        session.pointer_moved(x, y);
        assert_eq!(session.open_panels(), 1);
        assert!(!session.app.transport.is_looping());
        session.button(x, y, xlib::Button1, false);
        assert!(session.app.transport.is_looping());
        assert!(session.menus.is_none());

        // Opened again, Loop is ticked.
        session.open_bar_menu(3, false);
        let loop_ticked = session.menus.as_ref().is_some_and(|menus| {
            menus.stack.panels[0]
                .rows
                .iter()
                .any(|row| matches!(row, Row::Item { title, checked: true, .. } if title == "Loop"))
        });
        assert!(loop_ticked);
        // A press off the menus closes them.
        session.button(left - 1000, top - 1000, xlib::Button1, true);
        assert!(session.menus.is_none());
        session.shutdown();
    }

    #[test]
    fn keys_move_through_the_menus_and_shortcuts_run_commands() {
        let folders = Folders::new("x11-keys");
        let Some(mut session) = session(&folders) else {
            return;
        };
        // F10 opens File with its first item highlighted; Right moves to Presets.
        session.key(0xffc7, 0);
        assert_eq!(session.menus.as_ref().and_then(|menus| menus.bar), Some(0));
        session.key(0xff53, 0);
        assert_eq!(session.menus.as_ref().and_then(|menus| menus.bar), Some(1));
        session.key(0xff1b, 0);
        assert!(session.menus.is_none());

        // Help > About is a notice, closed with Enter on its OK.
        session.command(Command::About);
        let rows = session
            .menus
            .as_ref()
            .map(|menus| menus.stack.panels[0].rows.clone())
            .unwrap_or_default();
        assert!(matches!(rows.first(), Some(Row::Text(title)) if title.starts_with("About")));
        session.key(0xff0d, 0);
        assert!(session.menus.is_none());

        // Ctrl+Q quits.
        session.key(u64::from(b'q'), xlib::ControlMask);
        assert!(session.quit);
        session.shutdown();
    }

    #[test]
    fn the_editor_asks_for_its_parameter_menu_over_the_view() {
        let folders = Folders::new("x11-context");
        let Some(mut session) = session(&folders) else {
            return;
        };
        let entries = session.app.plugin_menu_entries(ContextMenuTarget::Param(1));
        assert!(!entries.is_empty());
        session.context_menu(PopupMenu {
            entries,
            x: 20,
            y: 30,
        });
        let menus = session.menus.as_ref().expect("the context menu is open");
        assert_eq!(menus.bar, None);
        let (x, y) = session.x.to_screen(session.window.editor, 20, 30);
        assert_eq!(
            (menus.stack.panels[0].frame.x, menus.stack.panels[0].frame.y),
            (x, y)
        );
        session.menu_outcome(Outcome::Close);
        assert!(session.menus.is_none());
        session.shutdown();
    }

    #[test]
    fn the_window_keeps_its_place_and_the_editor_the_space_below_the_bar() {
        let folders = Folders::new("x11-frame");
        let Some(mut session) = session(&folders) else {
            return;
        };
        let bar_height = session.metrics().bar_height();
        session.configured(900, 500 + bar_height);
        assert_eq!(
            session.content,
            GuiSize {
                width: 900,
                height: 500
            }
        );
        let frame = session.x.frame_of(session.window.frame);
        session.shutdown();
        let saved = std::fs::read_to_string(folders.settings_file()).unwrap_or_default();
        assert!(frame.is_some());
        assert!(saved.contains("\"window\""), "{saved}");
    }
}
