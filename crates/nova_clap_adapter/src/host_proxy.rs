//! CLAP host callbacks behind the product-facing `Host*` traits.
//!
//! Each proxy owns one [`HostExtension`] per host extension it calls, and every proxy of an
//! instance shares its [`HostGate`]. The gate opens at the end of `plugin.init` and closes
//! at the start of `plugin.destroy`, so product code holding a proxy can never reach the
//! host outside the instance's lifetime: a main-thread call checks that the gate is open
//! (`plugin.destroy` runs on the same thread), and a call from any other thread holds a
//! [`HostCall`], which `plugin.destroy` waits for.

mod audio_ports;
mod gui;
mod latency;
mod lifecycle;
mod note_ports;
mod params;
mod run_loop;
mod state;
mod tail;

use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, RwLock, RwLockReadGuard, TryLockError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use clap_sys::host::clap_host;

pub(crate) use audio_ports::HostAudioPortsProxy;
pub(crate) use gui::HostGuiProxy;
pub(crate) use latency::HostLatencyProxy;
pub(crate) use lifecycle::HostLifecycleProxy;
pub(crate) use note_ports::HostNotePortsProxy;
pub(crate) use params::HostParamsProxy;
pub(crate) use run_loop::HostRunLoopProxy;
pub(crate) use state::HostStateProxy;
pub(crate) use tail::HostTailFactory;

/// The `clap_host` an instance was created with.
#[derive(Clone, Copy)]
pub(crate) struct HostPtr(*const clap_host);

impl HostPtr {
    /// # Safety
    ///
    /// `host` must be null or point to the `clap_host` passed to `create_plugin`, which
    /// CLAP keeps valid until `plugin.destroy` returns.
    pub(crate) unsafe fn new(host: *const clap_host) -> Self {
        Self(host)
    }

    pub(crate) fn get(self) -> *const clap_host {
        self.0
    }
}

// SAFETY: `HostPtr` hands the pointer out by value and never dereferences it itself, so
// moving or sharing one between threads cannot race. Every dereference is an `unsafe` block
// at the call site, which must respect the CLAP thread annotation of the function it calls.
unsafe impl Send for HostPtr {}
// SAFETY: as for the `Send` impl above: the pointer is only ever handed out by value.
unsafe impl Sync for HostPtr {}

/// Main-thread notifications to the host (a rescan, the dirty mark) put off while this
/// thread is inside a call the host may not be called back from: a host can answer one
/// with a lifecycle call of its own, which the call's lifecycle guard would refuse. What
/// was held goes to the host once the call has let its guard go.
pub(crate) struct Holdback {
    holder: parking_lot::Mutex<Option<ThreadId>>,
    held: AtomicU32,
}

impl Holdback {
    pub(crate) fn new() -> Self {
        Self {
            holder: parking_lot::Mutex::new(None),
            held: AtomicU32::new(0),
        }
    }

    /// `[main-thread]` Holds this thread's notifications from now on.
    pub(crate) fn hold(&self) {
        *self.holder.lock() = Some(std::thread::current().id());
    }

    /// Whether this thread holds its notifications: then `bits` are kept for
    /// [`release`](Self::release).
    pub(crate) fn keep(&self, bits: u32) -> bool {
        let held = *self.holder.lock() == Some(std::thread::current().id());
        if held {
            self.held.fetch_or(bits, Ordering::AcqRel);
        }
        held
    }

    /// `[main-thread]` Ends the hold and returns what was kept.
    pub(crate) fn release(&self) -> u32 {
        *self.holder.lock() = None;
        self.held.swap(0, Ordering::AcqRel)
    }
}

/// How long `plugin.destroy` waits for a host call in flight before the log names it.
const STUCK_CALL_WARNING: Duration = Duration::from_secs(1);

/// The window in which an instance may call its host: from the end of `plugin.init` to the
/// start of `plugin.destroy`, after which the host may free its `clap_host`.
pub(crate) struct HostGate {
    open: AtomicBool,
    /// Held (shared) across each call into the host from a thread other than the main one.
    /// Checking `open` alone could race with `plugin.destroy`: [`close`](Self::close) takes
    /// it exclusively, so once it returns no such call is in flight and none can start.
    calls: RwLock<()>,
}

/// Keeps `plugin.destroy` from completing: held across a host call made off the main
/// thread.
pub(crate) struct HostCall<'a> {
    _in_flight: RwLockReadGuard<'a, ()>,
}

