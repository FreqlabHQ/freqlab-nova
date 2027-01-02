use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::ThreadId;
use std::time::Duration;

use nova_plugin_api::{GuiApi, GuiConfig, GuiSize, PluginError, PluginResult};
use novonotes_run_loop::{RunLoop, RunLoopGuard, RunLoopLocal};
use parking_lot::Mutex;

use crate::window::ParentWindowHandle;

thread_local! {
    // Native GUI objects (WebViews, native views) are bound to the thread that made them,
    // and `GuiController` lives inside a Send/Sync `PluginInstance`: runtimes stay in TLS.
    static GUI_RUNTIMES: RefCell<HashMap<u64, GuiRuntimeEntry>> = RefCell::new(HashMap::new());
    // Work that came up while a runtime call was on the stack (`when_runtimes_idle`).
    static WAITING_FOR_IDLE: RefCell<VecDeque<Box<dyn FnOnce()>>> =
        const { RefCell::new(VecDeque::new()) };
    // Keep the `!Send` run-loop guard on the GUI thread. `GuiThreadLease` is only a
    // cross-thread token; it releases this guard by dispatching back to the owner thread.
    static GUI_RUN_LOOP_GUARD: RefCell<Option<RunLoopGuard>> = const {
        RefCell::new(None)
    };
}

static NEXT_GUI_ID: AtomicU64 = AtomicU64::new(1);
// One GUI thread per process at a time: the first lease fixes the owner until the last is
// released, and a lease asked for on another thread meanwhile is refused
// (`UnsupportedHostGuiThreadingModel`). A host that runs two plugin windows on two UI
// threads at once therefore gets an editor in only one of them.
//
// Parked editors ([`GuiRuntime::park`]) hold the thread too, since their native objects
// live there, but only until another thread asks for it: when they alone hold it, that
// request is refused and they are closed, so the thread is free for the next one.
static GUI_THREAD_STATE: Mutex<GuiThreadState> = Mutex::new(GuiThreadState {
    owner: None,
    ref_count: 0,
    parked: 0,
});

struct GuiThreadState {
    owner: Option<ThreadId>,
    ref_count: usize,
    /// How many of the leases belong to parked editors.
    parked: usize,
}

struct GuiRuntimeEntry {
    runtime: Box<dyn GuiRuntime>,
    /// The handle's mark that the host has closed this editor.
    closed: Arc<AtomicBool>,
    // Keeps the run loop alive until the runtime leaves TLS: timer teardown and editor
    // cleanup may still need it during the runtime's drop, so the lease lives as long as
    // the entry. Marked parked while the editor is.
    lease: GuiThreadLease,
}

/// A hold on the GUI thread's run loop, released when dropped.
///
/// The token is `Send + Sync` because `GuiController` is shared with host callbacks,
/// but the `!Send` run-loop guard itself stays in GUI-thread TLS. Dropping this token
/// from another host thread posts the release back to the owning GUI thread.
pub(crate) struct GuiThreadLease {
    owner: ThreadId,
    /// Held by a parked editor, which gives the thread up when another asks for it.
    parked: bool,
}

