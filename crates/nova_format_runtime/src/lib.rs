//! What every format and device backend shares at its foreign boundary.
//!
//! - [`guard()`] keeps a panic from unwinding into a host, a driver or the operating system.
//! - [`FaultLatch`] makes a processor that panicked stay silent until it is rebuilt, and
//!   a block the processor answered with an error silent in every backend.
//! - [`lock_beside_render`] takes a lock the audio thread tries, without making the audio
//!   thread's unlock a wake.
//! - [`ArcHandoff`] moves a shared value to the audio thread and the one it replaces back.
//! - [`Marked`] keeps a flag up for the length of a call, panic or not.
//! - [`InstanceRegistry`] is a backend's list of live instances, which starts its
//!   main-thread tick with the first and stops it with the last.
//! - [`EntryRuntime`] is a plugin binary's process-wide state: the entry's one-time init,
//!   its logger and the live instance count.
//! - [`MAX_STATE_BYTES`], [`MAX_SYSEX_BYTES`], [`MAX_BLOCK_EVENTS`], [`MAX_OPEN_GESTURES`]
//!   and [`utf8_prefix`] bound and shape what crosses the boundary identically in every
//!   backend.
//! - [`OpenGestures`] keeps the two ends of each parameter gesture paired when the queue
//!   to the host is full.
//! - [`clock`] is the host clock audio blocks and MIDI messages are stamped on.
//! - `system_library!` (Linux) declares a system library opened at run time.
//! - [`PLATFORM_GUI_API`] and [`host_scale_is_refused`] are shared editor facts, and
//!   [`create_editor`] and [`attach_editor`] the sequence that opens an editor in a host's
//!   window.
//! - `MainTimer` (Apple platforms) is a repeating timer on the main run loop, and
//!   [`MainTick`] the main-thread tick VST3 and LV2 drive their instances with.
//! - [`copy_aliased_inputs`] moves input channels off memory an output shares.
//! - [`au_param`], [`midnam`] and [`user_presets`] are what an AU unit reports of the
//!   plugin's parameters, key names and user presets, alike from Nova's AU backend and
//!   through clap-wrapper.
//! - [`vst3_class_id_string`], [`vst3_compatibility_json`] and [`support_email`] are what
//!   a VST3 factory reports, alike from Nova's VST3 backend and through clap-wrapper.
//!
//! Backends differ only in what they answer the host after a caught panic, which each
//! passes as the fallback.

mod aliasing;
pub mod au_param;
mod beside_render;
pub mod clock;
#[cfg(target_os = "linux")]
mod dl;
mod editor;
mod entry;
mod gestures;
mod guard;
mod handoff;
mod latch;
mod library;
mod limits;
mod main_tick;
#[cfg(target_vendor = "apple")]
mod main_timer;
mod mark;
pub mod midnam;
mod registry;
mod text;
mod timers;
pub mod user_presets;
mod vst3_factory;

#[cfg(any(test, feature = "testing"))]
pub mod testing;

/// The crates [`system_library!`]'s expansion refers to.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub mod __private {
    pub use libloading;
    pub use log;
}

pub use aliasing::copy_aliased_inputs;
pub use beside_render::lock_beside_render;
pub use editor::{PLATFORM_GUI_API, attach_editor, create_editor, host_scale_is_refused};
pub use entry::EntryRuntime;
pub use gestures::OpenGestures;
pub use guard::guard;
pub use handoff::{ArcHandoff, Held};
pub use latch::{FaultLatch, Outcome};
pub use library::keep_library_loaded;
pub use limits::{MAX_BLOCK_EVENTS, MAX_OPEN_GESTURES, MAX_STATE_BYTES, MAX_SYSEX_BYTES};
pub use main_tick::{MainTick, Tick};
#[cfg(target_vendor = "apple")]
pub use main_timer::MainTimer;
pub use mark::Marked;
pub use registry::InstanceRegistry;
pub use text::utf8_prefix;
pub use timers::free_timer_id;
pub use vst3_factory::{
    support_email, vst3_class_id_string, vst3_compatibility_json, vst3_string_order,
};
