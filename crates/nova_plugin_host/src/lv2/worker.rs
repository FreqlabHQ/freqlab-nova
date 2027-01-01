//! Work a plugin hands off from its audio thread (LV2's worker): it schedules a message
//! while processing, a thread of the host's runs the plugin's `work` with it, and what
//! that answers goes back to the plugin on the audio thread after its next run.
//!
//! Both ways are queues made up front, so scheduling and taking answers never allocate;
//! the worker thread sleeps until a message comes. `work` may run beside the plugin's
//! processing but not beside activating, deactivating, restoring or ending it: the main
//! thread [`pause`](Worker::pause)s the worker around those.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::{JoinHandle, Thread};

use nova_sync::FrameRing;

use super::ffi::{Descriptor, Handle};

/// The feature a plugin schedules work with.
pub(crate) const SCHEDULE: &str = "http://lv2plug.in/ns/ext/worker#schedule";
const INTERFACE: &[u8] = b"http://lv2plug.in/ns/ext/worker#interface\0";

/// The longest message either way, and the room each queue has.
const MAX_MESSAGE: usize = 64 * 1024;
const QUEUE_BYTES: usize = 1024 * 1024;
const QUEUE_MESSAGES: usize = 1024;

/// `LV2_Worker_Status`.
const SUCCESS: u32 = 0;
const ERR_UNKNOWN: u32 = 1;
const ERR_NO_SPACE: u32 = 2;

type Respond = unsafe extern "C" fn(handle: *mut c_void, size: u32, data: *const c_void) -> u32;

/// `LV2_Worker_Schedule`: given to the plugin as the feature's data.
#[repr(C)]
pub(crate) struct Schedule {
    handle: *mut c_void,
    schedule_work: unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32,
}

/// `LV2_Worker_Interface`, from `extension_data`.
#[repr(C)]
struct Interface {
    work: Option<unsafe extern "C" fn(Handle, Respond, *mut c_void, u32, *const c_void) -> u32>,
    work_response: Option<unsafe extern "C" fn(Handle, u32, *const c_void) -> u32>,
    end_run: Option<unsafe extern "C" fn(Handle) -> u32>,
}

/// The two queues and who to wake.
struct Queues {
    requests: FrameRing<()>,
    responses: FrameRing<()>,
    stop: AtomicBool,
    thread: OnceLock<Thread>,
    /// Held by the worker thread around each `work` call, and by the main thread while it
    /// does what `work` mustn't run beside. Never taken on the audio thread.
    working: Mutex<()>,
}

unsafe extern "C" fn schedule_work(handle: *mut c_void, size: u32, data: *const c_void) -> u32 {
    // SAFETY: the queues the schedule was made with, alive as long as the instance.
    let Some(queues) = (unsafe { handle.cast::<Queues>().as_ref() }) else {
        return ERR_UNKNOWN;
    };
    // SAFETY: `size` bytes the plugin keeps valid for the call (or none).
    let Some(message) = (unsafe { message(size, data) }) else {
        return ERR_UNKNOWN;
    };
    if !queues.requests.push((), message) {
        return ERR_NO_SPACE;
    }
    if let Some(thread) = queues.thread.get() {
        thread.unpark();
    }
    SUCCESS
}

unsafe extern "C" fn respond(handle: *mut c_void, size: u32, data: *const c_void) -> u32 {
    // SAFETY: the queues the worker thread passed, alive while it runs.
    let Some(queues) = (unsafe { handle.cast::<Queues>().as_ref() }) else {
        return ERR_UNKNOWN;
    };
    // SAFETY: as in `schedule_work`.
    let Some(message) = (unsafe { message(size, data) }) else {
        return ERR_UNKNOWN;
    };
    if queues.responses.push((), message) {
        SUCCESS
    } else {
        ERR_NO_SPACE
    }
}

/// `size` bytes at `data`, if they make a message.
///
/// # Safety
///
/// `data` points at `size` readable bytes, or `size` is 0.
unsafe fn message<'a>(size: u32, data: *const c_void) -> Option<&'a [u8]> {
    let size = size as usize;
    if size > MAX_MESSAGE || (data.is_null() && size > 0) {
        return None;
    }
    if size == 0 {
        return Some(&[]);
    }
    // SAFETY: as the caller promises.
    Some(unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) })
}

/// What the worker thread needs of the instance.
struct Job {
    handle: Handle,
    work: unsafe extern "C" fn(Handle, Respond, *mut c_void, u32, *const c_void) -> u32,
    queues: Arc<Queues>,
}

// SAFETY: LV2 lets `work` run on another thread than the one that processes.
unsafe impl Send for Job {}

/// An instance's worker: the schedule it was given, the thread running its work, and the
/// audio thread's buffer for answers.
pub(crate) struct Worker {
    queues: Arc<Queues>,
    schedule: Box<Schedule>,
    thread: Option<JoinHandle<()>>,
    interface: Option<&'static Interface>,
    answer: Vec<u8>,
}

