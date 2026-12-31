//! Threads a plugin starts itself (a licence check, a file load, a render), and keeping
//! the plugin's library loaded while they run.
//!
//! A host may unload the library as soon as its last plugin instance is gone (a host
//! scanning plugins does, on Windows especially). Code still running on one of the
//! plugin's threads would then crash the host. Nova's own threads are counted, and the
//! library waits for them before it's unloaded; [`spawn`] counts the plugin's too.
//! [`keep_loaded`] is for a thread that may outlast that wait.

use crate::data::{LIVE_THREADS, LiveThreads};

/// How long the library waits for counted threads before the host unloads it.
pub const UNLOAD_WAIT: std::time::Duration = crate::entry::DEINIT_WORKER_TIMEOUT;

/// Starts a thread named `name` running `work`, which the library waits for, as it does
/// for Nova's own workers, before the host unloads it: up to [`UNLOAD_WAIT`] after the
/// last plugin closed. A thread that may take longer checks [`unloading`] and returns, or
/// calls [`keep_loaded`] first.
///
/// # Errors
///
/// When the system can't start the thread.
pub fn spawn<T: Send + 'static>(
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<T>> {
    spawn_counted(&LIVE_THREADS, name, work)
}

fn spawn_counted<T: Send + 'static>(
    threads: &'static LiveThreads,
    name: &str,
    work: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<T>> {
    // Counted before it starts, so an unload can't miss a thread that is starting.
    let live = threads.enter();
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _live = live;
            work()
        })
}

/// Whether the host is about to unload the library: a thread from [`spawn`] should return
/// now.
pub fn unloading() -> bool {
    LIVE_THREADS.is_unloading()
}

/// Long work on a thread of its own (an analysis, a render, a download) that reports its
/// progress and can be cancelled: the plugin's main-thread side starts one from
/// [`MainThread::call`](crate::MainThread::call), reads [`progress`](Self::progress) in
/// [`MainThread::idle`](crate::MainThread::idle) and [`emit`](crate::MainContext::emit)s
/// it to the editor, and takes the result when [`is_finished`](Self::is_finished). Started
/// with [`spawn`], so the library waits for it before an unload. Dropping it cancels it.
#[derive(Debug)]
pub struct Job<T> {
    control: JobControl,
    thread: Option<std::thread::JoinHandle<T>>,
}

/// What the work of a [`Job`] reports to, and asks whether to stop.
#[derive(Debug, Clone)]
pub struct JobControl(std::sync::Arc<JobState>);

#[derive(Debug, Default)]
struct JobState {
    /// The progress, 0 to 1, as `f32` bits.
    progress: std::sync::atomic::AtomicU32,
    cancelled: std::sync::atomic::AtomicBool,
}

impl JobControl {
    /// Reports how far the work is, 0 to 1 (clamped).
    pub fn set_progress(&self, progress: f32) {
        let progress = if progress.is_nan() {
            0.0
        } else {
            progress.clamp(0.0, 1.0)
        };
        self.0
            .progress
            .store(progress.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether the work should stop now: the job was cancelled, or the library is about to
    /// be unloaded. Ask often, and return when it's true.
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(std::sync::atomic::Ordering::Relaxed) || unloading()
    }
}

impl<T: Send + 'static> Job<T> {
    /// Starts `work` on a thread named `name`.
    ///
    /// # Errors
    ///
    /// When the system can't start the thread.
    pub fn start(
        name: &str,
        work: impl FnOnce(&JobControl) -> T + Send + 'static,
    ) -> std::io::Result<Self> {
        let control = JobControl(std::sync::Arc::default());
        let worker = control.clone();
        let thread = spawn(name, move || work(&worker))?;
        Ok(Self {
            control,
            thread: Some(thread),
        })
    }

