//! The panic guard every entry point runs in.

/// Runs an entry point's body, answering the fallback if it panics. Every selector,
/// Objective-C method, block and timer callback of both backends goes through it, named
/// with its backend ("au Render", "auv3 reset").
pub use nova_format_runtime::guard;

use crate::sys::OSStatus;

/// What a call answers after a panic, including a processor panic in render: AUBase's
/// status for an unknown exception.
pub const PANICKED: OSStatus = -1;

/// [`guard`] for a call that answers an `OSStatus`: [`PANICKED`] after a panic.
pub fn guard_status(name: &str, call: impl FnOnce() -> OSStatus) -> OSStatus {
    guard(name, PANICKED, call)
}
