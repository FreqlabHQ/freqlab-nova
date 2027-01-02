//! Posted editor creation: one at a time, after the factory's quiet period since the last
//! teardown, attaching the new runtime to the session that asked for it.
//!
//! A posted creation carries only its session's number. Where the editor goes (the
//! parent) is read from the session when the creation runs, and checked again once the
//! runtime exists: a host that replaced the parent meanwhile gets its editor there, not
//! in a view it may already have freed.

use std::sync::Arc;

use nova_plugin_api::{GuiApi, GuiConfig, GuiSize, HostGui, PluginError, PluginResult};
use novonotes_run_loop::{RunLoop, RunLoopLocal};
use parking_lot::Mutex;

use crate::quirks;
use crate::runtime::{
    GuiFactory, GuiRuntimeHandle, GuiRuntimeRequest, GuiWindow, create_gui_runtime_handle,
};
use crate::window::StoredParentWindow;

use super::resize::HostGuiLayout;
use super::{GuiRuntimeState, destroy_runtime};

/// Whether a runtime is being created. While one is, a session that asks for a runtime is
/// only remembered (`GuiRuntimeState::pending_creation`).
///
/// There is no "destroy requested" mark: a session destroyed or replaced during the
/// creation is gone or has another generation when the creation finishes, and one given
/// another parent has another placement, which [`CreationInFlight::finish`] checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Creation {
    Idle,
    InFlight { generation: u64 },
}

/// Marks one runtime creation as in flight and clears that mark when the creation ends,
/// however it ends: an early return, a failed factory, or a job dropped unrun because the
/// run loop shut down. Without this, a leftover mark makes every later open only record a
/// pending request, and the editor stays blank.
pub(super) struct CreationInFlight {
    runtime: Arc<Mutex<GuiRuntimeState>>,
    generation: u64,
    armed: bool,
}

impl CreationInFlight {
    fn new(runtime: Arc<Mutex<GuiRuntimeState>>, generation: u64) -> Self {
        Self {
            runtime,
            generation,
            armed: true,
        }
    }

    /// Ends the creation once a runtime exists in `made_in`, reporting whether that
    /// runtime is stale: the session it was made for closed, was replaced, or was moved
    /// to another parent meanwhile. Whatever session is current then becomes the pending
    /// request, so it gets a runtime of its own.
    fn finish(&mut self, made_in: &Placement) -> bool {
        self.armed = false;
        let mut state = self.runtime.lock();
        let current = state.session.as_ref().map(|session| session.generation);
        let stale = !state.session.as_ref().is_some_and(|session| {
            session.generation == self.generation && session.placement().as_ref() == Some(made_in)
        });
        if state.creation
            == (Creation::InFlight {
                generation: self.generation,
            })
        {
            state.creation = Creation::Idle;
            if stale {
                state.pending_creation = current;
            }
        }
        stale
    }
}

impl Drop for CreationInFlight {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Only if this creation is still the one in flight; a pending request for a newer
        // session is kept so it can run next.
        let mut state = self.runtime.lock();
        if state.creation
            == (Creation::InFlight {
                generation: self.generation,
            })
        {
            state.creation = Creation::Idle;
            if state.pending_creation == Some(self.generation) {
                state.pending_creation = None;
            }
        }
    }
}

/// What every creation shares with the controller.
#[derive(Clone)]
pub(super) struct Shared {
    pub(super) factory: Arc<dyn GuiFactory>,
    pub(super) runtime: Arc<Mutex<GuiRuntimeState>>,
    pub(super) layout: Arc<HostGuiLayout>,
    pub(super) host_gui: Arc<dyn HostGui>,
    /// The host closes the window of an editor reported lost (CLAP `gui.closed`); for the
    /// others (VST3, AU) the controller shows a notice in the editor's place instead.
    pub(super) host_hears_lost_editors: bool,
}

