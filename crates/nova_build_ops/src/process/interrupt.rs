//! Ctrl-C for a program that runs in a process group of its own.
//!
//! The terminal sends SIGINT to its foreground process group, which such a program has
//! left ([`Run::output_within`](super::Run::output_within)). While one runs, SIGINT and
//! SIGTERM are caught here and only noted. The waiting loop sees the note and stops the
//! program's group; the last watch to end passes the signal on to this process, which
//! then ends as it would have without the watch. A signal is passed on however the run
//! ended, so one that lands as the program exits by itself is not lost.

use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

const SIGNALS: [libc::c_int; 2] = [libc::SIGINT, libc::SIGTERM];

/// The signal that arrived while a watch was alive; 0 for none.
static ARRIVED: AtomicI32 = AtomicI32::new(0);

/// The watches alive (timed programs can run side by side), and what each of
/// [`SIGNALS`] did before the first of them.
static WATCHES: Mutex<Watches> = Mutex::new(Watches {
    alive: 0,
    before: None,
});

struct Watches {
    alive: usize,
    before: Option<[libc::sigaction; 2]>,
}

extern "C" fn note(signal: libc::c_int) {
    // All a signal handler may do: no lock, no allocation.
    ARRIVED.store(signal, Ordering::Relaxed);
}

/// Catches [`SIGNALS`] for as long as it lives.
pub(super) struct Watch(());

impl Watch {
    pub(super) fn start() -> Self {
        let mut watches = WATCHES.lock().unwrap_or_else(|error| error.into_inner());
        if watches.alive == 0 {
            watches.before = Some(SIGNALS.map(|signal| {
                // SAFETY: an all-zero `sigaction` is a valid value (no flags, an empty
                // mask on every Unix libc supports).
                let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
                action.sa_sigaction = note as extern "C" fn(libc::c_int) as libc::sighandler_t;
                // Other threads' reads and waits carry on instead of failing with EINTR.
                action.sa_flags = libc::SA_RESTART;
                let mut before = action;
                // SAFETY: both pointers are to live `sigaction` values, `signal` is one
                // that can be caught, and `note` only stores to an atomic.
                unsafe { libc::sigaction(signal, &action, &mut before) };
                before
            }));
        }
        watches.alive += 1;
        Self(())
    }

    /// Whether a signal has arrived.
    pub(super) fn interrupted(&self) -> bool {
        ARRIVED.load(Ordering::Relaxed) != 0
    }
}

/// With another watch still alive the note stays for that one. The last restores what the
/// signals did before and sends this process the one that arrived: by default that ends
/// the process, and a process that survives it has seen its signal.
impl Drop for Watch {
    fn drop(&mut self) {
        let mut watches = WATCHES.lock().unwrap_or_else(|error| error.into_inner());
        watches.alive -= 1;
        if watches.alive > 0 {
            return;
        }
        if let Some(before) = watches.before.take() {
            for (signal, before) in SIGNALS.into_iter().zip(&before) {
                // SAFETY: `before` is what `sigaction` returned for this signal in
                // `start`; no old action is asked for.
                unsafe { libc::sigaction(signal, before, std::ptr::null_mut()) };
            }
        }
        let signal = ARRIVED.swap(0, Ordering::Relaxed);
        // The restored action may be a handler that starts a watch of its own.
        drop(watches);
        if signal != 0 {
            // SAFETY: a system call on a signal number this process was just sent.
            unsafe { libc::raise(signal) };
        }
    }
}
