//! The rack's editor: a WebView strip (the rack's own controls, and drawers that cover the
//! hosted editor while open) above the hosted plugin's editor, inside the host's window.
//!
//! The window is the strip plus the hosted editor's size (see [`crate::sizing`]): a
//! resizable editor follows the window, a fixed one is centred in it, a bigger one
//! scrolls, and the editor's own resize requests resize the window. Out of process on
//! macOS the hosted editor isn't embedded (macOS has no public API that shows another
//! process's view), nor on Windows while the helper refuses to, and floats in the helper's
//! window: kept over the rack's editor area ([`EditorWindow::Attached`](crate::EditorWindow),
//! moved by [`follow`](super::follow) as the rack's window moves). The user may also have
//! any editor, in process too, in a window of its own, opened beside the rack's and left
//! where they put it ([`EditorWindow::Separate`](crate::EditorWindow)). The area then shows
//! the WebView's placeholder.
//!
//! The native views are each platform's ([`views`]): `NSView`s on macOS, child windows
//! on Windows, X11 child windows on Linux. On Linux a plugin out of process is embedded
//! too: X11 lets the helper's editor be a child of the rack's window.

use std::sync::Arc;

use nova_plugin_api::PluginGuiExtension;

use super::shared::Shared;

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
pub(crate) use gui::Editor;

#[cfg(any(target_os = "macos", windows, target_os = "linux", test))]
mod scale;
#[cfg(target_os = "macos")]
#[path = "editor/views_mac.rs"]
mod views;
#[cfg(windows)]
#[path = "editor/views_win.rs"]
mod views;
#[cfg(target_os = "linux")]
#[path = "editor/views_x11.rs"]
mod views;

/// The rack's GUI extension (macOS, Windows, Linux).
pub(crate) fn extension(shared: &Arc<Shared>) -> Option<Arc<dyn PluginGuiExtension>> {
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    return Some(Arc::new(gui::RackGui(shared.clone())));
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        let _ = shared;
        None
    }
}

/// Elsewhere there is no editor; the main side still asks these of it.
#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
pub(crate) struct Editor;

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
#[allow(
    dead_code,
    reason = "the commands that call the rest are the editor's; not `expect`, as no build here checks which"
)]
impl Editor {
    pub(crate) fn plugin_changed(&mut self, _: &mut crate::slot::Slot, _: &Shared) {}
    pub(crate) fn plugin_leaving(&mut self, _: &mut crate::slot::Slot) {}
    pub(crate) fn set_window_mode(
        &mut self,
        _: &mut crate::slot::Slot,
        _: &Shared,
        _: crate::EditorWindow,
    ) {
    }
    pub(crate) fn follow(&mut self, _: &mut crate::slot::Slot) {}
    pub(crate) fn close(&mut self, _: Option<&mut crate::slot::Slot>) -> Option<(f64, f64)> {
        None
    }
    pub(crate) fn tick(&mut self, _: &mut super::shared::Main, _: &Shared) {}
    pub(crate) fn child_resized(&mut self, _: &mut crate::slot::Slot, _: &Shared, _: u32, _: u32) {}
    pub(crate) fn focus_floating(&mut self, _: &mut crate::slot::Slot) {}
    pub(crate) fn set_drawer(&mut self, _: bool) {}
    pub(crate) fn status(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
}

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod gui {
    use std::rc::Rc;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Weak};

    use nova_plugin_api::{
        GuiApi, GuiConfig, GuiResizeHints, GuiSize, HostWindow, PluginError,
        PluginGuiApiSupportExtension, PluginGuiExtension, PluginGuiMainThreadExtension,
        PluginGuiQueryExtension, PluginResult,
    };
    use nova_webview_editor::nova_webview::{
        AcceleratorDestination, CommandHandler, KeyEventDestination, KeyboardRouting,
        WebViewAcceleratorDelivery,
    };
    use nova_webview_editor::{
        FrontendSource, ParentWindowHandle, WebViewSession, WebViewSessionConfig,
    };
    use serde_json::{Value, json};