/// An open editor, owned by the GUI thread: the WebView session, or a plugin's native
/// view. Made by a [`GuiFactory`] and driven by the [`GuiController`](crate::GuiController).
///
/// Not `Send` or `Sync`: an implementation may hold GUI-thread toolkit state (native views,
/// `Rc`, `RefCell`). Guarding against host threads is the controller's job. Dropping the
/// runtime closes the editor.
///
/// Every method is called on the GUI thread, never re-entrantly.
///
/// # Errors
///
/// A method's error is the editor's own; the controller logs it and, for a call the host
/// made directly, fails that call.
pub trait GuiRuntime: 'static {
    /// The editor's scale factor (physical pixels per logical point): the host's, or the
    /// system's while the host sends none (Windows, Linux). Called once after the editor is
    /// made, with the session's scale, and whenever it changes; on macOS, where sizes are
    /// logical and hosts send no scale, it stays 1.
    ///
    /// # Errors
    ///
    /// See the [trait docs](GuiRuntime#errors).
    fn set_scale(&mut self, scale: f64) -> PluginResult<()>;
    /// The host resized the editor, in the host's units ([`GuiSizeUnit`]).
    ///
    /// # Errors
    ///
    /// See the [trait docs](GuiRuntime#errors).
    ///
    /// [`GuiSizeUnit`]: nova_plugin_api::GuiSizeUnit
    fn set_size(&mut self, size: GuiSize) -> PluginResult<()>;
    /// The host shows the editor. `run_loop` is the GUI thread's, for timers.
    ///
    /// # Errors
    ///
    /// See the [trait docs](GuiRuntime#errors); the default never fails.
    fn show(&mut self, _run_loop: &RunLoopLocal) -> PluginResult<()> {
        Ok(())
    }
    /// The host hides the editor (it stays open).
    ///
    /// # Errors
    ///
    /// See the [trait docs](GuiRuntime#errors); the default never fails.
    fn hide(&mut self) -> PluginResult<()> {
        Ok(())
    }
    /// A floating editor's window title (the host suggested one after it opened).
    ///
    /// # Errors
    ///
    /// See the [trait docs](GuiRuntime#errors); the default never fails.
    fn set_title(&mut self, _title: &str) -> PluginResult<()> {
        Ok(())
    }
    /// The host closed an embedded editor that the plugin keeps for its next open: take
    /// it out of its parent (which the host may free once this returns) and let it run
    /// hidden until [`Self::unpark`]. Answers whether it did; one that didn't is dropped,
    /// as every editor is by default.
    fn park(&mut self) -> bool {
        false
    }
    /// Puts a parked editor into `window` and shows it. The controller then gives it the
    /// session's size, scale and visibility, as it does a new editor. An error drops it,
    /// and the factory makes a new one.
    ///
    /// # Errors
    ///
    /// The editor couldn't go into `window`; the default always fails with
    /// [`PluginError::InvalidState`] (it never parks).
    fn unpark(&mut self, _run_loop: &RunLoopLocal, _window: GuiWindow) -> PluginResult<()> {
        Err(PluginError::InvalidState)
    }
}

/// Where a new editor goes.
#[derive(Debug)]
pub enum GuiWindow {
    /// A child view of the host's view, which the editor embeds in.
    Embedded(ParentWindowHandle),
    /// A window of the editor's own (CLAP's floating editors), kept above the host's
    /// `transient_for` when the host gave one.
    Floating {
        /// The window's title.
        title: String,
        /// The host's window to stay above, if it gave one.
        transient_for: Option<ParentWindowHandle>,
        /// The window system the host asked for (on Linux, X11 or Wayland).
        api: GuiApi,
    },
}

/// What a new editor is made with.
#[derive(Debug)]
#[non_exhaustive]
pub struct GuiRuntimeRequest {
    /// The windowing API and embedding mode the host chose.
    pub configuration: GuiConfig,
    /// The size the host accepted, in the host's units.
    pub size: GuiSize,
    /// The editor's scale factor so far: the host's, or the system's while the host sends
    /// none (always 1 on macOS).
    pub scale: f64,
    /// Where the editor goes.
    pub window: GuiWindow,
}

