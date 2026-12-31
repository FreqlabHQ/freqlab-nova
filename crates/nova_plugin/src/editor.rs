//! The generic editor: one WebView per open editor, with the framework's commands, the
//! parameter push, signals and the load watchdog.

mod commands;
mod dialogs;
mod file_drop;
mod keyboard;
mod signals;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use nova_gui_host::{GuiFactory, GuiResizeHandle, GuiRuntime, GuiRuntimeRequest, GuiWindow};
use nova_plugin_api::{
    GuiSize, PluginDescriptor, PluginError, PluginInstanceContext, PluginResult,
};
use nova_webview_editor::{FrontendSource, WebViewSession, WebViewSessionConfig};
use novonotes_run_loop::RunLoopLocal;
use run_loop_timer::Timer;
use wxp::WxpCommandHandler;

pub(crate) use crate::info::signal_specs;
use commands::{CommandDependencies, EditorSession};
use signals::SignalBridge;

use crate::shared::Shared;

/// Where the editor page comes from.
#[derive(Clone, Copy)]
pub enum UiSource {
    /// The built UI (`src-gui/dist`), zipped and embedded. Release builds.
    Bundle(&'static [u8]),
    /// A Vite dev server (debug builds). `NOVA_DEV_URL` overrides the URL.
    DevServer(&'static str),
}

impl std::fmt::Debug for UiSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bundle(archive) => f.debug_tuple("Bundle").field(&archive.len()).finish(),
            Self::DevServer(url) => f.debug_tuple("DevServer").field(url).finish(),
        }
    }
}

/// The Vite dev server debug builds load the editor from, unless `NOVA_DEV_URL` is set.
pub const DEFAULT_DEV_URL: &str = "http://127.0.0.1:5173/";

fn frontend(source: UiSource) -> FrontendSource {
    match source {
        UiSource::Bundle(bytes) => FrontendSource::Bundle { bytes },
        UiSource::DevServer(default) => {
            let url = std::env::var("NOVA_DEV_URL").unwrap_or_else(|_| default.to_string());
            // The session keeps a &'static str; leaking one short string per editor is fine
            // for debug builds, the only ones that use a dev server.
            FrontendSource::Url {
                url: Box::leak(url.into_boxed_str()),
            }
        }
    }
}

/// Whether the editor's web inspector is on: always in debug builds, and in release builds
/// when the host was started with `NOVA_DEVTOOLS=1`, to debug a shipped editor on a user's
/// machine (right-click > Inspect or F12 on Windows, Safari's Develop menu on macOS).
fn devtools_enabled(debug_build: bool, setting: Option<&std::ffi::OsStr>) -> bool {
    debug_build || setting.is_some_and(|value| value == "1")
}

struct EditorFactory {
    shared: Arc<Shared>,
    descriptor: PluginDescriptor,
    context: PluginInstanceContext,
    resize: GuiResizeHandle,
    ui: UiSource,
    /// Linux: the editor helper embedded in this binary (empty when there is none).
    #[cfg_attr(
        not(target_os = "linux"),
        allow(dead_code, reason = "only the Linux editor helper reads it")
    )]
    helper: &'static [u8],
}