    use super::super::UiSource;
    use super::super::commands::{self, COMMANDS};
    use super::super::follow;
    use super::super::shared::{Main, Shared};
    use super::scale::EditorScale;
    use super::views::Views;
    use crate::plugin::{EditorState, EditorWindow};
    use crate::sizing::{self, Chrome, ResizeHints, Size};
    use crate::slot::Slot;

    /// The window's size before a hosted editor says otherwise.
    const DEFAULT: Size = Size::new(820, 560);
    /// The smallest window the strip and the drawers still work in.
    const MIN: Size = Size::new(360, 240);
    const MAX: Size = Size::new(8192, 8192);
    pub(super) const CHROME: Chrome = Chrome::DEFAULT;
    /// The window system this platform's hosts embed in.
    #[cfg(target_os = "macos")]
    const API: GuiApi = GuiApi::Cocoa;
    #[cfg(windows)]
    const API: GuiApi = GuiApi::Win32;
    #[cfg(target_os = "linux")]
    const API: GuiApi = GuiApi::X11;
    /// The strip's colour before its page draws: the host kit UI's `--nhk-bg`.
    const STRIP_BACKGROUND: (u8, u8, u8) = (0x17, 0x19, 0x1d);

    fn pack(size: Size) -> u64 {
        u64::from(size.width) << 32 | u64::from(size.height)
    }

    fn unpack(packed: u64) -> Size {
        Size::new((packed >> 32) as u32, packed as u32)
    }

    /// The open editor (main thread).
    pub(crate) struct Editor {
        size: Size,
        views: Option<Views>,
        webview: Option<WebViewSession>,
        visible: bool,
        drawer: bool,
        /// The hosted editor's size and hints, while embedded.
        child: Option<(Size, ResizeHints)>,
        /// Where the floating editor was last put.
        floating_at: Option<(f64, f64)>,
        /// Where a floating editor shows.
        mode: EditorWindow,
        /// Where the user last left a separate editor window; beside the rack's until then.
        separate_at: Option<(f64, f64)>,
        /// The rack, for the follow timer, and whether it follows this editor now.
        rack: Weak<Shared>,
        following: bool,
        /// Why the hosted editor didn't open, shown in the editor area.
        error: Option<String>,
        /// An editor in a window the plugin made itself was closed with the rack's
        /// window: it opens again when the rack's does.
        reopen_own_window: bool,
        /// The display scale the hosted editor was told.
        scale: EditorScale,
        /// The GUI thread's run loop, held while the WebView lives (dropped after it:
        /// fields drop in order).
        run_loop: Option<novonotes_run_loop::RunLoopGuard>,
    }

    impl Editor {
        fn new(size: Size, rack: Weak<Shared>, main: &Main) -> Self {
            Self {
                size,
                views: None,
                webview: None,
                visible: false,
                drawer: false,
                child: None,
                floating_at: None,
                mode: main.settings.editor_window,
                separate_at: main.separate_at,
                rack,
                following: false,
                error: None,
                reopen_own_window: false,
                scale: EditorScale::default(),
                run_loop: None,
            }
        }

        pub(crate) fn status(&self) -> Value {
            json!({
                "width": self.size.width,
                "height": self.size.height,
                "child": self.child.map(|(size, hints)| json!({ "size": size, "hints": hints })),
                "drawer": self.drawer,
                "error": self.error,
            })
        }

        fn full(&self) -> bool {
            self.drawer || self.child.is_none()
        }

