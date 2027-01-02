use std::sync::Arc;
use std::time::Instant;

use crate::quirks;
use crate::runtime::{GuiFactory, GuiRuntimeHandle, GuiThreadLease, is_gui_thread};
use crate::window::StoredParentWindow;
use nova_format_runtime::PLATFORM_GUI_API;
use nova_host_context::HostContext;
use nova_plugin_api::{
    GuiApi, GuiConfig, GuiResizeHints, GuiSize, HostGui, HostWindow, PluginError,
    PluginGuiApiSupportExtension, PluginGuiExtension, PluginGuiMainThreadExtension,
    PluginGuiQueryExtension, PluginResult,
};
use parking_lot::Mutex;

mod creation;
mod resize;
mod system_scale;

use self::creation::{Creation, Placement};
pub use self::resize::GuiResizeHandle;
use self::resize::HostGuiLayout;
use self::system_scale::SystemScale;

/// The editor's smallest and largest sizes, in logical pixels.
#[derive(Debug, Clone, Copy)]
pub struct GuiSizeLimits {
    /// The smallest size; a minimum above its maximum yields to the maximum.
    pub min: GuiSize,
    /// The largest size.
    pub max: GuiSize,
}

impl GuiSizeLimits {
    /// `size` kept within the limits. Where a minimum is above its maximum the maximum
    /// wins, rather than panicking the way `u32::clamp` does.
    pub(crate) fn clamp(&self, size: GuiSize) -> GuiSize {
        GuiSize {
            width: size.width.max(self.min.width).min(self.max.width),
            height: size.height.max(self.min.height).min(self.max.height),
        }
    }

    /// The limits multiplied by `factor` (logical pixels to a host's physical pixels).
    pub(crate) fn scaled(&self, factor: f64) -> Self {
        Self {
            min: resize::scale_size(self.min, factor),
            max: resize::scale_size(self.max, factor),
        }
    }
}

/// The editor as a [`PluginGuiExtension`], for every format backend.
///
/// The editor itself (a [`GuiRuntime`](crate::GuiRuntime)) lives in TLS on the GUI thread,
/// made by a [`GuiFactory`] once the host has given a parent. A factory that can open
/// windows of its own also takes CLAP's floating editors ([`GuiFactory::supports_floating`]).
/// Methods may be entered from host callback threads; GUI runtime work is serialized through
/// the GUI run loop once a parent has established the owning GUI thread. Never call it
/// from the audio callback: it locks and allocates.
pub struct GuiController {
    factory: Arc<dyn GuiFactory>,
    layout: Arc<HostGuiLayout>,
    runtime: Arc<Mutex<GuiRuntimeState>>,
    host_context: HostContext,
    /// Told when an editor the host asked for couldn't be made (CLAP `gui.closed`).
    host_gui: Arc<dyn HostGui>,
    /// The system's scale for hosts that send none ([`quirks::editor_scale`]).
    system_scale: SystemScale,
}

struct GuiRuntimeState {
    session: Option<GuiSession>,
    /// The newest session's number. Editor creation is posted to the GUI run loop, so it
    /// runs after the host's call has returned, possibly after the session it was for has
    /// been destroyed or replaced: a posted creation compares its generation with the
    /// session's and tears down a runtime nobody is waiting for.
    generation: u64,
    last_runtime_destroyed_at: Option<Instant>,
    /// At most one creation runs at a time ([`quirks::reopen_delay`]).
    creation: Creation,
    /// The newest session that asked for a runtime while another creation was in flight;
    /// its creation starts when that one ends.
    pending_creation: Option<u64>,
    /// The editor of a closed session, kept running hidden for the next one
    /// ([`GuiRuntime::park`](crate::GuiRuntime::park)). Destroyed with the controller.
    parked: Option<GuiRuntimeHandle>,
    /// The last scale the host sent (`set_scale`), for any session; `None` while it has
    /// sent none, when the system's is taken ([`quirks::editor_scale`]).
    host_scale: Option<f64>,
}

impl GuiRuntimeState {
    /// Starts the factory's quiet period before the next editor ([`quirks::reopen_delay`]).
    fn note_runtime_destroyed(&mut self) {
        self.last_runtime_destroyed_at = Some(Instant::now());
    }
}

