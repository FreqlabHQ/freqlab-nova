//! The hand-off that brings prepared [`Data`] to the audio thread without locking,
//! allocating or freeing there, and the background worker that prepares it and runs the
//! DSP's tasks.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::{Condvar, Mutex};

use super::{Data, DataMap, Prepared};

/// The latest prepared [`Data`] on its way to the audio thread, and the value it replaced
/// on its way back to be freed off the audio thread (a [`nova_sync::Handoff`]).
pub(crate) struct Handoff(nova_sync::Handoff<Prepared>);

impl Handoff {
    pub(crate) fn new() -> Self {
        Self(nova_sync::Handoff::new())
    }

    /// `[main-thread or background-thread]` Replaces the pending value (freeing one the
    /// audio thread never took) and frees anything the audio thread returned.
    pub(crate) fn publish(&self, value: Data) {
        self.0.publish(value.0);
    }

    /// `[main-thread or background-thread]` Frees the value the audio thread handed back.
    pub(crate) fn collect(&self) {
        self.0.collect();
    }

    /// `[main-thread]` Drops a value published but never taken.
    pub(crate) fn clear_pending(&self) {
        self.0.clear_pending();
    }

    /// Whether a value is still on its way to the audio thread or back (a snapshot).
    pub(crate) fn in_flight(&self) -> bool {
        self.0.in_flight()
    }

    /// `[audio-thread]` Never allocates or frees.
    pub(crate) fn take(&self) -> Option<Data> {
        self.0.take().map(Data)
    }

    /// `[audio-thread]` Returns `value` to the caller when the return slot is still full.
    pub(crate) fn retire(&self, value: Data) -> Option<Data> {
        self.0.retire(value.0).err().map(Data)
    }
}

/// A bounded, lock-free FIFO of [`Data`]: task results on their way to the audio thread
/// (every one arrives, in order), and values the audio thread hands back to be freed.
/// `try_push` and `pop` never allocate or free; `clear` frees, so never on the audio thread.
pub(crate) type DataQueue = nova_sync::SpscRing<Data>;

/// How long the worker sleeps between checks while it has to poll: for tasks the DSP
/// queues (once it has queued one), MIDI-CI, main-thread callbacks, and data the audio
/// thread hands back. The audio thread never wakes a thread (that would be a system
/// call), so tasks wait at most this long. With nothing to poll for, the worker sleeps
/// until the main thread wakes it.
const WORKER_POLL: Duration = Duration::from_millis(50);
/// How long dropping a plugin waits for its worker to finish (a long `prepare_data`).
const WORKER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct WorkerQueue {
    /// The latest data to prepare, with the sample rate; older requests are dropped.
    data: Option<(DataMap, f64)>,
    /// [`Worker::wake`] was called: run a pass even without data.
    woken: bool,
    stop: bool,
    started: bool,
    /// The thread has returned (or never ran).
    finished: bool,
}

/// One background thread per plugin instance, started when first needed (a data change
/// to prepare, a queued task, MIDI-CI or a main-thread side): runs `Dsp::prepare_data`
/// off the main thread and `Dsp::run_task` for tasks the DSP queues. A plugin that needs
/// none of these never starts it, and a worker whose pass ends in [`WorkerNext::Idle`]
/// with no tasks in use sleeps until it is woken. A graph node has no main thread to wake
/// its worker, so that one polls from the start.
///
/// A panic in plugin code (`prepare_data`, `run_task`) is caught and logged: that job is
/// lost and the thread carries on, so later data and tasks are still served.
///
/// One thread per instance rather than one per process: a long `prepare_data` (loading a
/// sample library) in one instance must not hold up another's tasks.
pub(crate) struct Worker {
    /// Where its thread is counted while it runs.
    threads: &'static LiveThreads,
    queue: Mutex<WorkerQueue>,
    wake: Condvar,
    done: Condvar,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// Set by the audio thread when the DSP queues its first task (a plain store), and
    /// on the main thread for MIDI-CI and main-thread sides: poll from then on.
    tasks_used: AtomicBool,
}

/// What the worker does after a wake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerNext {
    /// Stop the thread (the plugin is gone).
    Stop,
    /// Check again after [`WORKER_POLL`] (something is still in flight).
    Poll,
    /// Sleep until woken, unless tasks are in use.
    Idle,
}