impl HostGate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            open: AtomicBool::new(false),
            calls: RwLock::new(()),
        })
    }

    /// `[main-thread]` The end of `plugin.init`.
    pub(crate) fn open(&self) {
        self.open.store(true, Ordering::Release);
    }

    /// `[main-thread]` The start of `plugin.destroy`: refuses new calls and waits for
    /// those in flight on other threads.
    ///
    /// The lock is tried, never waited on: a writer parked on it would make the unlock of
    /// a request in flight, which may be on the audio thread, a wake. A host that never
    /// returns from a request holds `plugin.destroy` here for good, and the log says so.
    pub(crate) fn close(&self) {
        self.open.store(false, Ordering::Release);
        let started = Instant::now();
        let mut warned = false;
        while let Err(TryLockError::WouldBlock) = self.calls.try_write() {
            if !warned && started.elapsed() >= STUCK_CALL_WARNING {
                warned = true;
                log::warn!(
                    "plugin.destroy is waiting for a host request (restart, process, callback \
                     or flush) made off the main thread that hasn't returned"
                );
            }
            std::thread::sleep(Duration::from_micros(50));
        }
    }

    /// Whether the host may be called. Enough on the main thread, where `plugin.destroy`
    /// runs too; any other thread needs [`enter`](Self::enter).
    pub(crate) fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }

    /// `[thread-safe, realtime-safe]` Admits one host call from any thread, or `None`
    /// outside the instance's life. Never waits, allocates or logs: `calls` is only held
    /// exclusively during `plugin.destroy`, when a call is moot, so a refused `try_read`
    /// drops it.
    pub(crate) fn enter(&self) -> Option<HostCall<'_>> {
        let in_flight = self.calls.try_read().ok()?;
        self.is_open().then_some(HostCall {
            _in_flight: in_flight,
        })
    }
}

/// A host extension vtable type and the IDs a host may publish it under.
///
/// # Safety
///
/// Every ID in `IDS` must name a CLAP host extension whose `get_extension` result points to
/// a struct with the layout of `Self`.
pub(crate) unsafe trait ClapHostExtension: Copy + Send + Sync + 'static {
    /// Queried in order; later entries are compatibility IDs for older hosts.
    const IDS: &'static [&'static CStr];
}

/// A host extension looked up on first use after `plugin.init` and cached.
///
/// The cache holds a copy of the host's vtable. CLAP host extension structs hold only
/// function pointers, which stay valid for as long as the host library is loaded, so the copy
/// can outlive the pointer `get_extension` returned.
pub(crate) struct HostExtension<T: ClapHostExtension> {
    host: HostPtr,
    gate: Arc<HostGate>,
    vtable: OnceLock<Option<T>>,
}

impl<T: ClapHostExtension> HostExtension<T> {
    pub(crate) fn new(host: HostPtr, gate: Arc<HostGate>) -> Self {
        Self {
            host,
            gate,
            vtable: OnceLock::new(),
        }
    }

    /// The host pointer to pass as the first argument of the extension's callbacks.
    pub(crate) fn host(&self) -> *const clap_host {
        self.host.get()
    }

    /// Admits one call to the extension from a thread other than the main one; see
    /// [`HostGate::enter`].
    pub(crate) fn enter(&self) -> Option<HostCall<'_>> {
        self.gate.enter()
    }

    /// The host's vtable, or `None` outside `plugin.init`..`plugin.destroy` or when the host
    /// doesn't provide the extension.
    pub(crate) fn vtable(&self) -> Option<T> {
        if !self.gate.is_open() {
            log::debug!(
                "{}: host extension unavailable before plugin.init",
                name::<T>()
            );
            return None;
        }
        *self.vtable.get_or_init(|| {
            // SAFETY: `HostPtr::new` guarantees a valid host or null, and the open gate
            // shows the instance is between init and destroy. `get_extension` is
            // `[thread-safe]` in CLAP, so whichever thread gets here first may query.
            let vtable = T::IDS
                .iter()
                .find_map(|id| unsafe { query_extension(self.host.get(), id) })
                // SAFETY: `ClapHostExtension` ties each ID to the layout of `T`; the host
                // keeps the struct alive at least until `plugin.destroy`.
                .map(|extension| unsafe { *extension.cast::<T>() });
            if vtable.is_none() {
                log::debug!("{}: host doesn't provide the extension", name::<T>());
            }
            vtable
        })
    }

    /// One callback of the host's vtable; `None` when the extension or the callback is
    /// missing. `callback_name` is for the log.
    pub(crate) fn callback<F>(
        &self,
        callback_name: &str,
        field: impl FnOnce(&T) -> Option<F>,
    ) -> Option<F> {
        let callback = field(&self.vtable()?);
        if callback.is_none() {
            log::debug!("{}: host has no {callback_name} callback", name::<T>());
        }
        callback
    }
}

/// The extension's primary ID, for logs.
fn name<T: ClapHostExtension>() -> std::borrow::Cow<'static, str> {
    T::IDS[0].to_string_lossy()
}

/// `host.get_extension(id)`, `None` for a null host, a missing `get_extension` or a null
/// result.
///
/// # Safety
///
/// `host` must be null or a valid `clap_host` of an instance at or after `plugin.init`.
pub(crate) unsafe fn query_extension(host: *const clap_host, id: &CStr) -> Option<*const c_void> {
    // SAFETY: guaranteed by the caller.
    let host_ref = unsafe { host.as_ref() }?;
    let get_extension = host_ref.get_extension?;
    // SAFETY: as above; `id` is NUL-terminated.
    let extension = unsafe { get_extension(host, id.as_ptr()) };
    (!extension.is_null()).then_some(extension)
}