impl Worker {
    /// A worker whose schedule can be given to `instantiate` (see
    /// [`schedule`](Self::schedule)); it runs nothing until [`start`](Self::start).
    pub(crate) fn new() -> Self {
        let queues = Arc::new(Queues {
            requests: FrameRing::new(QUEUE_MESSAGES, QUEUE_BYTES),
            responses: FrameRing::new(QUEUE_MESSAGES, QUEUE_BYTES),
            stop: AtomicBool::new(false),
            thread: OnceLock::new(),
            working: Mutex::new(()),
        });
        let schedule = Box::new(Schedule {
            handle: Arc::as_ptr(&queues).cast_mut().cast(),
            schedule_work,
        });
        Self {
            queues,
            schedule,
            thread: None,
            interface: None,
            answer: Vec::with_capacity(MAX_MESSAGE),
        }
    }

    /// The feature's data, valid as long as the worker.
    pub(crate) fn schedule(&mut self) -> *mut c_void {
        (&mut *self.schedule as *mut Schedule).cast()
    }

    /// Starts the thread for `handle`, if the plugin does work (it has the interface).
    pub(crate) fn start(&mut self, descriptor: &Descriptor, handle: Handle) {
        let Some(extension_data) = descriptor.extension_data else {
            return;
        };
        // SAFETY: the plugin's own function with a NUL-terminated URI; what it returns is
        // static data of the loaded library, of the type the URI names, or null.
        let interface = unsafe {
            extension_data(INTERFACE.as_ptr().cast())
                .cast::<Interface>()
                .as_ref()
        };
        let Some((interface, work)) = interface.and_then(|i| Some((i, i.work?))) else {
            return;
        };
        self.interface = Some(interface);
        let job = Job {
            handle,
            work,
            queues: self.queues.clone(),
        };
        let spawned = std::thread::Builder::new()
            .name("nova-lv2-worker".into())
            .spawn(move || run(job));
        match spawned {
            Ok(thread) => {
                let _ = self.queues.thread.set(thread.thread().clone());
                self.thread = Some(thread);
            }
            Err(error) => {
                log::warn!(target: "nova_plugin_host::lv2", "no worker thread: {error}");
            }
        }
    }

    /// After `run`, on the audio thread: the answers to the plugin, then the end of the
    /// run. Doesn't allocate.
    pub(crate) fn deliver(&mut self, handle: Handle) {
        let Some(interface) = self.interface else {
            return;
        };
        if let Some(work_response) = interface.work_response {
            loop {
                self.answer.clear();
                let Some(frame) = self.queues.responses.pop_into(&mut self.answer) else {
                    break;
                };
                if frame.copied {
                    // SAFETY: the running instance, on its audio thread, with the answer's
                    // bytes for the call.
                    unsafe {
                        work_response(
                            handle,
                            self.answer.len() as u32,
                            self.answer.as_ptr().cast(),
                        )
                    };
                }
            }
        }
        if let Some(end_run) = interface.end_run {
            // SAFETY: as above.
            unsafe { end_run(handle) };
        }
    }

    /// Waits for the `work` running now and holds off the next until the guard goes: for
    /// the calls `work` mustn't run beside. Main thread only.
    pub(crate) fn pause(&self) -> MutexGuard<'_, ()> {
        self.queues
            .working
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Drops what is queued either way (a fresh activation or state starts without
    /// work from before). Main thread, paused.
    pub(crate) fn clear(&self) {
        self.queues.requests.clear();
        self.queues.responses.clear();
    }

    /// Stops the thread and waits for it (before the instance goes).
    pub(crate) fn stop(&mut self) {
        self.queues.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            drop(thread.join());
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The worker thread: each message the plugin scheduled, to its `work`, until stopped.
fn run(job: Job) {
    let mut message = Vec::with_capacity(MAX_MESSAGE);
    let queues_handle = Arc::as_ptr(&job.queues).cast_mut().cast::<c_void>();
    while !job.queues.stop.load(Ordering::Acquire) {
        message.clear();
        // Taking a message and working on it happen under the lock together: a pause
        // then a clear leaves nothing taken before it to run after it.
        let working = job
            .queues
            .working
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match job.queues.requests.pop_into(&mut message) {
            Some(frame) if frame.copied => {
                // SAFETY: the instance (which outlives this thread: it stops and joins it
                // first), the queues for answers, and the message's bytes for the call.
                unsafe {
                    (job.work)(
                        job.handle,
                        respond,
                        queues_handle,
                        message.len() as u32,
                        message.as_ptr().cast(),
                    )
                };
            }
            Some(_) => {}
            None => {
                drop(working);
                std::thread::park();
            }
        }
    }
}