/// Everything a posted creation needs. It moves into the run-loop callback (and into the
/// quiet-period timer), carrying its [`CreationInFlight`] with it.
struct RuntimeCreationJob {
    shared: Shared,
    configuration: GuiConfig,
    generation: u64,
    in_flight: CreationInFlight,
}

/// Where the session's editor goes, as stored (the handles are made on the GUI thread).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Placement {
    Embedded(StoredParentWindow),
    Floating {
        title: String,
        transient_for: Option<StoredParentWindow>,
        api: GuiApi,
    },
}

impl Placement {
    fn window(&self) -> PluginResult<GuiWindow> {
        Ok(match self {
            Self::Embedded(parent) => GuiWindow::Embedded(parent.to_parent_window_handle()?),
            Self::Floating {
                title,
                transient_for,
                api,
            } => GuiWindow::Floating {
                title: title.clone(),
                transient_for: transient_for
                    .map(StoredParentWindow::to_parent_window_handle)
                    .transpose()?,
                api: *api,
            },
        })
    }
}

pub(super) fn schedule_runtime_creation(shared: Shared, generation: u64) -> PluginResult<()> {
    let configuration = {
        let mut state = shared.runtime.lock();
        if let Creation::InFlight {
            generation: running,
        } = state.creation
        {
            log::debug!(
                "gui controller: session {generation} waits for session {running}'s editor creation"
            );
            state.pending_creation = Some(generation);
            return Ok(());
        }
        let session = state.session.as_ref().ok_or(PluginError::InvalidState)?;
        if session.generation != generation {
            return Err(PluginError::InvalidState);
        }
        if session.handle.is_some() {
            return Ok(());
        }
        if session.placement().is_none() || session.parent_lease.is_none() {
            return Err(PluginError::InvalidState);
        }
        let configuration = session.configuration;
        state.creation = Creation::InFlight { generation };
        state.pending_creation = None;
        configuration
    };

    let job = RuntimeCreationJob {
        in_flight: CreationInFlight::new(shared.runtime.clone(), generation),
        shared,
        configuration,
        generation,
    };
    // If the post fails, the job is dropped right here and its guard clears the in-flight
    // mark, so a later show or set_parent can try again.
    if RunLoop::post(move |run_loop| run_runtime_creation(run_loop, job)).is_err() {
        log::warn!("gui controller: session {generation}'s editor creation could not be posted");
        return Err(PluginError::InvalidState);
    }
    Ok(())
}

fn run_runtime_creation(run_loop: &RunLoopLocal, mut job: RuntimeCreationJob) {
    // A parked editor goes in first. One that doesn't is torn down here, so the new editor
    // waits out the quiet period after it, as after any teardown.
    let reopened = reopen_parked(run_loop, &job);
    let since_teardown = job
        .shared
        .runtime
        .lock()
        .last_runtime_destroyed_at
        .map(|at| at.elapsed());
    let wait = quirks::reopen_delay(since_teardown, job.shared.factory.recreate_quiet_period());
    if let (None, Some(wait)) = (&reopened, wait) {
        // Wait on the run loop rather than sleeping: a sleep would block the host's UI
        // thread for up to the whole quiet period and stop the previous editor's teardown
        // from making progress. The job (with its in-flight guard) moves into the timer, so
        // no other creation starts while it waits; if the run loop shuts down first,
        // dropping the job clears the mark.
        log::debug!(
            "gui controller: session {}'s editor opens in {} ms, after the last one's teardown",
            job.generation,
            wait.as_millis()
        );
        run_loop
            .schedule(wait, move |run_loop| run_runtime_creation(run_loop, job))
            .detach();
        return;
    }
    attach_runtime(run_loop, &mut job, reopened);
    // Every path ends here: end this creation first, so the pending request (if any) can
    // start its own.
    let RuntimeCreationJob {
        shared, in_flight, ..
    } = job;
    drop(in_flight);
    schedule_pending_runtime_creation(shared);
}

