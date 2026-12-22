//! Sizes every backend bounds what crosses its boundary by, so one plugin behaves the
//! same in each format.

/// The largest saved state a backend reads from a host. A stream that claims more is
/// refused instead of read: a corrupt or hostile session must not be able to ask for
/// unbounded memory. It is the limit the state chunk is saved under, so nothing a plugin
/// saves is refused here.
pub use nova_plugin_api::MAX_STATE_BYTES;

/// The longest System Exclusive message reassembled from host or device packets, status
/// bytes included, and the System Exclusive bytes a plugin can send in one block. A
/// longer message is dropped whole, never delivered cut short.
pub const MAX_SYSEX_BYTES: usize = 64 * 1024;

/// The events one block carries each way: what a backend hands the plugin, and what the
/// plugin can put out. Events past it are dropped.
pub const MAX_BLOCK_EVENTS: usize = 4096;

/// The parameter gestures a plugin can hold open at once ([`OpenGestures`]): more than a
/// control surface has faders.
///
/// [`OpenGestures`]: crate::OpenGestures
pub const MAX_OPEN_GESTURES: usize = 256;
