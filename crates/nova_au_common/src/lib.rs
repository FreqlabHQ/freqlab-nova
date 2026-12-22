//! What the AU v2 (`nova_auv2`, macOS) and AUv3 (`nova_auv3`, macOS and iOS) backends share:
//! parameter IDs, flags and units ([`params`]), the `ClassInfo` dictionary ([`class_info`]),
//! MIDI conversions ([`midi`]), channel layout tags ([`layouts`]), the host event queue
//! ([`pending`]) and the engine ([`engine`]). Sharing them is what lets a session, preset or
//! automation lane move between the two builds.

#![cfg(any(target_os = "macos", target_os = "ios"))]
#![allow(
    non_upper_case_globals,
    reason = "Apple's constants keep their names, in patterns too"
)]

pub mod buffers;
pub mod cf;
pub mod class_info;
pub mod editor;
pub mod elements;
pub mod engine;
pub mod entry;
mod guard;
pub mod main_thread;
pub mod midi;
pub mod params;
pub mod pending;
pub mod quirks;
pub mod spin;
pub mod sys;
#[cfg(feature = "testing")]
pub mod testing;
pub mod transport;
pub mod workgroup;

pub use guard::{PANICKED, guard, guard_status};
pub use nova_speakers::au as layouts;
