//! The pieces a process and its helper process talk through: shared memory
//! ([`SharedMemory`]), a wait and wake on a 32-bit word in it ([`Signal`]), and a channel of
//! framed messages that can carry file descriptors or handles ([`Channel`]). They know
//! nothing about plugins or editors.
//!
//! On Windows the channel is two named pipes a helper connects to by name
//! ([`Listener`]), shared memory is an unnamed section, and a [`Signal`] is an event; what
//! follows about sockets, futexes and sealing is Linux's and macOS's.
//!
//! **Broken pipes.** These run inside other programs (a plugin in a DAW), so a write to a
//! peer that died must not raise `SIGPIPE`, whose default action ends the whole host:
//! every write here passes `MSG_NOSIGNAL` (Linux), or the socket has `SO_NOSIGPIPE`
//! (macOS), and fails with `BrokenPipe` instead. The process's signal disposition is never
//! touched.
//!
//! **Waking.** A real-time thread can hand work to the other process and wait for it, so
//! the wake has to be the cheapest thing the OS offers between processes:
//!
//! - Linux: `futex` without `FUTEX_PRIVATE_FLAG` (it works across processes on a shared
//!   mapping).
//! - macOS 14.4+: `os_sync_wait_on_address_with_timeout` / `os_sync_wake_by_address_any`
//!   with the `SHARED` flags, Apple's public futex. Earlier macOS: `__ulock_wait2` /
//!   `__ulock_wake` with `UL_COMPARE_AND_WAIT_SHARED`, the same kernel call underneath.
//!
//! [`wait()`] is one system call when the word still holds the expected value and none
//! otherwise; [`wake()`] is always one. Spinning before a wait, and skipping the wake when
//! nobody sleeps, are the caller's to add. Pipes or sockets would cost a `write` and a
//! `read`/`poll` per wake; POSIX semaphores have no timed wait on macOS; Mach semaphores
//! need a port handed to the child through the bootstrap server. The functions are looked
//! up once ([`prepare`]), so a real-time thread never calls `dlsym`.
//!
//! **Shared memory.** The helper holds the region's descriptor read-write and may be
//! broken, so the region's size is fixed when it is made: sealed on Linux (`memfd_create`
//! with `F_SEAL_SHRINK`, `F_SEAL_GROW` and `F_SEAL_SEAL`), set once on macOS (a shared
//! memory object refuses a second `ftruncate`). A region that shrank under the host's
//! mapping would otherwise fault its audio thread on the next access.
//!
//! **Framing.** A [`Channel`] trusts its peer to be the program it started, not to be
//! well: a length prefix is bounded, buffers grow only as bytes arrive, a receive's time
//! limit covers the whole message, and a failure part-way through a message marks the
//! channel broken instead of leaving it out of step.

#![cfg(any(unix, windows))]

#[cfg(unix)]
mod channel;
#[cfg(windows)]
#[path = "channel_win.rs"]
mod channel;
#[cfg(unix)]
mod quirks;
#[cfg(unix)]
mod shared_memory;
#[cfg(windows)]
#[path = "shared_memory_win.rs"]
mod shared_memory;
mod signal;
#[cfg(unix)]
mod wake;

#[cfg(windows)]
pub use channel::Listener;
pub use channel::{Channel, Frame, MAX_MESSAGE};
pub use shared_memory::SharedMemory;
pub use signal::Signal;
#[cfg(unix)]
pub use wake::{prepare, wait, wake, wake_mechanism};

/// Looks up what a wake needs once, before a real-time thread waits (Linux and macOS);
/// nothing on Windows, whose event calls need no lookup.
#[cfg(windows)]
pub fn prepare() {}

/// How a wait waits, for diagnostics: an event's, on Windows.
#[cfg(windows)]
pub fn wake_mechanism() -> &'static str {
    "event"
}
