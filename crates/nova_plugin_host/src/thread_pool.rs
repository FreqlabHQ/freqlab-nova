//! The threads a hosted CLAP plugin splits its processing across (`clap.thread-pool`).
//!
//! One pool per process, shared by every plugin in it: out of process that is the helper's
//! one plugin. It starts when the first plugin that offers tasks is activated (on the main
//! thread, so the audio thread never spawns), with a worker per core but one, up to
//! [`MAX_WORKERS`]. Workers are audio threads: real-time scheduled, joined to the audio
//! workgroup when the application gives one ([`set_thread_pool_workgroup`]).
//!
//! A request ([`run`]) publishes the job in one word (a generation and the tasks left to
//! claim), wakes a sleeping worker (which wakes the next while tasks are left, up to one
//! per task but the caller's), and claims tasks itself alongside them; it returns when the
//! last one has finished. Nothing allocates or locks:
//! claims are compare-and-swaps, and waits spin briefly, then sleep on a futex-style word.
//!
//! - **One request at a time.** Another audio thread asking while a request runs (two
//!   plugins processed in parallel) runs its tasks itself, as does a task that asks for
//!   more. A task's task asking again is refused, so a plugin that asks from every task
//!   can't recurse without end.
//! - **Stalls.** A request returns only once every task has, as CLAP requires. A task that
//!   never returns holds its `process` call, which the host reports as stalled (out of
//!   process, the helper is stopped); later requests run serially meanwhile.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use clap_sys::ext::thread_pool::clap_plugin_thread_pool;
use clap_sys::plugin::clap_plugin;
use nova_ipc::Signal;
use nova_plugin_api::AudioWorkgroup;

use crate::host::IN_AUDIO;

/// The plugin's `clap_plugin_thread_pool.exec`.
pub(crate) type Exec = unsafe extern "C" fn(*const clap_plugin, u32);

/// The most workers the pool starts, whatever the core count.
const MAX_WORKERS: usize = 15;
/// How long a worker keeps looking for tasks after its last, before it sleeps: plugins
/// often ask several times per block.
const WORKER_SPIN: Duration = Duration::from_micros(50);
/// How long a request spins for its last tasks before it sleeps until they finish.
const OWNER_SPIN: Duration = Duration::from_micros(200);
/// How long a sleeping worker waits before it looks at the workgroup again.
const IDLE_WAIT: Duration = Duration::from_millis(100);
/// Tasks run this many requests deep at most: a task's own request runs serially, and
/// one inside that is refused.
const NESTING: u8 = 2;

thread_local! {
    /// How deep in thread-pool requests this thread is (a worker is always one deep).
    static DEPTH: Cell<u8> = const { Cell::new(0) };
}

static POOL: OnceLock<Option<Pool>> = OnceLock::new();
static START: Once = Once::new();
/// The workgroup the workers join, and its generation (bumped on each change).
static WORKGROUP: Mutex<Option<AudioWorkgroup>> = Mutex::new(None);
static WORKGROUP_GENERATION: AtomicU32 = AtomicU32::new(0);

/// Runs tasks `0..tasks` of the plugin's `exec`, across the pool and the calling thread,
/// and returns once all have. False only for a request nested too deep (the plugin then
/// runs the tasks itself, as CLAP says). Audio thread, inside the plugin's `process`.
pub(crate) fn run(plugin: *const clap_plugin, exec: Exec, tasks: u32) -> bool {
    let depth = DEPTH.with(Cell::get);
    if depth >= NESTING {
        return false;
    }
    let _depth = Depth::enter(depth + 1);
    let job = Job {
        plugin,
        exec,
        tasks,
    };
    match POOL.get().and_then(Option::as_ref) {
        Some(pool) if depth == 0 && tasks > 1 && pool.own() => pool.run(&job),
        _ => (0..tasks).for_each(|task| job.run(task)),
    }
    true
}

/// Starts the pool if it hasn't started and the plugin offers tasks (`pool`): `period` is
/// the block length in seconds the workers' real-time scheduling is set up for. Main thread.
pub(crate) fn start_for(pool: Option<&clap_plugin_thread_pool>, period: f64) {
    if pool.and_then(|pool| pool.exec).is_none() {
        return;
    }
    let period = Duration::try_from_secs_f64(period).unwrap_or(Duration::from_millis(10));
    START.call_once(|| {
        let Some(pool) = POOL.get_or_init(Pool::new).as_ref() else {
            return;
        };
        nova_ipc::prepare();
        for index in 0..pool.workers.len() {
            let spawned = std::thread::Builder::new()
                .name(format!("nova-clap-pool-{index}"))
                .spawn(move || pool.serve(index, period));
            if let Err(error) = spawned {
                log::warn!(
                    target: "nova_plugin_host::thread_pool",
                    "the thread pool has {index} workers: no more could start ({error})"
                );
                break;
            }
            pool.live.store(index + 1, Ordering::Release);
        }
    });
}