/// Gives the session `reopened` (a parked editor already in its window), or else a new
/// editor, and what the host set while it was being made.
fn attach_runtime(
    run_loop: &RunLoopLocal,
    job: &mut RuntimeCreationJob,
    reopened: Option<GuiRuntimeHandle>,
) {
    let generation = job.generation;
    let handle = match create_runtime_on_gui_thread(run_loop, job, reopened) {
        Ok(Some(handle)) => handle,
        Ok(None) => return,
        Err(error) => {
            log::warn!("gui controller: session {generation}'s editor was not created: {error:?}");
            match stand_in(run_loop, job, &error) {
                Some(handle) => handle,
                None => {
                    report_lost_editor(job);
                    return;
                }
            }
        }
    };
    let runtime = job.shared.runtime.as_ref();
    let destroy = |handle| destroy_runtime(runtime, handle);

    let Some(latest) = latest_runtime_state(runtime, job.shared.layout.as_ref(), generation) else {
        destroy(handle);
        return;
    };
    let applied = handle
        .set_size(latest.size)
        .and_then(|()| handle.set_scale(latest.scale))
        .and_then(|()| {
            if latest.visible {
                Ok(())
            } else {
                handle.hide()
            }
        });
    if let Err(error) = applied {
        log::warn!(
            "gui controller: session {generation}'s new editor refused its size, scale or visibility: {error:?}"
        );
        destroy(handle);
        report_lost_editor(job);
        return;
    }

    let mut state = runtime.lock();
    match state.session.as_mut() {
        Some(session) if session.generation == generation => {
            if let Some(previous) = session.handle.replace(handle) {
                drop(state);
                destroy(previous);
                return;
            }
            if state.pending_creation == Some(generation) {
                state.pending_creation = None;
            }
            log::debug!("gui controller: session {generation}'s editor is open");
        }
        _ => {
            drop(state);
            destroy(handle);
        }
    }
}

/// A notice in the place of the session's editor that couldn't be made, for a host that
/// can't be told it failed: without it, VST3 and AU hosts show an empty window. `None`
/// when the host can be told, or for a floating editor (it has no window to stand in).
fn stand_in(
    run_loop: &RunLoopLocal,
    job: &RuntimeCreationJob,
    error: &PluginError,
) -> Option<GuiRuntimeHandle> {
    if job.shared.host_hears_lost_editors {
        return None;
    }
    let SessionNow { placement, .. } = latest_runtime_state(
        job.shared.runtime.as_ref(),
        job.shared.layout.as_ref(),
        job.generation,
    )?;
    let Ok(GuiWindow::Embedded(parent)) = placement.window() else {
        return None;
    };
    let text = crate::notice::failed_editor_text(error);
    let factory = job.shared.factory.as_ref();
    create_gui_runtime_handle(
        |run_loop| factory.create_failure_runtime(run_loop, &parent, &text),
        run_loop,
    )
    .inspect_err(|error| log::warn!("gui controller: no notice in the editor's place: {error:?}"))
    .ok()
}

/// Tells the host that the editor it asked for won't open (CLAP `gui.closed(true)`), so it
/// destroys the session rather than show an empty window. Only for the current session:
/// one closed or replaced meanwhile has nothing to report. The host may destroy the
/// session from inside the call, so no lock is held.
fn report_lost_editor(job: &RuntimeCreationJob) {
    let current = job
        .shared
        .runtime
        .lock()
        .session
        .as_ref()
        .is_some_and(|session| session.generation == job.generation);
    if current {
        log::warn!(
            "gui controller: told the host session {}'s editor is gone",
            job.generation
        );
        job.shared.host_gui.closed(true);
    }
}

fn schedule_pending_runtime_creation(shared: Shared) {
    let Some(generation) = shared.runtime.lock().pending_creation.take() else {
        return;
    };
    // A session that has its runtime by now is skipped by the scheduling itself. One that
    // closed, or has no parent yet, is refused: its next show or parent starts a creation.
    if let Err(error) = schedule_runtime_creation(shared, generation) {
        log::debug!(
            "gui controller: session {generation}'s waiting editor creation was dropped: {error:?}"
        );
    }
}