/// Destroys `handle` and notes when ([`GuiRuntimeState::note_runtime_destroyed`]).
fn destroy_runtime(runtime: &Mutex<GuiRuntimeState>, handle: GuiRuntimeHandle) {
    handle.destroy();
    runtime.lock().note_runtime_destroyed();
}

/// What the host opened with `create()`. An embedded editor's native view can't be made
/// without a parent, so the session exists (and answers size and scale) before its runtime
/// does.
struct GuiSession {
    generation: u64,
    configuration: GuiConfig,
    scale: f64,
    /// Embedded editors: the host's view. Floating ones have none.
    parent: Option<StoredParentWindow>,
    /// Floating editors: the window to stay above, and the title (CLAP `set_transient`,
    /// `suggest_title`).
    transient_for: Option<StoredParentWindow>,
    title: Option<String>,
    /// Holds the GUI thread from `set_parent` (or a floating editor's first `show`) until
    /// the session ends.
    parent_lease: Option<GuiThreadLease>,
    handle: Option<GuiRuntimeHandle>,
    visible: bool,
}

impl GuiSession {
    /// Where the editor goes, once it can be made: embedded editors need their parent.
    fn placement(&self) -> Option<Placement> {
        if self.configuration.is_floating {
            Some(Placement::Floating {
                title: self.title.clone().unwrap_or_default(),
                transient_for: self.transient_for,
                api: self.configuration.api,
            })
        } else {
            self.parent.map(Placement::Embedded)
        }
    }
}

/// The resize state and the session's state, without the factory. Uses `try_lock`, so it
/// never waits: a session locked elsewhere shows as `"locked"`.
impl std::fmt::Debug for GuiController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("GuiController");
        debug.field("layout", &self.layout);
        match self.runtime.try_lock() {
            Some(state) => debug
                .field("generation", &state.generation)
                .field(
                    "session",
                    &state.session.as_ref().map(|session| {
                        (
                            session.generation,
                            session.configuration,
                            session.handle.is_some(),
                            session.visible,
                        )
                    }),
                )
                .field("parked", &state.parked.is_some()),
            None => debug.field("session", &"locked"),
        };
        debug
            .field("host_context", &self.host_context)
            .finish_non_exhaustive()
    }
}

const _: () = {
    fn assert_send_sync<T: Send + Sync>() {}

    // Shared with host callbacks and product command handlers. Native GUI objects, tied to
    // their thread, stay behind run-loop dispatch and TLS.
    let _ = assert_send_sync::<GuiController>;
    let _ = assert_send_sync::<GuiResizeHandle>;
};

impl GuiController {
    /// A controller making editors with `factory`, sharing size state with
    /// `resize_handle` (which the editor uses to ask for resizes). `host_gui` is the
    /// loaded format's host window: its size unit (physical pixels or logical points), and
    /// where an editor that failed to open is reported.
    pub fn new_with_resize_handle(
        factory: impl GuiFactory,
        resize_handle: GuiResizeHandle,
        host_context: HostContext,
        host_gui: Arc<dyn HostGui>,
    ) -> Self {
        Self::with_system_scale(
            factory,
            resize_handle,
            host_context,
            host_gui,
            Arc::new(quirks::window_scale::of),
            quirks::window_scale::FOLLOWS_MONITOR_MOVES,
        )
    }

    /// As [`new_with_resize_handle`](Self::new_with_resize_handle), reading the system's
    /// scale with `reader` and following it while the window is open if `follows_moves`.
    fn with_system_scale(
        factory: impl GuiFactory,
        resize_handle: GuiResizeHandle,
        host_context: HostContext,
        host_gui: Arc<dyn HostGui>,
        reader: Arc<quirks::window_scale::Reader>,
        follows_moves: bool,
    ) -> Self {
        resize_handle.set_host_size_unit(host_gui.size_unit());
        let runtime = Arc::new(Mutex::new(GuiRuntimeState {
            session: None,
            generation: 0,
            last_runtime_destroyed_at: None,
            creation: Creation::Idle,
            pending_creation: None,
            parked: None,
            host_scale: None,
        }));
        let layout = resize_handle.layout;
        Self {
            factory: Arc::new(factory),
            system_scale: SystemScale {
                runtime: runtime.clone(),
                layout: layout.clone(),
                host_gui: host_gui.clone(),
                host_context: host_context.clone(),
                reader,
                follows_moves,
                applying: Arc::default(),
            },
            layout,
            runtime,
            host_context,
            host_gui,
        }
    }