/// How many workers the pool has running (none before a plugin that offers tasks is
/// activated, or on a single core).
pub fn thread_pool_workers() -> usize {
    POOL.get()
        .and_then(Option::as_ref)
        .map_or(0, |pool| pool.live.load(Ordering::Acquire))
}

/// The audio workgroup the thread pool's workers join (macOS 11 and later), so the system
/// schedules them with the thread that processes and its deadline: the audio device's, or
/// the plugin host's when this host is a plugin itself. `None` leaves them on real-time
/// scheduling alone. Workers move to a new one within one idle wait. Cheap when unchanged;
/// the lock it takes is held only to swap a reference.
pub fn set_thread_pool_workgroup(workgroup: Option<AudioWorkgroup>) {
    let raw = |group: &Option<AudioWorkgroup>| group.as_ref().map(AudioWorkgroup::as_raw);
    let mut slot = WORKGROUP
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if raw(&slot) == raw(&workgroup) {
        return;
    }
    let old = std::mem::replace(&mut *slot, workgroup);
    WORKGROUP_GENERATION.fetch_add(1, Ordering::Release);
    drop(slot);
    drop(old);
}

/// One request: what each task calls.
struct Job {
    plugin: *const clap_plugin,
    exec: Exec,
    tasks: u32,
}

impl Job {
    fn run(&self, task: u32) {
        // SAFETY: inside the plugin's process call (the request waits for its tasks), as
        // CLAP requires of exec; `task` is below the count the plugin asked for.
        unsafe { (self.exec)(self.plugin, task) };
    }
}

/// Sets this thread's request depth while it lives.
struct Depth(u8);

impl Depth {
    fn enter(depth: u8) -> Self {
        Self(DEPTH.with(|cell| cell.replace(depth)))
    }
}

impl Drop for Depth {
    fn drop(&mut self) {
        let previous = self.0;
        DEPTH.with(|cell| cell.set(previous));
    }
}

struct Worker {
    /// Bumped to wake it: the word it sleeps on.
    wake: AtomicU32,
    sleeping: AtomicBool,
    signal: Signal,
}

struct Pool {
    /// Held by the request running, if any.
    owned: AtomicBool,
    /// The running request's generation (high half) and the tasks left to claim (low
    /// half). A claim is a compare-and-swap on it, so a worker that read an older request's
    /// word claims nothing.
    claim: AtomicU64,
    /// The running request, on its caller's stack: read only after a claim succeeds, while
    /// the caller waits for that task.
    job: AtomicPtr<Job>,
    /// Tasks claimed or not that haven't finished: the word the caller sleeps on.
    pending: AtomicU32,
    owner_sleeping: AtomicBool,
    owner_signal: Signal,
    generation: AtomicU32,
    workers: Box<[Worker]>,
    /// Workers started.
    live: AtomicUsize,
}

// SAFETY: `job` points at a request's `Job` only while its caller waits for it; every other
// field is atomic or a signal, which any thread may use.
unsafe impl Sync for Pool {}
// SAFETY: as above.
unsafe impl Send for Pool {}

impl Pool {
    /// A pool with a worker per core but one; `None` on one core, or when the system has
    /// no signals to give.
    fn new() -> Option<Self> {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let count = cores.saturating_sub(1).min(MAX_WORKERS);
        if count == 0 {
            return None;
        }
        let signal = || {
            Signal::new()
                .inspect_err(|error| {
                    log::warn!(
                        target: "nova_plugin_host::thread_pool",
                        "no thread pool: {error}"
                    );
                })
                .ok()
        };
        let workers = (0..count)
            .map(|_| {
                Some(Worker {
                    wake: AtomicU32::new(0),
                    sleeping: AtomicBool::new(false),
                    signal: signal()?,
                })
            })
            .collect::<Option<Box<[Worker]>>>()?;
        Some(Self {
            owned: AtomicBool::new(false),
            claim: AtomicU64::new(0),
            job: AtomicPtr::new(std::ptr::null_mut()),
            pending: AtomicU32::new(0),
            owner_sleeping: AtomicBool::new(false),
            owner_signal: signal()?,
            generation: AtomicU32::new(0),
            workers,
            live: AtomicUsize::new(0),
        })
    }