    /// The progress the work last reported, 0 to 1.
    pub fn progress(&self) -> f32 {
        f32::from_bits(
            self.control
                .0
                .progress
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Asks the work to stop ([`JobControl::is_cancelled`]); it stops when it next asks.
    pub fn cancel(&self) {
        self.control
            .0
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether the work has returned (or panicked): [`take_result`](Self::take_result)
    /// then doesn't wait.
    pub fn is_finished(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
    }

    /// The work's result, waiting for it if it hasn't finished; `None` once taken. `Err`
    /// holds a panic's payload.
    pub fn take_result(&mut self) -> Option<std::thread::Result<T>> {
        self.thread.take().map(std::thread::JoinHandle::join)
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        // Not waited for: the library waits for the thread before an unload.
        self.control
            .0
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Keeps the plugin's library loaded until the host quits, for a thread that may run
/// longer than the wait before an unload ([`UNLOAD_WAIT`]). Call it before starting the
/// thread; calls after the first do nothing. Returns false when the system refused, which
/// it logs.
pub fn keep_loaded() -> bool {
    static PINNED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PINNED.get_or_init(|| {
        let pinned = pin_this_library();
        if !pinned {
            log::warn!("couldn't keep the plugin's library loaded: a host unloading it while a thread runs could crash");
        }
        pinned
    })
}

#[cfg(windows)]
fn pin_this_library() -> bool {
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
    };
    let mut module: HMODULE = std::ptr::null_mut();
    // SAFETY: with FROM_ADDRESS the "name" is an address inside this library (this
    // function's), and PIN keeps that library loaded until the process ends.
    let pinned = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            pin_this_library as fn() -> bool as *const u16,
            &mut module,
        )
    };
    pinned != 0
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn pin_this_library() -> bool {
    // SAFETY: `info` is filled by `dladdr` for an address inside this library (this
    // function's); `dli_fname` is the loaded file's path, valid while it is loaded.
    // Opening an already-loaded library with NOLOAD | NODELETE only marks it as never to
    // be unloaded; the handle is left open on purpose.
    unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(
            pin_this_library as fn() -> bool as *const libc::c_void,
            &mut info,
        ) == 0
            || info.dli_fname.is_null()
        {
            return false;
        }
        let handle = libc::dlopen(
            info.dli_fname,
            libc::RTLD_LAZY | libc::RTLD_NOLOAD | libc::RTLD_NODELETE,
        );
        !handle.is_null()
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn pin_this_library() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn an_unload_waits_for_a_spawned_thread() {
        static THREADS: LiveThreads = LiveThreads::new();
        let (finish, finished) = mpsc::channel::<()>();
        let thread = spawn_counted(&THREADS, "nova-test-spawn", move || {
            let _ = finished.recv();
            7
        })
        .unwrap();
        assert!(!THREADS.wait(Duration::from_millis(50)), "still running");
        finish.send(()).unwrap();
        assert_eq!(thread.join().unwrap(), 7);
        assert!(THREADS.wait(Duration::from_millis(50)));
    }

    #[test]
    fn a_job_reports_progress_stops_when_cancelled_and_hands_over_its_result() {
        let (step, steps) = mpsc::channel::<()>();
        let mut job = Job::start("nova-test-job", move |control| {
            let mut done = 0;
            // Each step is taken only once it arrives, and the cancel is looked at then.
            while steps.recv().is_ok() && !control.is_cancelled() {
                done += 1;
                control.set_progress(done as f32 / 4.0);
            }
            done
        })
        .unwrap();
        step.send(()).unwrap();
        step.send(()).unwrap();
        while job.progress() < 0.5 {
            std::thread::yield_now();
        }
        job.cancel();
        // The next step finds the job cancelled.
        step.send(()).unwrap();
        assert_eq!(job.take_result().map(Result::unwrap), Some(2));
        assert!(job.is_finished());
        assert!(job.take_result().is_none(), "taken once");
    }

    #[test]
    fn a_jobs_progress_stays_between_0_and_1() {
        let control = JobControl(std::sync::Arc::default());
        control.set_progress(7.0);
        assert_eq!(
            f32::from_bits(
                control
                    .0
                    .progress
                    .load(std::sync::atomic::Ordering::Relaxed)
            ),
            1.0
        );
        control.set_progress(f32::NAN);
        assert_eq!(
            f32::from_bits(
                control
                    .0
                    .progress
                    .load(std::sync::atomic::Ordering::Relaxed)
            ),
            0.0
        );
    }

    #[test]
    fn keeping_the_library_loaded_answers_the_same_each_time() {
        let first = keep_loaded();
        assert_eq!(keep_loaded(), first);
        // In a test the code is in the test executable, which the loader can always pin.
        #[cfg(any(target_os = "macos", windows))]
        assert!(first);
    }
}