/// The threads this library has running, across every plugin instance: workers, and the
/// debug-only watchers. The library's `clap_entry.deinit` waits for the count to reach
/// zero, so the host can't unload code a thread is still running (a `prepare_data` that
/// outlived its plugin).
pub(crate) struct LiveThreads {
    state: Mutex<Live>,
    changed: Condvar,
}

struct Live {
    count: usize,
    /// The library is about to be unloaded: threads that only wait should return.
    unloading: bool,
}

/// One counted thread; dropping it (when the thread returns, however it returns, or
/// when it never started) uncounts it.
pub(crate) struct LiveThread(&'static LiveThreads);

/// The count `deinit` waits for.
pub(crate) static LIVE_THREADS: LiveThreads = LiveThreads::new();

impl LiveThreads {
    pub(crate) const fn new() -> Self {
        Self {
            state: Mutex::new(Live {
                count: 0,
                unloading: false,
            }),
            changed: Condvar::new(),
        }
    }

    /// Counts a thread that is about to be spawned: take the guard before spawning and
    /// move it into the thread, so a wait can't miss a thread that is starting.
    pub(crate) fn enter(&'static self) -> LiveThread {
        self.state.lock().count += 1;
        LiveThread(self)
    }

    /// `[main-thread]` Tells waiting threads to return and waits (up to `timeout`) until
    /// none is running. Returns false if some still are.
    pub(crate) fn wait(&self, timeout: Duration) -> bool {
        let mut live = self.state.lock();
        live.unloading = true;
        self.changed.notify_all();
        self.changed
            .wait_while_for(&mut live, |live| live.count > 0, timeout);
        live.unloading = false;
        live.count == 0
    }

    /// Whether the library is about to be unloaded: a counted thread should return now.
    pub(crate) fn is_unloading(&self) -> bool {
        self.state.lock().unloading
    }

    /// Sleeps for `duration`, or until the library is about to be unloaded. Returns true
    /// in that case: the calling thread should return now.
    #[cfg(debug_assertions)]
    pub(crate) fn pause(&self, duration: Duration) -> bool {
        let mut live = self.state.lock();
        self.changed
            .wait_while_for(&mut live, |live| !live.unloading, duration);
        live.unloading
    }
}

impl Drop for LiveThread {
    fn drop(&mut self) {
        let mut live = self.0.state.lock();
        live.count = live.count.saturating_sub(1);
        drop(live);
        self.0.changed.notify_all();
    }
}

/// Marks the worker finished when its thread returns.
struct Finished {
    worker: Arc<Worker>,
    _live: LiveThread,
}

impl Drop for Finished {
    fn drop(&mut self) {
        self.worker.queue.lock().finished = true;
        self.worker.done.notify_all();
    }
}

impl Default for Worker {
    fn default() -> Self {
        Self::counted_in(&LIVE_THREADS)
    }
}

impl Worker {
    /// A worker whose thread is counted in `threads`.
    fn counted_in(threads: &'static LiveThreads) -> Self {
        Self {
            threads,
            queue: Mutex::default(),
            wake: Condvar::new(),
            done: Condvar::new(),
            thread: Mutex::new(None),
            tasks_used: AtomicBool::new(false),
        }
    }

    /// `[main-thread]` Asks for `data` to be prepared; replaces an older request.
    pub(crate) fn request(&self, data: DataMap, sample_rate: f64) {
        self.queue.lock().data = Some((data, sample_rate));
        self.wake.notify_one();
    }

    /// Whether data waits to be prepared (a request the thread hasn't taken yet).
    pub(crate) fn has_request(&self) -> bool {
        self.queue.lock().data.is_some()
    }

    /// `[audio-thread]` The DSP queued a task: poll for tasks from now on. Returns true
    /// the first time, when the worker may not be running yet (the caller asks for a
    /// main-thread callback, which starts it). Atomic loads only after that.
    pub(crate) fn note_task(&self) -> bool {
        !self.tasks_used.load(Ordering::Relaxed) && !self.tasks_used.swap(true, Ordering::Relaxed)
    }

    /// Whether anything has needed polling ([`Worker::note_task`]).
    pub(crate) fn tasks_used(&self) -> bool {
        self.tasks_used.load(Ordering::Relaxed)
    }

    /// `[main-thread]` Wakes the thread now (after [`Worker::note_task`] on another
    /// thread, which can't wake it itself).
    pub(crate) fn wake(&self) {
        self.queue.lock().woken = true;
        self.wake.notify_one();
    }

    /// `[main-thread]` Starts the thread once. `run` is called for each wake with the
    /// pending data request (if any) and says what comes next. A pass that panics counts
    /// as [`WorkerNext::Poll`].
    pub(crate) fn start(
        self: &Arc<Self>,
        name: &str,
        mut run: impl FnMut(Option<(DataMap, f64)>) -> WorkerNext + Send + 'static,
    ) {
        {
            let mut queue = self.queue.lock();
            if queue.started || queue.stop {
                return;
            }
            queue.started = true;
            queue.finished = false;
        }
        let finished = Finished {
            worker: self.clone(),
            _live: self.threads.enter(),
        };
        let plugin = name.to_owned();
        let spawned = std::thread::Builder::new()
            .name(format!("{name} worker"))
            .spawn(move || {
                let worker = &finished.worker;
                // The first pass runs at once: whatever started the thread is waiting.
                let mut pause = None;
                loop {
                    let job = {
                        let mut queue = worker.queue.lock();
                        let idle = |queue: &mut WorkerQueue| {
                            queue.data.is_none() && !queue.stop && !queue.woken
                        };
                        match pause {
                            None => {}
                            Some(WorkerNext::Idle) if !worker.tasks_used() => {
                                worker.wake.wait_while(&mut queue, idle);
                            }
                            Some(_) => {
                                worker.wake.wait_while_for(&mut queue, idle, WORKER_POLL);
                            }
                        }
                        if queue.stop {
                            return;
                        }
                        queue.woken = false;
                        queue.data.take()
                    };
                    // `run` holds queues and atomics only, which a pass cut short by a
                    // panic leaves usable.
                    let pass = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(job)));
                    let next = pass.unwrap_or_else(|_| {
                        log::error!(
                            "{plugin}: the plugin panicked on its background worker; that job is lost"
                        );
                        WorkerNext::Poll
                    });
                    if next == WorkerNext::Stop {
                        return;
                    }
                    pause = Some(next);
                }
            });
        match spawned {
            Ok(handle) => *self.thread.lock() = Some(handle),
            Err(error) => {
                // The closure, dropped unrun, marked the worker finished. Let a later
                // activation try again rather than queueing to nobody.
                self.queue.lock().started = false;
                log::warn!("{name}: could not start the background worker: {error}");
            }
        }
    }

    /// Stops the thread and waits (up to [`WORKER_JOIN_TIMEOUT`]) for it to finish, so no
    /// plugin code is still running when the host unloads the library. Doesn't wait when
    /// called on the worker itself (it dropped the last reference to the plugin).
    pub(crate) fn stop(&self) {
        let mut queue = self.queue.lock();
        queue.stop = true;
        self.wake.notify_one();
        let Some(handle) = self.thread.lock().take() else {
            return;
        };
        if handle.thread().id() == std::thread::current().id() {
            return;
        }
        let timeout =
            self.done
                .wait_while_for(&mut queue, |queue| !queue.finished, WORKER_JOIN_TIMEOUT);
        drop(queue);
        if timeout.timed_out() {
            log::warn!(
                "plugin worker still busy after {} s; it finishes on its own, and the library waits for it before unloading",
                WORKER_JOIN_TIMEOUT.as_secs()
            );
        } else {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_flow_to_the_audio_side_and_back() {
        let handoff = Handoff::new();
        assert!(handoff.take().is_none());
        handoff.publish(Data::new(1_u32));
        // A newer value replaces one the audio thread hasn't taken.
        handoff.publish(Data::new(2_u32));
        let value = handoff.take().expect("published");
        assert_eq!(value.get::<u32>(), Some(&2));
        assert_eq!(value.get::<i64>(), None);
        assert!(handoff.take().is_none());
        // Retire, then the return slot is full until the main thread collects.
        assert!(handoff.retire(value).is_none());
        let kept = handoff
            .retire(Data::new(3_u32))
            .expect("slot full: caller keeps it");
        handoff.collect();
        assert!(handoff.retire(kept).is_none());
        handoff.collect();
    }

    #[test]
    fn a_data_queue_keeps_every_value_in_order_and_frees_leftovers() {
        let queue = DataQueue::new(2);
        assert!(queue.try_push(Data::new(1_u32)).is_ok());
        assert!(queue.try_push(Data::new(2_u32)).is_ok());
        let refused = queue.try_push(Data::new(3_u32)).expect_err("full");
        assert_eq!(refused.get::<u32>(), Some(&3));
        let taken = nova_alloc_check::assert_no_alloc(|| [queue.pop(), queue.pop(), queue.pop()]);
        let values: Vec<_> = taken
            .iter()
            .map(|value| value.as_ref().and_then(|value| value.get::<u32>().copied()))
            .collect();
        assert_eq!(values, [Some(1), Some(2), None]);
        // Values still queued are freed with the queue (Miri / leak checkers see this).
        assert!(queue.try_push(Data::new(String::from("left over"))).is_ok());
    }

    /// A count of its own, so no other test's worker moves it.
    fn threads() -> &'static LiveThreads {
        Box::leak(Box::new(LiveThreads::new()))
    }

    /// Waits for `condition`, long enough for a loaded machine.
    fn eventually(what: &str, condition: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !condition() {
            assert!(
                std::time::Instant::now() < deadline,
                "never happened: {what}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn an_idle_worker_sleeps_until_woken_and_polls_while_tasks_are_used() {
        use std::sync::atomic::AtomicU32;
        let worker = Arc::new(Worker::counted_in(threads()));
        let runs = Arc::new(AtomicU32::new(0));
        let counter = runs.clone();
        worker.start("test", move |_| {
            counter.fetch_add(1, Ordering::AcqRel);
            WorkerNext::Idle
        });
        let runs = || runs.load(Ordering::Acquire);
        eventually("the pass at start", || runs() == 1);
        std::thread::sleep(WORKER_POLL * 4);
        assert_eq!(runs(), 1, "then asleep");
        worker.request(DataMap::default(), 48_000.0);
        eventually("a request wakes it", || runs() == 2);
        // The first task: the audio thread notes it (true once), the main thread wakes it.
        assert!(worker.note_task());
        assert!(!worker.note_task());
        worker.wake();
        eventually("it polls once tasks are in use", || runs() >= 5);
        worker.stop();
    }

    #[test]
    fn stopping_the_worker_waits_for_a_running_job() {
        let threads = threads();
        let worker = Arc::new(Worker::counted_in(threads));
        let (started, running) = std::sync::mpsc::channel();
        let finished_job = Arc::new(AtomicBool::new(false));
        let flag = finished_job.clone();
        worker.start("test", move |job| {
            if job.is_some() {
                started.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(200));
                flag.store(true, Ordering::Release);
            }
            WorkerNext::Idle
        });
        worker.request(DataMap::default(), 48_000.0);
        running.recv_timeout(Duration::from_secs(20)).unwrap();
        // The library's deinit would wait: a worker is running a job.
        assert!(!threads.wait(Duration::from_millis(10)));
        worker.stop();
        // When stop returns no plugin code is still running on the worker.
        assert!(finished_job.load(Ordering::Acquire));
        assert!(threads.wait(Duration::from_secs(20)));
    }

    #[test]
    fn a_worker_whose_job_panicked_runs_the_next_one() {
        let threads = threads();
        let worker = Arc::new(Worker::counted_in(threads));
        let (done, results) = std::sync::mpsc::channel();
        worker.start("test", move |job| {
            if let Some((_, sample_rate)) = job {
                assert!(sample_rate != 48_000.0, "plugin code panics on this job");
                done.send((sample_rate, std::thread::current().id()))
                    .unwrap();
            }
            WorkerNext::Idle
        });
        // Nothing starts it again in between: tasks, unlike data changes, never do.
        worker.request(DataMap::default(), 48_000.0);
        eventually("the panicking job is taken", || {
            worker.queue.lock().data.is_none()
        });
        worker.request(DataMap::default(), 44_100.0);
        let (sample_rate, thread) = results.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(sample_rate, 44_100.0);
        let handle = worker.thread.lock();
        assert_eq!(
            handle.as_ref().map(|handle| handle.thread().id()),
            Some(thread)
        );
        drop(handle);
        worker.stop();
        assert!(threads.wait(Duration::from_secs(20)));
    }

    #[test]
    fn a_pausing_thread_returns_when_the_library_is_about_to_unload() {
        let threads = threads();
        let live = threads.enter();
        let thread = std::thread::spawn(move || {
            let _live = live;
            threads.pause(Duration::from_secs(3600))
        });
        assert!(threads.wait(Duration::from_secs(20)));
        assert!(
            thread.join().unwrap(),
            "told to return, long before its hour"
        );
        // Nothing is unloading afterwards: a pause runs its time.
        assert!(!threads.pause(Duration::from_millis(1)));
    }
}