/// Makes the editor once the host has given a parent.
///
/// The factory itself is `Send + Sync` because it is held inside the plugin instance, but
/// the runtime it returns does not need to be `Send`: it lives in the GUI thread's TLS.
/// Runtime creation may allocate and touch native GUI APIs; it is not realtime-safe.
pub trait GuiFactory: Send + Sync + 'static {
    /// `[main-thread]` Makes the editor, in `request.window`.
    ///
    /// # Errors
    ///
    /// The editor couldn't be made; the host's `create` call fails with this error.
    fn create_gui_runtime(
        &self,
        run_loop: &RunLoopLocal,
        request: GuiRuntimeRequest,
    ) -> PluginResult<Box<dyn GuiRuntime>>;

    /// How long after an editor closes a new one may open. The WebView needs a pause:
    /// without it, rapid reopens can make a child WebView before the previous one's
    /// teardown has finished. Native views need none.
    fn recreate_quiet_period(&self) -> Duration {
        Duration::ZERO
    }

    /// Whether this factory's editors can open in a window of their own on `api` (CLAP's
    /// floating editors). None can by default: they embed.
    fn supports_floating(&self, _api: GuiApi) -> bool {
        false
    }

    /// `[main-thread]` What stands in an embedded editor's place when it couldn't be made
    /// and the host can't be told (VST3 and AU have no call for it; CLAP's `gui.closed`
    /// has the host close the window). By default a native notice saying `text`.
    ///
    /// # Errors
    ///
    /// The stand-in couldn't be made either; the host's window stays empty.
    fn create_failure_runtime(
        &self,
        _run_loop: &RunLoopLocal,
        parent: &ParentWindowHandle,
        text: &str,
    ) -> PluginResult<Box<dyn GuiRuntime>> {
        crate::notice::notice_runtime(parent, text)
    }
}

#[derive(Clone)]
pub(crate) struct GuiRuntimeHandle {
    id: u64,
    /// Set by [`Self::destroy`] before it returns, on whatever thread: from then on no
    /// call reaches the runtime, even while its drop is still waiting for the GUI thread.
    closed: Arc<AtomicBool>,
}

pub(crate) fn create_gui_runtime_handle(
    create: impl FnOnce(&RunLoopLocal) -> PluginResult<Box<dyn GuiRuntime>>,
    run_loop: &RunLoopLocal,
) -> PluginResult<GuiRuntimeHandle> {
    // Dropped with the error if `create` fails, so a failed creation leaves no reference
    // to the GUI thread behind.
    let lease = GuiThreadLease::acquire()?;
    let runtime = create(run_loop)
        .inspect_err(|error| log::warn!("gui runtime: factory failed: {error:?}"))?;
    Ok(insert_gui_runtime(runtime, lease))
}

impl GuiRuntimeHandle {
    /// Closes the editor. The host may free its parent view once this returns, so the
    /// runtime, which holds that view's handle, is dropped inside the call whenever it can
    /// be: on the GUI thread with no runtime call on the stack. Two cases can't:
    ///
    /// - A host that closes the editor from inside a runtime call (re-entrantly, from the
    ///   editor's own request): the runtime is dropped when that call returns.
    /// - A call from another thread: the runtime's drop is posted to the GUI thread, which
    ///   owns the native objects. The formats forbid this; it is tolerated.
    ///
    /// In both, the runtime is closed to every later call before this returns.
    pub(crate) fn destroy(self) {
        let id = self.id;
        self.closed.store(true, Ordering::Release);
        if is_gui_thread() {
            when_runtimes_idle(move || remove_runtime(id));
            return;
        }
        let posted = RunLoop::post(move |_| when_runtimes_idle(move || remove_runtime(id)));
        if let Err(error) = posted {
            log::warn!("gui runtime {id}: could not post its teardown: {error:?}");
        }
    }

    pub(crate) fn set_scale(&self, scale: f64) -> PluginResult<()> {
        self.run_on_gui_thread("set_scale", move |runtime, _| runtime.set_scale(scale))
    }

    pub(crate) fn set_size(&self, size: GuiSize) -> PluginResult<()> {
        self.run_on_gui_thread("set_size", move |runtime, _| runtime.set_size(size))
    }

    pub(crate) fn post_set_size(&self, size: GuiSize) -> PluginResult<()> {
        // For a host that changes the native parent after its call returns
        // (`quirks::resync_bounds_after_set_size`). A session gone by then is skipped.
        self.post("post_set_size", move |runtime, _| runtime.set_size(size))
    }