/// The session's editor, or `None` when the session closed or moved before the editor
/// could be its own (a close and reopen inside the quiet period, say): nothing failed.
fn create_runtime_on_gui_thread(
    run_loop: &RunLoopLocal,
    job: &mut RuntimeCreationJob,
    reopened: Option<GuiRuntimeHandle>,
) -> PluginResult<Option<GuiRuntimeHandle>> {
    let generation = job.generation;
    let Some(SessionNow {
        size,
        scale,
        placement,
        ..
    }) = latest_runtime_state(
        job.shared.runtime.as_ref(),
        job.shared.layout.as_ref(),
        generation,
    )
    else {
        log::debug!("gui controller: session {generation} closed before its editor was created");
        if let Some(reopened) = reopened {
            destroy_runtime(&job.shared.runtime, reopened);
        }
        return Ok(None);
    };
    log::debug!(
        "gui controller: creating session {generation}'s editor: {}x{} at scale {scale}, {:?}",
        size.width,
        size.height,
        job.configuration
    );
    let handle = match reopened {
        Some(handle) => handle,
        None => {
            let factory = job.shared.factory.as_ref();
            let request = GuiRuntimeRequest {
                configuration: job.configuration,
                size,
                scale,
                window: placement.window()?,
            };
            create_gui_runtime_handle(
                |run_loop| factory.create_gui_runtime(run_loop, request),
                run_loop,
            )?
        }
    };
    if job.in_flight.finish(&placement) {
        log::debug!(
            "gui controller: session {generation} closed or moved while its editor was being \
             created"
        );
        destroy_runtime(&job.shared.runtime, handle);
        return Ok(None);
    }
    Ok(Some(handle))
}

/// The parked editor of an earlier session, put into the session's window, if there is
/// one and it goes in. One that doesn't is destroyed, and one closed meanwhile to free the
/// GUI thread is gone; the factory then makes a new editor.
fn reopen_parked(run_loop: &RunLoopLocal, job: &RuntimeCreationJob) -> Option<GuiRuntimeHandle> {
    let placement = latest_runtime_state(
        job.shared.runtime.as_ref(),
        job.shared.layout.as_ref(),
        job.generation,
    )?
    .placement;
    let parked = job.shared.runtime.lock().parked.take()?;
    if parked.is_closed() {
        // Its teardown may have been moments ago: the new editor waits out the quiet
        // period, as after any teardown.
        log::debug!(
            "gui controller: the parked editor was closed to free the GUI thread; making a new one"
        );
        job.shared.runtime.lock().note_runtime_destroyed();
        return None;
    }
    let unparked = placement
        .window()
        .and_then(|window| parked.unpark(run_loop, window));
    match unparked {
        Ok(()) => {
            log::debug!(
                "gui controller: session {} took the parked editor",
                job.generation
            );
            Some(parked)
        }
        Err(error) => {
            log::warn!(
                "gui controller: the parked editor didn't reopen ({error:?}); making a new one"
            );
            destroy_runtime(&job.shared.runtime, parked);
            None
        }
    }
}

/// What a session asks of its editor at the moment it is read.
struct SessionNow {
    visible: bool,
    size: GuiSize,
    scale: f64,
    placement: Placement,
}

