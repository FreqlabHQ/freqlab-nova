//! Freqlab Nova's native Audio Unit v2 backend: the plugin core (`nova_plugin_api`) as an
//! AU v2 component, written against AudioToolbox's C API with no C++ and no AudioUnitSDK.
//!
//! What Apple's `AUBase` does for a C++ unit (property dispatch, elements and their stream
//! formats, render with input pulling, scheduled parameters, `ClassInfo`, presets,
//! listeners) is reimplemented here, table by table, for the properties Nova's units
//! answer.
//! The component's identity, its parameter IDs and flags, and its `ClassInfo` dictionary
//! (the core's state bytes under `data`) are those the clap-wrapper builds used, so
//! sessions saved with them load.
//!
//! A plugin crate gets this through `nova_plugin::export_plugin!` when it is built for AU
//! (`--cfg nova_format_au`, which `nova build` sets): [`export_au_entry!`] exports the
//! component's factory function under the name the bundle's `Info.plist` gives
//! (`NOVA_AU_FACTORY`, from `nova_build`).
//!
//! Threads: AU v2 promises no main thread. Every non-realtime selector is serialised by
//! the instance's host lock and treated as the core's main thread; GUI work runs on the
//! real main thread. `AudioUnitRender`, `GetParameter`, `SetParameter`,
//! `ScheduleParameters` and the MIDI entry points are realtime-safe: they take no lock
//! that a non-realtime call holds for long, allocate nothing and make no system calls.

#![cfg(target_os = "macos")]
// `allow`, not `expect`: off macOS the crate is empty and nothing fires.
#![allow(
    non_upper_case_globals,
    reason = "Apple's constants keep their names, in patterns too"
)]

mod component;
mod host;
mod idle;
mod instance;
mod midnam;
mod properties;
mod quirks;
mod render;
mod render_config;
mod state;
mod sys;
#[cfg(test)]
mod tests;
mod user_presets;
mod view;

// What the AUv3 backend shares, under the names the modules here use.
use nova_au_common::{
    cf, elements, guard, guard_status, layouts, main_thread, midi, params, pending, spin, workgroup,
};

pub use nova_au_common::entry::AuEntry;

#[doc(hidden)]
pub mod __private {
    pub use crate::component::factory;
    pub use std::ffi::c_void;
}

/// Exports the AU factory function for `entry`, a `&'static dyn PluginEntry`, under the name
/// `nova_build` gives it (`NOVA_AU_FACTORY`) and the bundle's `Info.plist` names for every
/// plugin in it. The factory picks the plugin by the component description it is given.
#[macro_export]
macro_rules! export_au_entry {
    (entry: $entry:expr $(,)?) => {
        #[allow(
            unsafe_code,
            reason = "the export attribute is `unsafe`, and a plugin crate may deny the lint"
        )]
        mod __nova_au_exports {
            static ENTRY: $crate::AuEntry = $crate::AuEntry::new($entry);

            #[unsafe(export_name = env!("NOVA_AU_FACTORY"))]
            pub extern "C-unwind" fn nova_au_factory(
                description: *const $crate::__private::c_void,
            ) -> *mut $crate::__private::c_void {
                $crate::__private::factory(&ENTRY, description)
            }
        }
    };
}