    pub(crate) fn set_title(&self, title: String) -> PluginResult<()> {
        self.post("set_title", move |runtime, _| runtime.set_title(&title))
    }

    pub(crate) fn show(&self) -> PluginResult<()> {
        self.run_on_gui_thread("show", |runtime, run_loop| runtime.show(run_loop))
    }

    pub(crate) fn hide(&self) -> PluginResult<()> {
        self.run_on_gui_thread("hide", |runtime, _| runtime.hide())
    }

    /// Parks the editor ([`GuiRuntime::park`]). Only inside the host's call on the GUI
    /// thread with no runtime call on the stack, since the host may free the parent as
    /// soon as that call returns; otherwise, or when the editor won't, `false`: destroy
    /// it instead. A parked editor gives the GUI thread up when another thread asks for
    /// it (see `GUI_THREAD_STATE`).
    pub(crate) fn park(&self) -> bool {
        if !is_gui_thread() || runtimes_busy() {
            return false;
        }
        with_entry(self.id, |entry| {
            let parked = entry.runtime.park();
            entry.lease.set_parked(parked);
            parked
        })
        .unwrap_or(false)
    }

    /// Puts a parked editor into `window` ([`GuiRuntime::unpark`]). Called on the GUI
    /// thread, where editors are made.
    pub(crate) fn unpark(&self, run_loop: &RunLoopLocal, window: GuiWindow) -> PluginResult<()> {
        if runtimes_busy() {
            return Err(PluginError::InvalidState);
        }
        with_entry(self.id, |entry| {
            let unparked = entry.runtime.unpark(run_loop, window);
            entry.lease.set_parked(unparked.is_err());
            unparked
        })
        .unwrap_or(Err(PluginError::InvalidState))
    }