        fn relayout(&mut self) {
            let Some(views) = &self.views else {
                return;
            };
            views.layout(self.size, self.full(), self.child.map(|(size, _)| size));
            let strip = if self.full() {
                self.size
            } else {
                Size::new(self.size.width, CHROME.height.min(self.size.height))
            };
            if let Some(webview) = self.webview.as_mut()
                && let Err(error) = webview.set_size(GuiSize {
                    width: strip.width,
                    height: strip.height,
                })
            {
                log::debug!("rack: the strip didn't resize: {error}");
            }
        }

        pub(crate) fn set_drawer(&mut self, open: bool) {
            self.drawer = open;
            self.relayout();
        }

        /// The host's parent arrived: the views, the WebView, the hosted editor.
        fn attach(
            &mut self,
            shared: &Arc<Shared>,
            main: &mut Main,
            window: HostWindow,
        ) -> PluginResult<()> {
            if self.run_loop.is_none() {
                self.run_loop = Some(novonotes_run_loop::RunLoop::init().map_err(|error| {
                    PluginError::Message(format!("no run loop for the editor: {error:?}").into())
                })?);
            }
            let views = Views::new(window).ok_or(PluginError::InvalidState)?;
            let parent =
                ParentWindowHandle::try_from(views.strip().ok_or(PluginError::InvalidState)?)?;
            self.views = Some(views);
            let handler = Rc::new(CommandHandler::new());
            register(&handler, Arc::downgrade(shared));
            let devtools = cfg!(debug_assertions)
                || std::env::var_os("NOVA_DEVTOOLS").is_some_and(|value| value == "1");
            let config = WebViewSessionConfig {
                plugin_id: shared.spec.plugin_id,
                initial_size: GuiSize {
                    width: self.size.width,
                    height: self.size.height,
                },
                host_size_unit: shared.host_gui.size_unit(),
                window: nova_webview_editor::GuiWindow::Embedded(parent),
                frontend: frontend(shared.spec.ui),
                devtools,
                product_name: shared.spec.name,
                context_menu: devtools,
                allowed_origins: shared
                    .spec
                    .network
                    .connect
                    .iter()
                    .map(|o| o.to_string())
                    .collect(),
                image_origins: shared
                    .spec
                    .network
                    .images
                    .iter()
                    .map(|o| o.to_string())
                    .collect(),
                schemes: Vec::new(),
                keyboard_routing: KeyboardRouting::new(
                    KeyEventDestination::WebView,
                    AcceleratorDestination::WebView(WebViewAcceleratorDelivery::PlatformDefault),
                ),
                background: Some(STRIP_BACKGROUND),
                initial_data: None,
            };
            #[cfg(not(target_os = "linux"))]
            let webview = WebViewSession::create(config, handler)?;
            #[cfg(target_os = "linux")]
            let webview = WebViewSession::create_with_backend(
                config,
                handler,
                Rc::new(
                    nova_webview_editor::nova_webview::remote::HelperBackend::new(helper_program(
                        shared.spec.editor_helper,
                    )),
                ),
            )?;
            self.webview = Some(webview);
            if let Some(slot) = main.slot_mut() {
                self.plugin_changed(slot, shared);
            }
            Ok(())
        }

        /// Closes the hosted plugin's editor before another plugin loads in its place: a
        /// load takes seconds for some plugins, and the old editor would show until it
        /// ended. [`plugin_changed`](Self::plugin_changed) opens the editor again, the new
        /// plugin's or, when the load fails, the old one's.
        pub(crate) fn plugin_leaving(&mut self, slot: &mut Slot) {
            self.remember_separate(slot);
            if let Some(plugin) = slot.plugin_mut() {
                plugin.close_editor();
            }
            self.child = None;
            self.floating_at = None;
            // The page takes the whole window, to show the new plugin loading.
            self.relayout();
            self.sync_following(slot);
        }