    fn own(&self) -> bool {
        self.owned
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    /// Runs `job` across the workers and this thread, which owns the pool until it returns.
    fn run(&self, job: &Job) {
        self.job
            .store(job as *const Job as *mut Job, Ordering::Relaxed);
        self.pending.store(job.tasks, Ordering::Relaxed);
        let generation = self
            .generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        // Publishes the job and the count with it (SeqCst against a worker going to sleep).
        self.claim.store(
            (u64::from(generation) << 32) | u64::from(job.tasks),
            Ordering::SeqCst,
        );
        self.wake_next(0, job.tasks - 1);
        self.work(None);
        self.wait_for_tasks();
        self.job.store(std::ptr::null_mut(), Ordering::Relaxed);
        self.owned.store(false, Ordering::Release);
    }

    /// Wakes the first sleeping worker from `from` on, of the first `wanted`. Each worker
    /// that finds tasks left wakes the next, so a request pays for one wake at most.
    fn wake_next(&self, from: usize, wanted: u32) {
        let live = self.live.load(Ordering::Acquire).min(wanted as usize);
        let sleeper = self.workers[from.min(live)..live]
            .iter()
            .find(|worker| worker.sleeping.load(Ordering::SeqCst));
        if let Some(worker) = sleeper {
            worker.wake.fetch_add(1, Ordering::Release);
            worker.signal.wake(&worker.wake);
        }
    }

    /// Runs tasks while there are any to claim; a worker (`me`) that finds more left than
    /// it takes wakes another.
    fn work(&self, me: Option<usize>) -> bool {
        let mut ran = false;
        while let Some((job, task, left)) = self.claim() {
            if let Some(me) = me
                && !ran
                && left > 0
            {
                self.wake_next(me + 1, job.tasks - 1);
            }
            job.run(task);
            self.finish();
            ran = true;
        }
        ran
    }

    /// Claims the running request's next task: its job, its index and how many are left
    /// to claim after it.
    fn claim(&self) -> Option<(&Job, u32, u32)> {
        let mut word = self.claim.load(Ordering::Acquire);
        loop {
            let left = word as u32;
            if left == 0 {
                return None;
            }
            match self.claim.compare_exchange_weak(
                word,
                word - 1,
                Ordering::Acquire,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    // SAFETY: the task just claimed hasn't finished, so its request's caller
                    // is still waiting and its `Job` alive; the claim's acquire made the
                    // pointer stored before the word visible.
                    let job = unsafe { &*self.job.load(Ordering::Relaxed) };
                    return Some((job, job.tasks - left, left - 1));
                }
                Err(seen) => word = seen,
            }
        }
    }

    fn has_tasks(&self) -> bool {
        self.claim.load(Ordering::SeqCst) as u32 != 0
    }

    /// A task finished: the last one wakes the caller if it sleeps.
    fn finish(&self) {
        if self.pending.fetch_sub(1, Ordering::SeqCst) == 1
            && self.owner_sleeping.load(Ordering::SeqCst)
        {
            self.owner_signal.wake(&self.pending);
        }
    }

    /// The caller: waits for the tasks workers claimed, spinning first.
    fn wait_for_tasks(&self) {
        spin_until(OWNER_SPIN, || self.pending.load(Ordering::Acquire) == 0);
        loop {
            let left = self.pending.load(Ordering::Acquire);
            if left == 0 {
                return;
            }
            self.owner_sleeping.store(true, Ordering::SeqCst);
            if self.pending.load(Ordering::SeqCst) != 0 {
                self.owner_signal
                    .wait(&self.pending, left, Duration::from_millis(1));
            }
            self.owner_sleeping.store(false, Ordering::Relaxed);
        }
    }

    /// A worker's life: joined to the current workgroup, it runs tasks until the
    /// workgroup changes, then joins the new one.
    fn serve(&self, index: usize, period: Duration) {
        crate::realtime::promote(period, "thread pool");
        // Plugins call the host from tasks as from process.
        IN_AUDIO.with(|flag| flag.set(true));
        DEPTH.with(|depth| depth.set(1));
        loop {
            let generation = WORKGROUP_GENERATION.load(Ordering::Acquire);
            let group = WORKGROUP
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone();
            let _membership = group.as_ref().and_then(AudioWorkgroup::join);
            while WORKGROUP_GENERATION.load(Ordering::Acquire) == generation {
                self.serve_once(index);
            }
        }
    }