/// What the session asks of its editor now, if `generation` is still the current session
/// and it has somewhere to put one.
fn latest_runtime_state(
    runtime: &Mutex<GuiRuntimeState>,
    layout: &HostGuiLayout,
    generation: u64,
) -> Option<SessionNow> {
    let state = runtime.lock();
    let session = state.session.as_ref()?;
    if session.generation != generation {
        return None;
    }
    Some(SessionNow {
        visible: session.visible,
        size: layout.accepted_size(),
        scale: session.scale,
        placement: session.placement()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creating_state(generation: u64) -> Arc<Mutex<GuiRuntimeState>> {
        Arc::new(Mutex::new(GuiRuntimeState {
            session: None,
            generation,
            last_runtime_destroyed_at: None,
            creation: Creation::InFlight { generation },
            pending_creation: None,
            parked: None,
            host_scale: None,
        }))
    }

    #[test]
    fn an_abandoned_creation_clears_the_in_flight_mark() {
        // The session closed (set_parent then destroy) before the posted creation ran, so
        // the job bails out early; a newer session's request is waiting behind it.
        let runtime = creating_state(1);
        runtime.lock().pending_creation = Some(2);
        drop(CreationInFlight::new(runtime.clone(), 1));
        let state = runtime.lock();
        assert_eq!(state.creation, Creation::Idle);
        assert_eq!(state.pending_creation, Some(2));
    }

    fn parent(view: usize) -> StoredParentWindow {
        StoredParentWindow::Cocoa { ns_view: view }
    }

    /// Where [`session`]'s editor goes.
    fn placement() -> Placement {
        Placement::Embedded(parent(1))
    }

    fn session(generation: u64) -> super::super::GuiSession {
        super::super::GuiSession {
            generation,
            configuration: GuiConfig {
                api: GuiApi::Cocoa,
                is_floating: false,
            },
            scale: 1.0,
            parent: Some(parent(1)),
            transient_for: None,
            title: None,
            parent_lease: None,
            handle: None,
            visible: true,
        }
    }

    #[test]
    fn a_runtime_made_for_a_session_still_open_is_kept() {
        let runtime = creating_state(1);
        runtime.lock().session = Some(session(1));
        assert!(!CreationInFlight::new(runtime.clone(), 1).finish(&placement()));
        let state = runtime.lock();
        assert_eq!(state.creation, Creation::Idle);
        assert_eq!(state.pending_creation, None);
    }

    #[test]
    fn a_session_destroyed_during_its_creation_makes_the_runtime_stale() {
        let runtime = creating_state(1);
        runtime.lock().session = Some(session(1));
        let mut in_flight = CreationInFlight::new(runtime.clone(), 1);
        // The host closes the editor while the factory runs.
        runtime.lock().session = None;
        assert!(in_flight.finish(&placement()));
        assert_eq!(runtime.lock().pending_creation, None);
    }

    #[test]
    fn a_session_given_another_parent_during_its_creation_makes_the_runtime_stale() {
        let runtime = creating_state(1);
        runtime.lock().session = Some(session(1));
        let mut in_flight = CreationInFlight::new(runtime.clone(), 1);
        // The host reparents the editor while the factory runs.
        runtime.lock().session.as_mut().expect("the session").parent = Some(parent(2));
        assert!(
            in_flight.finish(&placement()),
            "the runtime is in the parent the host replaced"
        );
        let state = runtime.lock();
        assert_eq!(state.creation, Creation::Idle);
        assert_eq!(
            state.pending_creation,
            Some(1),
            "the session gets a runtime in its new parent"
        );
    }

    #[test]
    fn a_session_opened_during_another_creation_gets_the_next_one() {
        let runtime = creating_state(1);
        runtime.lock().session = Some(session(1));
        let mut in_flight = CreationInFlight::new(runtime.clone(), 1);
        // Destroy, then create again, while the factory runs.
        runtime.lock().session = Some(session(2));
        assert!(
            in_flight.finish(&placement()),
            "the runtime was made for session 1"
        );
        let state = runtime.lock();
        assert_eq!(state.creation, Creation::Idle);
        assert_eq!(state.pending_creation, Some(2));
    }

    #[test]
    fn a_finished_creation_does_not_clear_the_next_one() {
        let runtime = creating_state(1);
        let mut in_flight = CreationInFlight::new(runtime.clone(), 1);
        assert!(
            in_flight.finish(&placement()),
            "no session, so the new runtime is stale"
        );
        // The pending request starts its own creation for the same generation before the
        // first job is dropped.
        runtime.lock().creation = Creation::InFlight { generation: 1 };
        drop(in_flight);
        assert_eq!(
            runtime.lock().creation,
            Creation::InFlight { generation: 1 }
        );
    }
}