        /// (Re)opens the hosted plugin's editor after a load, swap or unload, and resizes
        /// the window to it.
        pub(crate) fn plugin_changed(&mut self, slot: &mut Slot, shared: &Shared) {
            self.child = None;
            self.floating_at = None;
            self.error = None;
            self.scale.editor_opened();
            let Some(plugin) = slot.plugin_mut() else {
                self.relayout();
                return;
            };
            if !plugin.has_editor() {
                self.relayout();
                return;
            }
            let mut floats = self.floats(plugin);
            if !floats {
                let Some(views) = &self.views else {
                    return;
                };
                match plugin.embed_editor(views.holder_handle()) {
                    // Nothing to hold: it goes with the rack's window, though.
                    Ok(_) if plugin.editor_state() == EditorState::OwnWindow => {
                        if !self.visible {
                            plugin.close_editor();
                            self.reopen_own_window = true;
                        }
                    }
                    Ok(size) => {
                        self.child = Some((size, plugin.resize_hints()));
                        self.fit_window(shared);
                    }
                    // A helper that can't embed it (yet) has it float instead.
                    Err(error) if !plugin.can_embed_editor() => {
                        log::debug!("rack: the helper doesn't embed the editor: {error}");
                        floats = true;
                    }
                    Err(error) => self.error = Some(error.to_string()),
                }
            }
            if floats && self.visible {
                let title = format!("{} — {}", plugin.name(), shared.spec.name);
                match plugin.open_floating_editor(&title) {
                    Ok(_) if plugin.editor_state() == EditorState::OwnWindow => {}
                    Ok(size) => match self.mode {
                        EditorWindow::Attached => self.follow_floating(slot, true),
                        EditorWindow::Separate => self.place_separate(slot, size),
                    },
                    Err(error) => self.error = Some(error.to_string()),
                }
            }
            self.tell_scale(slot, shared);
            self.relayout();
        }

        /// Tells the open hosted editor the display scale when it changed (see
        /// [`scale`](super::scale)).
        pub(crate) fn tell_scale(&mut self, slot: &mut Slot, shared: &Shared) {
            let Some(plugin) = slot.plugin_mut() else {
                return;
            };
            if !matches!(
                plugin.editor_state(),
                EditorState::Embedded | EditorState::Floating
            ) {
                return;
            }
            let window = self.views.as_ref().and_then(Views::scale);
            if let Some(scale) = self.scale.changed(shared.host_scale(), window)
                && !plugin.set_editor_scale(scale)
            {
                log::debug!("rack: the hosted editor keeps its own scale ({scale} given)");
            }
        }

        /// Whether the hosted editor floats in a window of its own: the user's choice where it
        /// can, or because it can't be embedded.
        fn floats(&self, plugin: &crate::LoadedPlugin) -> bool {
            !plugin.can_embed_editor()
                || (self.mode == EditorWindow::Separate && plugin.can_float_editor())
        }

        /// Opens a separate editor window where the user left the last one, or beside the
        /// rack's window.
        fn place_separate(&mut self, slot: &mut Slot, size: Size) {
            let at = self
                .separate_at
                .or_else(|| self.views.as_ref().and_then(|views| views.beside(size)));
            if let (Some((x, y)), Some(plugin)) = (at, slot.plugin_mut())
                && let Err(error) = plugin.place_floating_editor(x, y, true)
            {
                log::debug!("rack: couldn't place the editor's window: {error}");
            }
        }

        /// Notes where the user left a separate editor window, before it closes.
        fn remember_separate(&mut self, slot: &mut Slot) {
            if self.mode == EditorWindow::Separate
                && let Some(at) = slot
                    .plugin_mut()
                    .and_then(|plugin| plugin.floating_editor_position())
            {
                self.separate_at = Some(at);
            }
        }