    /// Runs what tasks there are, looks for more for a moment, then sleeps until woken
    /// (or for an idle wait).
    fn serve_once(&self, index: usize) {
        if self.work(Some(index)) || spin_until(WORKER_SPIN, || self.has_tasks()) {
            return;
        }
        let worker = &self.workers[index];
        let seen = worker.wake.load(Ordering::Acquire);
        worker.sleeping.store(true, Ordering::SeqCst);
        if !self.has_tasks() {
            worker.signal.wait(&worker.wake, seen, IDLE_WAIT);
        }
        worker.sleeping.store(false, Ordering::Relaxed);
    }
}

/// Spins until `done` or for `limit`, whichever comes first; true when `done`.
fn spin_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    loop {
        for _ in 0..64 {
            if done() {
                return true;
            }
            std::hint::spin_loop();
        }
        if started.elapsed() >= limit {
            return done();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Mutex as StdMutex;

    use super::*;

    static RAN: [AtomicU32; 64] = [const { AtomicU32::new(0) }; 64];
    static THREADS: StdMutex<Option<HashSet<std::thread::ThreadId>>> = StdMutex::new(None);
    static NESTED: AtomicU32 = AtomicU32::new(0);
    static REFUSED: AtomicU32 = AtomicU32::new(0);
    static POOL_EXTENSION: clap_plugin_thread_pool = clap_plugin_thread_pool { exec: Some(count) };
    /// Tests share the process's one pool and the counters above.
    static SERIAL: StdMutex<()> = StdMutex::new(());

    unsafe extern "C" fn count(_: *const clap_plugin, task: u32) {
        RAN[task as usize].fetch_add(1, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_micros(200);
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
        if let Ok(mut threads) = THREADS.lock() {
            threads
                .get_or_insert_with(HashSet::new)
                .insert(std::thread::current().id());
        }
    }

    unsafe extern "C" fn nest(_: *const clap_plugin, _task: u32) {
        NESTED.fetch_add(1, Ordering::Relaxed);
        if !run(std::ptr::null(), nest, 2) {
            REFUSED.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn every_task_runs_once_across_several_threads() {
        let _serial = SERIAL.lock().unwrap_or_else(|poison| poison.into_inner());
        start_for(Some(&POOL_EXTENSION), 0.001);
        RAN.iter().for_each(|task| task.store(0, Ordering::Relaxed));
        for round in 1..=50 {
            assert!(run(std::ptr::null(), count, 64));
            for task in &RAN {
                assert_eq!(task.load(Ordering::Relaxed), round);
            }
        }
        let threads = THREADS.lock().unwrap().take().unwrap().len();
        if thread_pool_workers() > 0 {
            assert!(threads > 1, "{threads} thread(s)");
        }
    }

    #[test]
    fn a_tasks_own_request_runs_serially_and_one_inside_that_is_refused() {
        let _serial = SERIAL.lock().unwrap_or_else(|poison| poison.into_inner());
        start_for(Some(&POOL_EXTENSION), 0.001);
        NESTED.store(0, Ordering::Relaxed);
        REFUSED.store(0, Ordering::Relaxed);
        assert!(run(std::ptr::null(), nest, 4));
        // Four tasks, two each inside those, whose own requests are refused.
        assert_eq!(NESTED.load(Ordering::Relaxed), 4 + 8);
        assert_eq!(REFUSED.load(Ordering::Relaxed), 8);
    }

    #[test]
    fn a_request_while_another_runs_runs_on_its_own_thread() {
        let _serial = SERIAL.lock().unwrap_or_else(|poison| poison.into_inner());
        start_for(Some(&POOL_EXTENSION), 0.001);
        let Some(pool) = POOL.get().and_then(Option::as_ref) else {
            return;
        };
        assert!(pool.own());
        RAN[0].store(0, Ordering::Relaxed);
        RAN[1].store(0, Ordering::Relaxed);
        assert!(run(std::ptr::null(), count, 2));
        pool.owned.store(false, Ordering::Release);
        assert_eq!(RAN[0].load(Ordering::Relaxed), 1);
        assert_eq!(RAN[1].load(Ordering::Relaxed), 1);
    }
}