    /// Ends the session, if there is one. Its editor is parked for the next session when
    /// it can be (an embedded editor the factory keeps alive), and destroyed otherwise. A
    /// creation in flight for the session finds it gone (or replaced, with another
    /// generation) when it finishes and destroys the runtime it made.
    fn destroy_gui_session(&self) {
        let session = self.runtime.lock().session.take();
        let Some(mut session) = session else {
            return;
        };
        let parks = !session.configuration.is_floating;
        if let Some(handle) = session.handle.take_if(|handle| parks && handle.park()) {
            log::debug!(
                "gui controller: session {}'s editor is parked",
                session.generation
            );
            let replaced = self.runtime.lock().parked.replace(handle);
            if let Some(replaced) = replaced {
                destroy_runtime(&self.runtime, replaced);
            }
        }
        if drop_session(Some(session)) {
            self.runtime.lock().note_runtime_destroyed();
        }
    }

    fn schedule_runtime_creation(&self, generation: u64) -> PluginResult<()> {
        creation::schedule_runtime_creation(
            creation::Shared {
                factory: self.factory.clone(),
                runtime: self.runtime.clone(),
                layout: self.layout.clone(),
                host_gui: self.host_gui.clone(),
                host_hears_lost_editors: self.host_context.plugin_format
                    == nova_host_context::LoadedFormat::Clap,
            },
            generation,
        )
    }
}

impl PluginGuiApiSupportExtension for GuiController {
    fn is_api_supported(&self, api: GuiApi, is_floating: bool) -> bool {
        if is_floating {
            self.factory.supports_floating(api)
        } else {
            api == PLATFORM_GUI_API
        }
    }
}

impl PluginGuiQueryExtension for GuiController {
    fn preferred_api(&self) -> Option<GuiConfig> {
        // Embedded in the host's window, in the platform's toolkit.
        Some(GuiConfig {
            api: PLATFORM_GUI_API,
            is_floating: false,
        })
    }

    fn get_size(&self) -> PluginResult<GuiSize> {
        Ok(self.layout.accepted_size())
    }

    fn can_resize(&self) -> bool {
        self.layout.can_resize()
    }

    fn resize_hints(&self) -> Option<GuiResizeHints> {
        Some(self.layout.resize_hints())
    }

    fn adjust_size(&self, size: GuiSize) -> PluginResult<GuiSize> {
        Ok(self.layout.clamp_size(size))
    }
}

impl PluginGuiMainThreadExtension for GuiController {
    fn create(&self, configuration: GuiConfig) -> PluginResult<()> {
        if !PluginGuiApiSupportExtension::is_api_supported(
            self,
            configuration.api,
            configuration.is_floating,
        ) {
            log::debug!("gui controller: refused to create an editor for {configuration:?}");
            return Err(PluginError::Message("unsupported GUI configuration".into()));
        }
        self.destroy_gui_session();
        // Where the system's scale doesn't depend on the parent (Linux), the host's first
        // `get_size` already has it.
        let host_scale = self.runtime.lock().host_scale;
        let scale = self
            .system_scale
            .editor_scale(host_scale, None)
            .unwrap_or_else(|| self.layout.scale());
        self.layout.set_scale(scale);
        let generation = {
            let mut state = self.runtime.lock();
            state.generation = state.generation.wrapping_add(1);
            let generation = state.generation;
            state.session = Some(GuiSession {
                generation,
                configuration,
                scale,
                parent: None,
                transient_for: None,
                title: None,
                parent_lease: None,
                handle: None,
                // Visible until hidden: see "Hosts that never call `show`" in `quirks`.
                visible: true,
            });
            generation
        };
        log::debug!("gui controller: session {generation} created: {configuration:?}");
        Ok(())
    }

    fn destroy(&self) {
        self.destroy_gui_session();
    }