        /// Shows the hosted editor in the rack's window or in a window of its own from now on,
        /// moving one that floats, and opening again one that embeds and now floats (or the
        /// other way round).
        pub(crate) fn set_window_mode(
            &mut self,
            slot: &mut Slot,
            shared: &Shared,
            mode: EditorWindow,
        ) {
            if mode == self.mode {
                return;
            }
            self.remember_separate(slot);
            let floated = slot.plugin().map(|plugin| self.floats(plugin));
            self.mode = mode;
            if floated != slot.plugin().map(|plugin| self.floats(plugin)) {
                if let Some(plugin) = slot.plugin_mut() {
                    plugin.close_editor();
                }
                self.plugin_changed(slot, shared);
                self.sync_following(slot);
                return;
            }
            let open = slot.plugin().and_then(|plugin| plugin.editor_size());
            if slot
                .plugin()
                .is_some_and(|plugin| plugin.editor_state() == EditorState::Floating)
            {
                match mode {
                    EditorWindow::Attached => self.follow_floating(slot, true),
                    EditorWindow::Separate => {
                        self.place_separate(slot, open.unwrap_or(Size::new(0, 0)))
                    }
                }
            }
            self.sync_following(slot);
        }

        /// The follow timer's tick: an attached floating editor goes where the area now is.
        pub(crate) fn follow(&mut self, slot: &mut Slot) {
            if self.visible && self.mode == EditorWindow::Attached {
                self.follow_floating(slot, false);
            }
        }

        /// Runs the follow timer while an attached floating editor is open and shown.
        fn sync_following(&mut self, slot: &Slot) {
            let wanted = self.visible
                && self.mode == EditorWindow::Attached
                && slot
                    .plugin()
                    .is_some_and(|plugin| plugin.editor_state() == EditorState::Floating);
            if wanted != self.following {
                self.following = wanted;
                if wanted {
                    follow::start(&self.rack);
                } else {
                    follow::stop(&self.rack);
                }
            }
        }

        /// Asks the host for the window an embedded editor needs; a refusal leaves the
        /// editor centred or scrolled in the window there is.
        fn fit_window(&mut self, shared: &Shared) {
            let Some((child, _)) = self.child else {
                return;
            };
            let wanted = sizing::window_for(child, CHROME, Views::screen(self.views.as_ref()));
            if wanted != self.size {
                shared.gui_size.store(pack(wanted), Ordering::Release);
                match shared.host_gui.request_resize(GuiSize {
                    width: wanted.width,
                    height: wanted.height,
                }) {
                    // Hosts that accept call set_size (perhaps already, re-entrantly);
                    // those that don't, keep it.
                    Ok(()) => self.size = wanted,
                    Err(error) => {
                        log::debug!("rack: the host kept its size: {error}");
                        shared.gui_size.store(pack(self.size), Ordering::Release);
                    }
                }
            }
            self.relayout();
        }

        /// The hosted editor asked for another size.
        pub(crate) fn child_resized(
            &mut self,
            slot: &mut Slot,
            shared: &Shared,
            width: u32,
            height: u32,
        ) {
            let Some(plugin) = slot.plugin_mut() else {
                return;
            };
            if plugin.editor_state() != EditorState::Embedded {
                return;
            }
            let wanted = Size::new(width, height);
            if let Err(error) = plugin.set_editor_size(wanted) {
                log::debug!("rack: the hosted editor refused its own size: {error}");
            }
            let size = plugin.editor_size().unwrap_or(wanted);
            self.child = Some((size, plugin.resize_hints()));
            self.fit_window(shared);
        }

        /// The host resized the rack's window (and the hosted editor in it, when a slot
        /// has one).
        fn host_resized(&mut self, slot: Option<&mut Slot>, size: Size) {
            self.size = size;
            if let (Some((current, hints)), Some(plugin)) =
                (self.child, slot.and_then(Slot::plugin_mut))
                && let Some(target) = sizing::on_window_resized(size, CHROME, current, hints)
            {
                let adjusted = plugin.adjust_editor_size(target);
                match plugin.set_editor_size(adjusted) {
                    Ok(()) => self.child = Some((plugin.editor_size().unwrap_or(adjusted), hints)),
                    Err(error) => log::debug!("rack: the hosted editor kept its size: {error}"),
                }
            }
            self.relayout();
        }

