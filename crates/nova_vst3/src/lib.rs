//! Freqlab Nova's native VST3 backend: the plugin core (`nova_plugin_api`) as a VST3
//! processor and controller, with no C++ and no SDK at build time.
//!
//! The processor (IComponent, IAudioProcessor) and the controller (IEditController and the
//! interfaces around it) are separate classes and share one core instance in
//! the process: whichever the host creates first creates it, and the controller adopts the
//! processor's when the host connects the two (`IConnectionPoint`). The processor's class
//! ID, the parameter IDs (with clap-wrapper's MIDI proxies from `0xb00000` and its preset
//! selector from `0xc00000`) and the component state (the core's state bytes, unframed)
//! are those the clap-wrapper builds used, so sessions saved with them load.
//!
//! A plugin crate gets this through `nova_plugin::export_plugin!` when it is built for VST3
//! (`--cfg nova_format_vst3`, which `nova build` sets); [`export_vst3_entry!`] emits the
//! module's exports.
//!
//! Threads follow the core's contract (`nova_plugin_api`'s crate docs): the host's UI thread
//! is the main thread; `process` runs on the audio thread and only ever tries the processor
//! lock; host calls that arrive from other threads (`setState` in some hosts) are
//! serialised with the UI thread's by the instance's locks.

#![allow(
    clippy::unnecessary_cast,
    reason = "the SDK's enum constants are `int` on Windows and `unsigned int` elsewhere, so \
              casts that are no-ops on one platform are needed on the other"
)]

mod buses;
mod class_id;
mod controller;
mod convert;
mod entry;
mod factory;
mod host;
mod idle;
mod instance;
mod menu;
mod message;
mod params;
mod process;
mod processor;
mod quirks;
mod sdk;
mod stream;
mod text;
mod view;

#[cfg(test)]
mod tests;

/// The panic guard: every COM method's body runs inside it, which
/// `tests::every_com_method_is_guarded` holds.
use nova_format_runtime::guard;

pub use entry::Vst3Entry;

#[doc(hidden)]
pub mod __private {
    pub use crate::entry::{
        bundle_entry, bundle_exit, exit_dll, get_plugin_factory, init_dll, module_entry,
        module_exit,
    };
    pub use std::ffi::c_void;
}

/// Exports the VST3 module entry points for `entry`, a `&'static dyn PluginEntry`:
/// `GetPluginFactory`, and the platform's module entry and exit (`bundleEntry` and
/// `bundleExit` on macOS, `InitDll` and `ExitDll` on Windows, `ModuleEntry` and
/// `ModuleExit` on Linux).
#[macro_export]
macro_rules! export_vst3_entry {
    (entry: $entry:expr $(,)?) => {
        #[allow(
            non_snake_case,
            unsafe_code,
            reason = "the exports carry the names the VST3 module loader looks up, under an \
                      `unsafe` attribute a plugin crate may deny"
        )]
        mod __nova_vst3_exports {
            static ENTRY: $crate::Vst3Entry = $crate::Vst3Entry::new($entry);

            #[unsafe(no_mangle)]
            pub extern "system" fn GetPluginFactory() -> *mut $crate::__private::c_void {
                $crate::__private::get_plugin_factory(&ENTRY)
            }

            #[cfg(target_os = "macos")]
            #[unsafe(no_mangle)]
            pub extern "system" fn bundleEntry(_bundle: *mut $crate::__private::c_void) -> bool {
                $crate::__private::bundle_entry(&ENTRY)
            }

            #[cfg(target_os = "macos")]
            #[unsafe(no_mangle)]
            pub extern "system" fn bundleExit() -> bool {
                $crate::__private::bundle_exit(&ENTRY)
            }

            #[cfg(target_os = "windows")]
            #[unsafe(no_mangle)]
            pub extern "system" fn InitDll() -> bool {
                $crate::__private::init_dll(&ENTRY)
            }

            #[cfg(target_os = "windows")]
            #[unsafe(no_mangle)]
            pub extern "system" fn ExitDll() -> bool {
                $crate::__private::exit_dll(&ENTRY)
            }

            #[cfg(target_os = "linux")]
            #[unsafe(no_mangle)]
            pub extern "system" fn ModuleEntry(_library: *mut $crate::__private::c_void) -> bool {
                $crate::__private::module_entry(&ENTRY)
            }

            #[cfg(target_os = "linux")]
            #[unsafe(no_mangle)]
            pub extern "system" fn ModuleExit() -> bool {
                $crate::__private::module_exit(&ENTRY)
            }
        }
    };
}