/// The program the WebView runs in on Linux: `NOVA_WEBVIEW_HELPER` when set (development:
/// a helper built by `cargo build -p nova_webview_helper`), else the one `nova build`
/// embedded, else `nova-webview-helper` beside the plugin's binary (cargo's target folder).
#[cfg(target_os = "linux")]
fn helper_program(embedded: &'static [u8]) -> nova_gui_host::helper::HelperProgram {
    use nova_gui_host::helper::HelperProgram;
    const NAME: &str = "nova-webview-helper";
    if let Some(path) = std::env::var_os("NOVA_WEBVIEW_HELPER").filter(|path| !path.is_empty()) {
        return HelperProgram::Path(path.into());
    }
    let beside = crate::paths::plugin_binary()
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

impl GuiFactory for EditorFactory {
    fn create_gui_runtime(
        &self,
        run_loop: &RunLoopLocal,
        request: GuiRuntimeRequest,
    ) -> PluginResult<Box<dyn GuiRuntime>> {
        EditorRuntime::create(self, run_loop, request)
            .map(|runtime| Box::new(runtime) as Box<dyn GuiRuntime>)
    }

    fn recreate_quiet_period(&self) -> Duration {
        nova_webview_editor::RECREATE_QUIET_PERIOD
    }

    /// Linux: the editor helper can open a window of its own, on X11 or Wayland. Elsewhere
    /// the WebView embeds.
    fn supports_floating(&self, api: nova_plugin_api::GuiApi) -> bool {
        cfg!(target_os = "linux")
            && matches!(
                api,
                nova_plugin_api::GuiApi::X11 | nova_plugin_api::GuiApi::Wayland
            )
    }
}

struct EditorRuntime {
    session: Rc<EditorSession>,
    signals: Rc<SignalBridge>,
    // Shared with the push timer, which supervises it (`WebViewSession::poll`).
    webview: Rc<RefCell<WebViewSession>>,
    push_timer: Timer,
    signal_timer: Timer,
}

impl EditorRuntime {
    fn create(
        factory: &EditorFactory,
        run_loop: &RunLoopLocal,
        request: GuiRuntimeRequest,
    ) -> PluginResult<Self> {
        let shared = factory.shared.clone();
        let info = shared.info;
        let signals = Rc::new(
            SignalBridge::new(
                shared.sources.clone(),
                signal_specs(info.signals, &shared.sources),
            )
            .map_err(|error| {
                log::error!("failed to start signal worker: {error}");
                PluginError::Message("failed to start signal worker".into())
            })?,
        );
        let session = Rc::new(EditorSession::new(shared.clone(), signals.clone()));
        let devtools = devtools_enabled(
            cfg!(debug_assertions),
            std::env::var_os("NOVA_DEVTOOLS").as_deref(),
        );
        if devtools && !cfg!(debug_assertions) {
            log::info!("NOVA_DEVTOOLS=1: the editor's web inspector is on");
        }
        let handler = Rc::new(WxpCommandHandler::new());
        commands::register(
            &handler,
            CommandDependencies {
                session: session.clone(),
                host_gui: factory.context.host_gui.clone(),
                resize: factory.resize.clone(),
                host_context: factory.context.host_context.clone(),
            },
        );
        let config = WebViewSessionConfig {
            plugin_id: factory.descriptor.id,
            initial_size: request.size,
            host_size_unit: factory.resize.host_size_unit(),
            window: request.window,
            frontend: frontend(factory.ui),
            devtools,
            product_name: info.name,
            context_menu: devtools,
            allowed_origins: info
                .ui
                .allowed_origins
                .iter()
                .map(|o| o.to_string())
                .collect(),
            image_origins: info
                .ui
                .image_origins
                .iter()
                .map(|o| o.to_string())
                .collect(),
            schemes: signals.fetch_scheme().into_iter().collect(),
            keyboard_routing: session.routing(),
            background: info.ui.background,
            // `nova.hello`'s answer is in the page before its scripts run, so the first
            // render shows the plugin's values rather than the defaults.
            initial_data: Some(Box::new({
                let session = session.clone();
                let host_context = factory.context.host_context.clone();
                move || session.hello(&host_context)
            })),
        };
        #[cfg(not(target_os = "linux"))]
        let mut webview = WebViewSession::create(config, handler.clone())?;
        #[cfg(target_os = "linux")]
        let mut webview = WebViewSession::create_with_backend(
            config,
            handler.clone(),
            Rc::new(
                nova_webview_editor::nova_webview::remote::HelperBackend::new(helper_program(
                    factory.helper,
                )),
            ),
        )?;
        {
            let host_gui = factory.context.host_gui.clone();
            webview.on_window_closed(move || host_gui.closed(false));
        }
        let drops = Rc::new(file_drop::FileDrops::default());
        {
            let session = session.clone();
            let drops = drops.clone();
            webview.on_files_dropped(move |paths| drops.dropped(&session, paths));
        }
        let webview = Rc::new(RefCell::new(webview));
        dialogs::register(&handler, &session, Rc::downgrade(&webview));
        file_drop::register(&handler, &session, &drops, Rc::downgrade(&webview));
        // Local support information; it goes only to the editor's own page.
        let plugin_id = factory.descriptor.id;
        handler.register_sync("nova.webview.diagnostics", move |_ctx| {
            Ok::<_, String>(
                serde_json::json!({ "report": nova_webview_editor::webview_diagnostics(plugin_id) }),
            )
        });

        let push_timer = Timer::new(crate::gui::EDITOR_TICK, {
            let session = session.clone();
            let webview = webview.clone();
            move || {
                // Busy only if the host re-entered the editor from inside a session call.
                if let Ok(mut webview) = webview.try_borrow_mut() {
                    webview.poll();
                }
                session.push_changes();
            }
        });
        push_timer.start(run_loop);
        let signal_timer = Timer::new(nova_signal::DEFAULT_ANALYSIS_INTERVAL, {
            let signals = signals.clone();
            move || signals.tick()
        });
        signal_timer.start(run_loop);

        Ok(Self {
            session,
            signals,
            webview,
            push_timer,
            signal_timer,
        })
    }
}

impl GuiRuntime for EditorRuntime {
    fn set_scale(&mut self, scale: f64) -> PluginResult<()> {
        self.webview.borrow_mut().set_scale(scale)
    }

    fn set_size(&mut self, size: GuiSize) -> PluginResult<()> {
        self.webview.borrow_mut().set_size(size)
    }

    fn show(&mut self, run_loop: &RunLoopLocal) -> PluginResult<()> {
        self.webview.borrow_mut().show()?;
        self.signals.set_visible(true);
        self.push_timer.start(run_loop);
        self.signal_timer.start(run_loop);
        Ok(())
    }

    fn set_title(&mut self, title: &str) -> PluginResult<()> {
        self.webview.borrow_mut().set_title(title)
    }

    fn hide(&mut self) -> PluginResult<()> {
        self.push_timer.stop();
        self.signal_timer.stop();
        self.signals.set_visible(false);
        self.webview.borrow_mut().hide()
    }

    /// plugin.toml's `keep_alive`: the page keeps running out of the host's view, as a
    /// hidden editor does (no pushes, no analysis; the page holds its parameter changes
    /// and its frames stop), until the next open takes it.
    fn park(&mut self) -> bool {
        let info = self.session.shared.info;
        if !info.ui.keep_alive {
            return false;
        }
        let parked = self
            .hide()
            .and_then(|()| self.webview.borrow_mut().detach());
        if let Err(error) = &parked {
            log::debug!("{}: the closed editor isn't kept: {error}", info.name);
        }
        parked.is_ok()
    }

    fn unpark(&mut self, run_loop: &RunLoopLocal, window: GuiWindow) -> PluginResult<()> {
        self.webview.borrow_mut().attach(window)?;
        self.show(run_loop)
    }
}

impl Drop for EditorRuntime {
    fn drop(&mut self) {
        self.push_timer.stop();
        self.signal_timer.stop();
        self.signals.shutdown();
        self.session.params_channel.borrow_mut().take();
        self.session
            .shared
            .editor
            .midi_wanted
            .store(false, Ordering::Relaxed);
        log::debug!("editor closed: timers stopped, signal worker joined");
    }
}

pub(crate) fn create_controller(
    shared: Arc<Shared>,
    descriptor: PluginDescriptor,
    context: &PluginInstanceContext,
    ui: UiSource,
    helper: &'static [u8],
) -> Option<Arc<dyn nova_plugin_api::PluginGuiExtension>> {
    let resize = crate::gui::resize_handle(&shared);
    Some(crate::gui::controller(
        EditorFactory {
            shared,
            descriptor,
            context: context.clone(),
            resize: resize.clone(),
            ui,
            helper,
        },
        resize,
        context,
    ))
}

#[cfg(test)]
mod tests {
    use super::devtools_enabled;
    use std::ffi::OsStr;

    #[test]
    fn release_builds_open_the_inspector_only_when_asked() {
        assert!(devtools_enabled(true, None));
        assert!(!devtools_enabled(false, None));
        assert!(devtools_enabled(false, Some(OsStr::new("1"))));
        assert!(!devtools_enabled(false, Some(OsStr::new("0"))));
        assert!(!devtools_enabled(false, Some(OsStr::new("yes"))));
    }
}