        /// Keeps a floating editor over the area (it moves with the rack's window).
        fn follow_floating(&mut self, slot: &mut Slot, focus: bool) {
            let Some(at) = self.views.as_ref().and_then(Views::area_top_left) else {
                return;
            };
            if !focus && self.floating_at == Some(at) {
                return;
            }
            if let Some(plugin) = slot.plugin_mut()
                && plugin.editor_state() == EditorState::Floating
            {
                if let Err(error) = plugin.place_floating_editor(at.0, at.1, focus) {
                    log::debug!("rack: couldn't move the floating editor: {error}");
                }
                self.floating_at = Some(at);
            }
        }

        /// Brings a floating editor to the front: over the area when attached, where it is
        /// when separate.
        pub(crate) fn focus_floating(&mut self, slot: &mut Slot) {
            match self.mode {
                EditorWindow::Attached => self.follow_floating(slot, true),
                EditorWindow::Separate => {
                    if let Some(plugin) = slot.plugin_mut()
                        && let Some((x, y)) = plugin.floating_editor_position()
                        && let Err(error) = plugin.place_floating_editor(x, y, true)
                    {
                        log::debug!("rack: couldn't raise the editor's window: {error}");
                    }
                }
            }
        }

        /// Main-thread housekeeping: the WebView's supervision, an AU view that resized
        /// itself, the floating editor's position.
        pub(crate) fn tick(&mut self, main: &mut Main, shared: &Shared) {
            if let Some(webview) = self.webview.as_mut() {
                webview.poll();
            }
            let host = match shared.gui_size.load(Ordering::Acquire) {
                0 => self.size,
                packed => unpack(packed),
            };
            if host != self.size {
                self.host_resized(main.slot_mut(), host);
            }
            if let Some((size, hints)) = self.child
                && let Some(now) = main
                    .slot()
                    .and_then(Slot::plugin)
                    .and_then(|p| p.editor_size())
                && now != size
            {
                self.child = Some((now, hints));
                self.fit_window(shared);
            }
            // The follow timer moves it in time with a drag; this catches a host that
            // moves the window while the timer starts.
            if let Some(slot) = main.slot_mut() {
                self.follow(slot);
                self.sync_following(slot);
                // The window may have moved to another display.
                self.tell_scale(slot, shared);
            }
        }

        /// Shows the rack's editor, and a floating editor of the slot's plugin with it.
        fn show(&mut self, slot: Option<&mut Slot>, shared: &Shared) {
            self.visible = true;
            if let Some(webview) = self.webview.as_mut()
                && let Err(error) = webview.show()
            {
                log::debug!("rack: {error}");
            }
            if let Some(slot) = slot {
                let floating = slot
                    .plugin()
                    .is_some_and(|p| self.floats(p) && p.editor_state() != EditorState::Floating);
                if floating || std::mem::take(&mut self.reopen_own_window) {
                    self.plugin_changed(slot, shared);
                }
            }
            self.relayout();
        }

        /// Hides the rack's editor, and closes a floating editor of the slot's plugin (or
        /// one in a window of its own).
        fn hide(&mut self, slot: Option<&mut Slot>) {
            self.visible = false;
            if let Some(webview) = self.webview.as_mut()
                && let Err(error) = webview.hide()
            {
                log::debug!("rack: {error}");
            }
            // A floating editor goes with the rack's.
            let Some(slot) = slot else {
                return;
            };
            self.remember_separate(slot);
            if let Some(plugin) = slot.plugin_mut() {
                match plugin.editor_state() {
                    EditorState::Floating => plugin.close_editor(),
                    EditorState::OwnWindow => {
                        plugin.close_editor();
                        self.reopen_own_window = true;
                    }
                    _ => {}
                }
            }
            self.sync_following(slot);
        }

