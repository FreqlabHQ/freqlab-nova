//! Freqlab Nova's native AUv3 backend: the plugin core (`nova_plugin_api`) as an
//! `AUAudioUnit` subclass inside an app extension, on macOS and iOS, written with objc2.
//!
//! The unit answers hosts as the AU v2 build does wherever AUv3 has the same concept, from
//! the same code (`nova_au_common`): the same component codes, parameter addresses (the
//! plugin's IDs), flags, units and value strings, the same state dictionary for `fullState`
//! and `.aupreset` files, the same MIDI conversions and channel layouts. Sessions, presets
//! and automation move between the two builds.
//!
//! A plugin crate gets this through `nova_plugin::export_plugin!` when `nova build` builds
//! it for AUv3 (`--cfg nova_format_auv3`): [`export_auv3_entry!`] emits the extension's
//! `main`, which registers the unit and view controller classes under the names the
//! extension's `Info.plist` gives (`NOVA_AUV3_CLASS_PREFIX`, from `nova_build`) and hands
//! the process to `NSExtensionMain`.
//!
//! Threads: AUv3 promises no main thread for host calls (out of process they arrive from
//! the extension's XPC connection). Every non-realtime call is serialised by the unit's
//! host lock and treated as the core's main thread; GUI work runs on the real main thread.
//! The internal render block is realtime-safe: it takes no lock a non-realtime call holds
//! for long, allocates nothing and makes no system calls.

#![cfg(any(target_os = "macos", target_os = "ios"))]
// `allow`, not `expect`: off Apple systems the crate is empty and nothing fires.
#![allow(
    non_upper_case_globals,
    reason = "Apple's constants keep their names, in patterns too"
)]

mod buses;
mod classes;
#[cfg(target_os = "ios")]
mod container;
mod extension;
mod idle;
mod quirks;
mod render;
mod state;
mod sys;
#[cfg(test)]
mod tests;
mod tree;
mod unit;
mod view;

pub use nova_au_common::entry::AuEntry;

#[doc(hidden)]
pub mod __private {
    pub use crate::extension::run;
}

/// Emits the app extension's `fn main` for `entry`, a `&'static dyn PluginEntry`: the
/// classes are registered under `NOVA_AUV3_CLASS_PREFIX` (set by `nova_build`) and the
/// process runs as the extension. Called at the crate root, which a program's `main` needs.
#[macro_export]
macro_rules! export_auv3_entry {
    (entry: $entry:expr $(,)?) => {
        fn main() {
            static ENTRY: $crate::AuEntry = $crate::AuEntry::new($entry);
            $crate::__private::run(&ENTRY, env!("NOVA_AUV3_CLASS_PREFIX"))
        }
    };
}