    fn set_scale(&self, scale: f64) -> PluginResult<()> {
        if !(scale.is_finite() && scale > 0.0) {
            // Refusing lets the host fall back to its own scaling instead of giving the
            // editor infinite or NaN bounds.
            log::warn!("gui controller: set_scale rejected unusable scale {scale}");
            return Err(PluginError::InvalidState);
        }
        let (handle, parent) = {
            let mut state = self.runtime.lock();
            state.host_scale = Some(scale);
            state.session.as_ref().map_or((None, None), |session| {
                (session.handle.clone(), session.parent)
            })
        };
        let scale = self
            .system_scale
            .editor_scale(Some(scale), parent)
            .unwrap_or(scale);
        if let Some(session) = &mut self.runtime.lock().session {
            session.scale = scale;
        }
        let previous_size = self.layout.accepted_size();
        self.layout.set_scale(scale);
        if let Some(handle) = handle {
            handle.set_scale(scale)?;
            // A physical-pixel host's size grew or shrank with the scale; the host resizes
            // its window to it after `get_size`, and the editor follows now.
            let size = self.layout.accepted_size();
            if size != previous_size {
                handle.set_size(size)?;
            }
        }
        Ok(())
    }

    fn set_size(&self, requested_size: GuiSize) -> PluginResult<()> {
        let size = self.layout.clamp_size(requested_size);
        let reapply = quirks::applies_size(self.layout.accepted_size(), size);
        let handle = {
            self.runtime
                .lock()
                .session
                .as_ref()
                .and_then(|session| session.handle.clone())
        };

        if let Some(handle) = handle {
            if reapply {
                handle.set_size(size)?;
            }
            if quirks::resync_bounds_after_set_size(&self.host_context) {
                handle.post_set_size(size)?;
            }
        }
        // Recorded even when unchanged: `request_resize` tells a host that sized the
        // editor from one that didn't by this call having been made.
        self.layout.store_accepted_size(size);
        Ok(())
    }

    fn set_parent(&self, window: HostWindow) -> PluginResult<()> {
        let parent = StoredParentWindow::from_host_window(window);
        let (generation, needs_parent_lease) = {
            let state = self.runtime.lock();
            let session = state.session.as_ref().ok_or(PluginError::InvalidState)?;
            if session.configuration.is_floating {
                return Err(PluginError::InvalidState);
            }
            let needs_parent_lease = if session.parent.is_some() {
                if !is_gui_thread() {
                    log::warn!("gui controller: refused a new parent from another thread");
                    return Err(PluginError::UnsupportedHostGuiThreadingModel);
                }
                false
            } else {
                true
            };
            (session.generation, needs_parent_lease)
        };

        let parent_lease = needs_parent_lease
            .then(GuiThreadLease::acquire)
            .transpose()?;

        let old_handle = {
            let mut state = self.runtime.lock();
            let session = state.session.as_mut().ok_or(PluginError::InvalidState)?;
            if session.generation != generation {
                drop(parent_lease);
                return Err(PluginError::InvalidState);
            }
            // Toolkits rarely support moving a child view to another parent (the WebView
            // doesn't): the old runtime goes and a new one is made on the new parent.
            session.handle.take()
        };
        if let Some(handle) = old_handle {
            log::debug!("gui controller: session {generation} reparented; recreating its editor");
            destroy_runtime(&self.runtime, handle);
        }

        let mut state = self.runtime.lock();
        let session = state.session.as_mut().ok_or(PluginError::InvalidState)?;
        if session.generation != generation {
            drop(state);
            drop(parent_lease);
            return Err(PluginError::InvalidState);
        }
        session.parent = Some(parent);
        if let Some(parent_lease) = parent_lease {
            session.parent_lease = Some(parent_lease);
        }
        let host_scale = state.host_scale;
        drop(state);
        // The parent's window says what the system's scale is (Windows), which a scale
        // that arrived before it couldn't go by.
        let size_before = self.layout.accepted_size();
        if let Some(scale) = self.system_scale.editor_scale(host_scale, Some(parent)) {
            if let Some(session) = &mut self.runtime.lock().session
                && session.generation == generation
            {
                session.scale = scale;
            }
            self.layout.set_scale(scale);
        }
        let tell_host = self.layout.accepted_size() != size_before;
        // The editor is made after this call returns, so a host that destroys or
        // re-creates from inside it can't re-enter the creation. If scheduling fails the
        // session stays without a runtime, and a later show or set_parent tries again.
        self.schedule_runtime_creation(generation)?;
        // Also after the call returns: the host hears of a size the parent's scale
        // changed, and the window's scale is followed while the host sends none.
        if let Err(error) = self.system_scale.start(generation, tell_host) {
            log::warn!("gui controller: {error:?}");
        }
        Ok(())
    }