        /// Closes the editor and the slot's plugin's. Returns where the user left a separate
        /// editor window, for the next editor to open it there.
        pub(crate) fn close(&mut self, slot: Option<&mut Slot>) -> Option<(f64, f64)> {
            if let Some(slot) = slot {
                self.remember_separate(slot);
                if let Some(plugin) = slot.plugin_mut() {
                    plugin.close_editor();
                }
                self.sync_following(slot);
            }
            self.webview = None;
            if let Some(views) = self.views.take() {
                views.remove();
            }
            self.run_loop = None;
            self.separate_at
        }
    }

    impl Drop for Editor {
        fn drop(&mut self) {
            if self.following {
                follow::stop(&self.rack);
            }
        }
    }

    /// The program the WebView runs in on Linux: `NOVA_WEBVIEW_HELPER` when set
    /// (development), else the one `nova build` embedded, else `nova-webview-helper`
    /// beside the plugin's binary (cargo's target folder).
    #[cfg(target_os = "linux")]
    fn helper_program(embedded: &'static [u8]) -> nova_gui_host::helper::HelperProgram {
        use nova_gui_host::helper::HelperProgram;
        const NAME: &str = "nova-webview-helper";
        if let Some(path) = std::env::var_os("NOVA_WEBVIEW_HELPER").filter(|path| !path.is_empty())
        {
            return HelperProgram::Path(path.into());
        }
        let beside = crate::helper::own_binary()
            .and_then(|binary| binary.parent().map(|folder| folder.join(NAME)));
        match beside {
            Some(beside) if embedded.is_empty() => HelperProgram::Path(beside),
            // With nothing embedded and no folder to look in, the empty program reports as
            // absent; a bare name would be looked up on `PATH`.
            _ => HelperProgram::Embedded {
                name: NAME,
                bytes: embedded,
            },
        }
    }

    fn frontend(source: UiSource) -> FrontendSource {
        match source {
            UiSource::Bundle(bytes) => FrontendSource::Bundle { bytes },
            UiSource::DevServer(default) => FrontendSource::Url {
                url: dev_url(default),
            },
        }
    }

