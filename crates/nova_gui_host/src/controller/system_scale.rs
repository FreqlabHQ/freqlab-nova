//! The system's scale for hosts that send none ([`quirks::editor_scale`]): taken when the
//! host gives the editor's parent, then followed while the window moves between monitors.
//!
//! Embedded editors are child windows, which get no `WM_DPICHANGED`, and a host that is
//! per-monitor DPI aware v1 tells its children nothing at all, so the window's scale is
//! looked at on the GUI run loop instead, twice a second while the editor is open and the
//! host has sent no scale.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nova_host_context::HostContext;
use nova_plugin_api::{HostGui, PluginResult};
use novonotes_run_loop::{RunLoop, RunLoopLocal};
use parking_lot::Mutex;

use super::GuiRuntimeState;
use super::resize::HostGuiLayout;
use crate::quirks::{self, window_scale};
use crate::window::StoredParentWindow;

/// How often an open editor's window scale is looked at.
const WATCH_PERIOD: Duration = Duration::from_millis(500);

/// What the watch shares with the controller; it holds no session alive.
#[derive(Clone)]
pub(super) struct SystemScale {
    pub(super) runtime: Arc<Mutex<GuiRuntimeState>>,
    pub(super) layout: Arc<HostGuiLayout>,
    pub(super) host_gui: Arc<dyn HostGui>,
    pub(super) host_context: HostContext,
    pub(super) reader: Arc<window_scale::Reader>,
    /// Whether the watch keeps looking after the first time (the platform's
    /// [`window_scale::FOLLOWS_MONITOR_MOVES`]; tests turn it off and call
    /// [`SystemScale::follow`] themselves).
    pub(super) follows_moves: bool,
    /// Set while a new scale is being applied: asking the host for the new size may run
    /// the run loop inside the host's call, and a look from there must not apply again.
    pub(super) applying: Arc<AtomicBool>,
}

impl SystemScale {
    /// The editor's scale given the host's and the system's for `parent`; `None` to keep
    /// the current one. Logged when the host's is overruled.
    pub(super) fn editor_scale(
        &self,
        host_scale: Option<f64>,
        parent: Option<StoredParentWindow>,
    ) -> Option<f64> {
        let scale = quirks::editor_scale(&self.host_context, host_scale, (self.reader)(parent));
        if let (Some(host), Some(scale)) = (host_scale, scale)
            && (host - scale).abs() > window_scale::SCALE_EPSILON
        {
            log::info!("gui controller: took the window's scale {scale}, not the host's {host}");
        }
        scale
    }

    /// After `set_parent` returns: asks the host for the size the editor now has when
    /// the parent's scale changed it (`tell_host`), then starts following the window's
    /// scale while the host sends none.
    pub(super) fn start(&self, generation: u64, tell_host: bool) -> PluginResult<()> {
        let watch = self.clone();
        RunLoop::post(move |run_loop| {
            if tell_host {
                watch.tell_host_size();
            }
            watch.schedule(run_loop, generation);
        })
        .map_err(|error| {
            nova_plugin_api::PluginError::Message(
                format!("could not follow the window's scale: {error}").into(),
            )
        })
    }

    fn schedule(self, run_loop: &RunLoopLocal, generation: u64) {
        if !self.follows_moves {
            return;
        }
        run_loop
            .schedule(WATCH_PERIOD, move |run_loop| {
                if self.follow(generation) {
                    self.schedule(run_loop, generation);
                }
            })
            .detach();
    }

    /// One look at the window's scale for session `generation`, applying a change.
    /// False once there is nothing to follow: the session ended, or the host sends
    /// scales itself.
    pub(super) fn follow(&self, generation: u64) -> bool {
        let (parent, current) = {
            let state = self.runtime.lock();
            match &state.session {
                Some(session) if session.generation == generation && state.host_scale.is_none() => {
                    (session.parent, session.scale)
                }
                _ => return false,
            }
        };
        if self.applying.load(Ordering::Acquire) {
            return true;
        }
        let Some(scale) = self.editor_scale(None, parent) else {
            return true;
        };
        if (scale - current).abs() <= window_scale::SCALE_EPSILON {
            return true;
        }
        self.applying.store(true, Ordering::Release);
        self.apply(generation, scale);
        self.applying.store(false, Ordering::Release);
        true
    }

    /// The window moved to a monitor at another scale: the editor follows, and the host is
    /// asked for the size that goes with it.
    fn apply(&self, generation: u64, scale: f64) {
        let handle = {
            let mut state = self.runtime.lock();
            let Some(session) = state
                .session
                .as_mut()
                .filter(|session| session.generation == generation)
            else {
                return;
            };
            session.scale = scale;
            session.handle.clone()
        };
        log::info!("gui controller: the editor's window is now at scale {scale}");
        self.layout.set_scale(scale);
        let size = self.layout.accepted_size();
        if let Some(handle) = handle
            && let Err(error) = handle.set_scale(scale).and_then(|()| handle.set_size(size))
        {
            log::warn!("gui controller: the editor refused the window's scale: {error:?}");
        }
        self.tell_host_size();
    }

    /// Asks the host for the editor's size at its new scale. A host that refuses keeps its
    /// window; the editor then takes the host's next `set_size`.
    fn tell_host_size(&self) {
        let size = self.layout.accepted_size();
        if let Err(error) = self.host_gui.request_resize(size) {
            log::debug!(
                "gui controller: the host refused the size {}x{} for the new scale: {error:?}",
                size.width,
                size.height
            );
        }
    }
}