    /// Whether the editor is closed: destroyed, or a parked one closed to give the GUI
    /// thread up.
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Runs `f` on this runtime: right away when called on the GUI thread (returning its
    /// result), otherwise posted there. Host GUI callbacks are synchronous ABI calls; posting
    /// means they never wait on the run loop while the runtime keeps its GUI-thread affinity.
    fn run_on_gui_thread<F>(&self, op: &'static str, f: F) -> PluginResult<()>
    where
        F: FnOnce(&mut dyn GuiRuntime, &RunLoopLocal) -> PluginResult<()> + Send + 'static,
    {
        // Posted, too, when the call comes from inside another runtime call on this thread
        // (a host resizing the editor re-entrantly from the editor's own resize request):
        // the runtime is busy until that call returns.
        if !is_gui_thread() || runtimes_busy() {
            return self.post(op, f);
        }
        let id = self.id;
        // RunLoop::call runs immediately on the GUI thread, which preserves call ordering.
        RunLoop::call(move |run_loop| {
            with_runtime(id, |runtime| f(runtime, run_loop))
                .unwrap_or(Err(PluginError::InvalidState))
                .inspect_err(|error| log::debug!("gui runtime {id}: {op} failed: {error:?}"))
        })
        .map_err(|_| PluginError::InvalidState)?
    }

    /// Posts `f` to the GUI thread; it is skipped if the runtime is gone by then.
    fn post<F>(&self, op: &'static str, f: F) -> PluginResult<()>
    where
        F: FnOnce(&mut dyn GuiRuntime, &RunLoopLocal) -> PluginResult<()> + Send + 'static,
    {
        let id = self.id;
        RunLoop::post(move |_| {
            // A posted call can come up while a runtime call is on the stack, when that
            // call runs a nested run loop (a modal dialog). It waits for the call to return.
            when_runtimes_idle(move || {
                let ran =
                    RunLoop::call(move |run_loop| with_runtime(id, |runtime| f(runtime, run_loop)));
                // `Ok(None)`: the runtime closed before its turn came.
                if let Ok(Some(Err(error))) = ran {
                    log::debug!("gui runtime {id}: {op} failed: {error:?}");
                }
            });
        })
        .map_err(|_| PluginError::InvalidState)
    }
}

/// Whether this thread's runtime table is in use: a runtime call is on the stack.
fn runtimes_busy() -> bool {
    GUI_RUNTIMES.with(|runtimes| runtimes.try_borrow_mut().is_err())
}

/// Runs `task` now, or, while a runtime call is on this thread's stack, as soon as the
/// outermost one returns ([`with_runtime`] runs what waited).
fn when_runtimes_idle(task: impl FnOnce() + 'static) {
    if runtimes_busy() {
        WAITING_FOR_IDLE.with(|waiting| waiting.borrow_mut().push_back(Box::new(task)));
    } else {
        task();
    }
}

/// Runs `f` on runtime `id` in this thread's runtime table; `None` when it isn't there or
/// has been closed. The table must be idle ([`runtimes_busy`]).
fn with_runtime<R>(id: u64, f: impl FnOnce(&mut dyn GuiRuntime) -> R) -> Option<R> {
    with_entry(id, |entry| f(entry.runtime.as_mut()))
}

/// [`with_runtime`], given the whole entry.
fn with_entry<R>(id: u64, f: impl FnOnce(&mut GuiRuntimeEntry) -> R) -> Option<R> {
    let result = GUI_RUNTIMES.with(|runtimes| {
        runtimes
            .borrow_mut()
            .get_mut(&id)
            .filter(|entry| !entry.closed.load(Ordering::Acquire))
            .map(f)
    });
    // One at a time, in the order they arrived: each may make a runtime call of its own,
    // which runs whatever is behind it.
    while let Some(task) = WAITING_FOR_IDLE.with(|waiting| waiting.borrow_mut().pop_front()) {
        task();
    }
    result
}

/// Drops runtime `id`: the editor's native objects go here.
fn remove_runtime(id: u64) {
    // Taken out before it drops: its drop may call back into the table.
    let entry = GUI_RUNTIMES.with(|runtimes| runtimes.borrow_mut().remove(&id));
    if entry.is_some() {
        drop(entry);
        log::debug!("gui runtime {id}: closed");
    }
}

/// Closes this thread's parked editors, so the GUI thread is free once they are gone.
/// Run on the GUI thread, posted by a lease refused to another thread.
fn close_parked_runtimes() {
    when_runtimes_idle(|| {
        let parked: Vec<u64> = GUI_RUNTIMES.with(|runtimes| {
            runtimes
                .borrow()
                .iter()
                .filter(|(_, entry)| entry.lease.parked)
                .map(|(id, entry)| {
                    // Closed before it drops: its controller finds it gone and makes a
                    // new editor at its next open.
                    entry.closed.store(true, Ordering::Release);
                    *id
                })
                .collect()
        });
        for id in parked {
            log::debug!("gui runtime {id}: a parked editor closes to free the GUI thread");
            remove_runtime(id);
        }
    });
}

fn insert_gui_runtime(runtime: Box<dyn GuiRuntime>, lease: GuiThreadLease) -> GuiRuntimeHandle {
    let id = NEXT_GUI_ID.fetch_add(1, Ordering::Relaxed);
    let closed = Arc::new(AtomicBool::new(false));
    GUI_RUNTIMES.with(|runtimes| {
        runtimes.borrow_mut().insert(
            id,
            GuiRuntimeEntry {
                runtime,
                closed: closed.clone(),
                lease,
            },
        );
    });
    log::debug!("gui runtime {id}: opened");
    GuiRuntimeHandle { id, closed }
}

impl GuiThreadLease {
    pub(crate) fn acquire() -> PluginResult<Self> {
        let current_thread = std::thread::current().id();
        let mut gui_thread = GUI_THREAD_STATE.lock();
        if let Some(owner_thread) = gui_thread.owner
            && owner_thread != current_thread
        {
            let only_parked = gui_thread.parked == gui_thread.ref_count;
            drop(gui_thread);
            log::warn!(
                "GUI thread lease: refused {current_thread:?}; {owner_thread:?} is the GUI thread"
            );
            // Parked editors don't keep the thread from another that asks: they close on
            // their own thread, which is then free for this one's next request.
            if only_parked && RunLoop::post(|_| close_parked_runtimes()).is_err() {
                log::warn!("GUI thread lease: could not post the parked editors' close");
            }
            return Err(PluginError::UnsupportedHostGuiThreadingModel);
        }

        if gui_thread.ref_count == 0 {
            let guard = RunLoop::init().map_err(|_| {
                log::warn!("GUI thread lease: no run loop on {current_thread:?}");
                PluginError::UnsupportedHostGuiThreadingModel
            })?;
            GUI_RUN_LOOP_GUARD.with(|stored_guard| {
                debug_assert!(stored_guard.borrow().is_none());
                *stored_guard.borrow_mut() = Some(guard);
            });
        }

        // Advance the owner only after `RunLoop::init()` succeeds.
        gui_thread.owner = Some(current_thread);
        gui_thread.ref_count += 1;
        if gui_thread.ref_count == 1 {
            log::debug!("GUI thread lease: {current_thread:?} is the GUI thread");
        }
        Ok(Self {
            owner: current_thread,
            parked: false,
        })
    }

    /// Marks the lease as a parked editor's, or an open one's again.
    fn set_parked(&mut self, parked: bool) {
        if parked == self.parked {
            return;
        }
        self.parked = parked;
        let mut gui_thread = GUI_THREAD_STATE.lock();
        if parked {
            gui_thread.parked += 1;
        } else {
            gui_thread.parked = gui_thread.parked.saturating_sub(1);
        }
    }
}

impl Drop for GuiThreadLease {
    fn drop(&mut self) {
        let parked = self.parked;
        if std::thread::current().id() == self.owner {
            release_gui_thread_lease(parked);
        } else if RunLoop::post(move |_| release_gui_thread_lease(parked)).is_err() {
            log::error!(
                "GUI thread lease: could not post its release to {:?}, the GUI thread",
                self.owner
            );
        }
    }
}

/// Gives up one lease (`parked`: a parked editor's).
fn release_gui_thread_lease(parked: bool) {
    let should_drop_guard = {
        let mut gui_thread = GUI_THREAD_STATE.lock();
        debug_assert!(gui_thread.ref_count > 0);
        gui_thread.ref_count = gui_thread.ref_count.saturating_sub(1);
        if parked {
            gui_thread.parked = gui_thread.parked.saturating_sub(1);
        }
        if gui_thread.ref_count == 0 {
            // The last runtime and the last session's hold on the thread are gone: the next
            // session may arrive on another thread.
            gui_thread.owner = None;
            log::debug!("GUI thread lease: no GUI thread now");
            true
        } else {
            false
        }
    };
    if should_drop_guard {
        GUI_RUN_LOOP_GUARD.with(|stored_guard| {
            let guard = stored_guard.borrow_mut().take();
            debug_assert!(guard.is_some());
            drop(guard);
        });
    }
}

pub(crate) fn is_gui_thread() -> bool {
    RunLoop::is_run_loop_thread()
}

/// The thread that holds the GUI thread's leases, if any.
#[cfg(test)]
pub(crate) fn gui_thread_owner() -> Option<ThreadId> {
    GUI_THREAD_STATE.lock().owner
}

/// One run loop per process: tests that start one take turns.
#[cfg(test)]
pub(crate) static RUN_LOOP_TURN: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[derive(Default)]
    struct Probe {
        resizes: AtomicUsize,
        dropped: AtomicBool,
    }

    /// A runtime that counts its calls, says when it is dropped, and can run a host's
    /// re-entrant call from inside `set_size`.
    struct ProbeRuntime {
        probe: Arc<Probe>,
        inside_set_size: Option<Box<dyn FnOnce() + Send>>,
    }

    impl GuiRuntime for ProbeRuntime {
        fn set_scale(&mut self, _scale: f64) -> PluginResult<()> {
            Ok(())
        }

        fn set_size(&mut self, _size: GuiSize) -> PluginResult<()> {
            self.probe.resizes.fetch_add(1, Ordering::Relaxed);
            if let Some(reenter) = self.inside_set_size.take() {
                reenter();
            }
            Ok(())
        }
    }

    impl Drop for ProbeRuntime {
        fn drop(&mut self) {
            self.probe.dropped.store(true, Ordering::Release);
        }
    }

    fn open(
        run_loop: &RunLoopLocal,
        probe: Arc<Probe>,
        inside_set_size: Option<Box<dyn FnOnce() + Send>>,
    ) -> GuiRuntimeHandle {
        let runtime = ProbeRuntime {
            probe,
            inside_set_size,
        };
        create_gui_runtime_handle(|_| Ok(Box::new(runtime)), run_loop).unwrap()
    }

    const SIZE: GuiSize = GuiSize {
        width: 640,
        height: 480,
    };

    #[test]
    fn destroy_on_the_gui_thread_drops_the_editor_before_it_returns() {
        let _turn = RUN_LOOP_TURN.lock();
        let guard = RunLoop::init().unwrap();
        let probe = Arc::new(Probe::default());
        let handle = open(guard.local(), probe.clone(), None);
        let late = handle.clone();

        handle.destroy();

        // The run loop has not turned: nothing was left for a later tick.
        assert!(probe.dropped.load(Ordering::Acquire));
        assert!(matches!(
            late.set_size(SIZE),
            Err(PluginError::InvalidState)
        ));
        assert_eq!(probe.resizes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn destroy_from_inside_a_runtime_call_drops_the_editor_when_that_call_returns() {
        let _turn = RUN_LOOP_TURN.lock();
        let guard = RunLoop::init().unwrap();
        let probe = Arc::new(Probe::default());
        let slot: Arc<Mutex<Option<GuiRuntimeHandle>>> = Arc::default();
        let dropped_inside = Arc::new(AtomicBool::new(true));
        let host_closes_the_editor: Box<dyn FnOnce() + Send> = {
            let (probe, slot, dropped_inside) =
                (probe.clone(), slot.clone(), dropped_inside.clone());
            Box::new(move || {
                let handle = slot.lock().take().unwrap();
                let late = handle.clone();
                handle.destroy();
                assert!(late.set_size(SIZE).is_ok(), "a re-entrant call is posted");
                // The runtime is on the stack and can't drop yet.
                dropped_inside.store(probe.dropped.load(Ordering::Acquire), Ordering::Release);
            })
        };
        let handle = open(guard.local(), probe.clone(), Some(host_closes_the_editor));
        *slot.lock() = Some(handle.clone());

        handle.set_size(SIZE).unwrap();

        assert!(!dropped_inside.load(Ordering::Acquire));
        assert!(probe.dropped.load(Ordering::Acquire));
        assert_eq!(
            probe.resizes.load(Ordering::Relaxed),
            1,
            "the call made after the close never reached the editor"
        );
    }

    #[test]
    fn destroy_from_another_thread_closes_the_editor_at_once_and_drops_it_on_the_gui_thread() {
        let _turn = RUN_LOOP_TURN.lock();
        let guard = RunLoop::init().unwrap();
        let probe = Arc::new(Probe::default());
        let handle = open(guard.local(), probe.clone(), None);
        let late = handle.clone();

        std::thread::spawn(move || {
            handle.destroy();
            RunLoop::post(|run_loop| run_loop.stop()).unwrap();
        })
        .join()
        .unwrap();

        assert!(!probe.dropped.load(Ordering::Acquire));
        assert!(matches!(
            late.set_size(SIZE),
            Err(PluginError::InvalidState)
        ));
        guard.local().run();
        assert!(probe.dropped.load(Ordering::Acquire));
        assert_eq!(probe.resizes.load(Ordering::Relaxed), 0);
    }
}