    /// The dev server's address: `NOVA_DEV_URL` when set, read once for the process (the
    /// WebView wants a `'static` address, and every editor of a process shares it).
    fn dev_url(default: &'static str) -> &'static str {
        static OVERRIDE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        OVERRIDE
            .get_or_init(|| std::env::var("NOVA_DEV_URL").ok())
            .as_deref()
            .unwrap_or(default)
    }

    /// Every rack command, run on the main side.
    fn register(handler: &CommandHandler, shared: Weak<Shared>) {
        for &name in COMMANDS {
            let shared = shared.clone();
            handler.register_sync(name, move |ctx| {
                let args = ctx.args_json();
                let shared = shared.upgrade().ok_or("the rack is gone")?;
                shared
                    .try_main(|main, shared| commands::run(main, shared, name, &args))
                    .unwrap_or_else(|refused| Err(format!("{refused}; try again")))
            });
        }
    }

    pub(crate) struct RackGui(pub(crate) Arc<Shared>);

    impl RackGui {
        fn on_main<R>(
            &self,
            f: impl FnOnce(&mut Main, &Shared) -> PluginResult<R>,
        ) -> PluginResult<R> {
            self.0.try_main(f).unwrap_or_else(|refused| {
                Err(PluginError::Message(format!("editor: {refused}").into()))
            })
        }
    }

    impl PluginGuiExtension for RackGui {
        fn api_support(&self) -> &(dyn PluginGuiApiSupportExtension + Send + Sync) {
            self
        }

        fn query(&self) -> &(dyn PluginGuiQueryExtension + Send + Sync) {
            self
        }

        fn main_thread(&self) -> &dyn PluginGuiMainThreadExtension {
            self
        }
    }

    impl PluginGuiApiSupportExtension for RackGui {
        fn is_api_supported(&self, api: GuiApi, is_floating: bool) -> bool {
            api == API && !is_floating
        }
    }

    impl PluginGuiQueryExtension for RackGui {
        fn preferred_api(&self) -> Option<GuiConfig> {
            Some(GuiConfig {
                api: API,
                is_floating: false,
            })
        }

        fn get_size(&self) -> PluginResult<GuiSize> {
            let size = match self.0.gui_size.load(Ordering::Acquire) {
                0 => DEFAULT,
                packed => unpack(packed),
            };
            Ok(GuiSize {
                width: size.width,
                height: size.height,
            })
        }

        fn can_resize(&self) -> bool {
            true
        }

        fn resize_hints(&self) -> Option<GuiResizeHints> {
            Some(GuiResizeHints {
                can_resize_horizontally: true,
                can_resize_vertically: true,
                preserve_aspect_ratio: false,
                aspect_ratio_width: 0,
                aspect_ratio_height: 0,
            })
        }

        fn adjust_size(&self, size: GuiSize) -> PluginResult<GuiSize> {
            // Any size within limits: a hosted editor that can't follow is centred in it.
            Ok(GuiSize {
                width: size.width.clamp(MIN.width, MAX.width),
                height: size.height.clamp(MIN.height, MAX.height),
            })
        }
    }

    impl PluginGuiMainThreadExtension for RackGui {
        fn create(&self, configuration: GuiConfig) -> PluginResult<()> {
            if configuration.api != API || configuration.is_floating {
                return Err(PluginError::Message("embedded editors only".into()));
            }
            self.on_main(|main, shared| {
                main.close_editor();
                let size = match shared.gui_size.load(Ordering::Acquire) {
                    0 => DEFAULT,
                    packed => unpack(packed),
                };
                main.editor = Some(Editor::new(size, Arc::downgrade(&self.0), main));
                Ok(())
            })
        }

        fn destroy(&self) {
            self.0.close_editor();
        }

        fn set_scale(&self, scale: f64) -> PluginResult<()> {
            self.0.set_host_scale(scale);
            // Inside a call of the rack's the editor is told at the next tick.
            self.0.with_main(|main, shared| {
                if let Some(mut editor) = main.editor.take() {
                    if let Some(slot) = main.slot_mut() {
                        editor.tell_scale(slot, shared);
                    }
                    main.editor = Some(editor);
                }
            });
            Ok(())
        }

        fn set_size(&self, size: GuiSize) -> PluginResult<()> {
            let size = Size::new(size.width, size.height);
            self.0.gui_size.store(pack(size), Ordering::Release);
            // Inside the rack's own resize request (hosts that apply it re-entrantly) the
            // main side is busy: the size is picked up when the request returns, or at the
            // next tick.
            self.0.with_main(|main, _| {
                if let Some(mut editor) = main.editor.take() {
                    editor.host_resized(main.slot_mut(), size);
                    main.editor = Some(editor);
                }
            });
            Ok(())
        }

        fn set_parent(&self, window: HostWindow) -> PluginResult<()> {
            let shared = self.0.clone();
            self.on_main(|main, _| {
                let mut editor = main.editor.take().ok_or(PluginError::InvalidState)?;
                let attached = editor.attach(&shared, main, window);
                main.editor = Some(editor);
                attached
            })
        }

        fn show(&self) -> PluginResult<()> {
            self.on_main(|main, shared| {
                if let Some(mut editor) = main.editor.take() {
                    editor.show(main.slot_mut(), shared);
                    main.editor = Some(editor);
                }
                Ok(())
            })
        }

        fn hide(&self) -> PluginResult<()> {
            self.on_main(|main, _| {
                if let Some(mut editor) = main.editor.take() {
                    editor.hide(main.slot_mut());
                    main.editor = Some(editor);
                }
                Ok(())
            })
        }
    }
}