    fn show(&self) -> PluginResult<()> {
        let (generation, handle, needs_lease) = {
            let state = self.runtime.lock();
            let session = state.session.as_ref().ok_or(PluginError::InvalidState)?;
            if session.handle.is_none() && session.placement().is_none() {
                return Err(PluginError::InvalidState);
            }
            // A floating editor has no `set_parent` to take the GUI thread: its first
            // `show` does.
            let needs_lease = session.configuration.is_floating && session.parent_lease.is_none();
            (session.generation, session.handle.clone(), needs_lease)
        };
        if needs_lease {
            let lease = GuiThreadLease::acquire()?;
            let mut state = self.runtime.lock();
            match &mut state.session {
                Some(session) if session.generation == generation => {
                    session.parent_lease = Some(lease);
                }
                _ => return Err(PluginError::InvalidState),
            }
        }

        if let Some(handle) = handle {
            handle.show()?;
        } else {
            self.schedule_runtime_creation(generation)?;
        }
        if let Some(session) = &mut self.runtime.lock().session
            && session.generation == generation
        {
            session.visible = true;
        }
        Ok(())
    }

    fn set_transient(&self, window: HostWindow) -> PluginResult<()> {
        let window = StoredParentWindow::from_host_window(window);
        // Taken when the editor opens; a window already open keeps its place.
        self.floating_session(|session| session.transient_for = Some(window))
    }

    fn suggest_title(&self, title: &str) {
        let handle = self.floating_session(|session| {
            session.title = Some(title.to_string());
            session.handle.clone()
        });
        if let Ok(Some(handle)) = handle
            && let Err(error) = handle.set_title(title.to_string())
        {
            log::debug!("gui controller: set_title failed: {error:?}");
        }
    }

    fn hide(&self) -> PluginResult<()> {
        let (generation, handle) = {
            let state = self.runtime.lock();
            let session = state.session.as_ref().ok_or(PluginError::InvalidState)?;
            (session.generation, session.handle.clone())
        };
        if let Some(handle) = handle {
            handle.hide()?;
        }
        if let Some(session) = &mut self.runtime.lock().session
            && session.generation == generation
        {
            session.visible = false;
        }
        Ok(())
    }
}

impl GuiController {
    fn floating_session<R>(&self, f: impl FnOnce(&mut GuiSession) -> R) -> PluginResult<R> {
        let mut state = self.runtime.lock();
        match &mut state.session {
            Some(session) if session.configuration.is_floating => Ok(f(session)),
            _ => Err(PluginError::InvalidState),
        }
    }
}

impl PluginGuiExtension for GuiController {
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

/// Ends `session`, answering whether it had a runtime to destroy.
fn drop_session(session: Option<GuiSession>) -> bool {
    let Some(mut session) = session else {
        return false;
    };
    log::debug!("gui controller: session {} destroyed", session.generation);
    let handle = session.handle.take();
    let had_runtime = handle.is_some();
    if let Some(handle) = handle {
        handle.destroy();
    }
    // The parent lease goes only after the runtime is closed, so the GUI thread isn't
    // given up before the editor is gone from it.
    drop(session.parent_lease.take());
    had_runtime
}

impl Drop for GuiController {
    /// The plugin is going: its editor closes, parked or not.
    fn drop(&mut self) {
        let (session, parked) = {
            let mut state = self.runtime.lock();
            (state.session.take(), state.parked.take())
        };
        drop_session(session);
        if let Some(parked) = parked {
            log::debug!("gui controller: the parked editor closes with its plugin");
            parked.destroy();
        }
    }
}

#[cfg(test)]
mod tests;
