//! Freqlab Nova's native AAX backend: the plugin core (`nova_plugin_api`) as an AAX Native
//! plug-in, speaking ACF to the host directly, with no C++ and no AAX Library.
//!
//! # The SDK
//!
//! The bindings are generated at build time by `nova_aax_gen` from the developer's own
//! AAX SDK (`NOVA_AAX_SDK`, or `AAX_SDK_ROOT`), into `OUT_DIR`. Nothing taken from the SDK
//! is in this crate's source: it names the interfaces and constants it uses and gets their
//! layouts and values from the generated module. Stem formats and category bits come from
//! `nova_manifest::aax`, the numbers Pro Tools stores in sessions. Without an SDK the crate
//! builds as an empty shell and [`export_aax_entry!`] is a compile error that says how to set
//! one.
//!
//! # What the AAX Library would have done
//!
//! The host only ever sees ACF interfaces. What the library does inside a plug-in is
//! reimplemented here from its documented behaviour: reference counting and versioned
//! `QueryInterface` (`com.rs`), the describe phase (`describe.rs`), the data model with
//! the automation handshake, chunks and the compare light (`data_model.rs`), and the GUI
//! (`gui.rs`). Host accommodations are named entries in `quirks.rs`.
//!
//! # Threads
//!
//! The data model and GUI are called on the host's main thread (chunks too: the plug-in
//! asks for that). The algorithm callback runs on the host's audio threads; it reaches the
//! instance through a private-data field of its context, takes no lock it can wait on,
//! and allocates nothing. Parameter changes cross to it through a lock-free ring and
//! reach the plug-in at the start of the block whose data-in packet releases them, the
//! block the host timed them for (AAX Native gives no sample offsets within it); MIDI
//! keeps its sample offsets.
//!
//! # Faults
//!
//! Every entry point the host calls runs inside the shared panic guard, so a panic never
//! unwinds into the host. A block that panics, in the processor or in the backend around
//! it, is latched silent: its outputs are zeroed and the processor is not called again
//! for the life of the instance.
//!
//! # Wording
//!
//! This crate writes "plug-in", as AAX does; Nova's own types keep their names
//! (`PluginEntry`).
#![allow(
    non_upper_case_globals,
    reason = "the SDK's constants keep their names, in patterns too; nothing names one in a \
              build without an SDK"
)]

// Only the modules that need the SDK use the shared format runtime, the manifest's layouts
// and the MIDI messages; a build without an SDK still counts them as used.
#[cfg(not(nova_aax_sdk))]
use nova_format_runtime as _;
#[cfg(not(nova_aax_sdk))]
use nova_manifest as _;
#[cfg(not(nova_aax_sdk))]
use nova_midi as _;

#[cfg(nova_aax_sdk)]
mod algorithm;
#[cfg(nova_aax_sdk)]
mod bypass;
#[cfg(nova_aax_sdk)]
mod com;
#[cfg(nova_aax_sdk)]
mod data_model;
#[cfg(nova_aax_sdk)]
mod describe;
#[cfg(nova_aax_sdk)]
mod entry;
#[cfg(nova_aax_sdk)]
mod gui;
#[cfg(nova_aax_sdk)]
mod host;
#[cfg(nova_aax_sdk)]
mod instance;
#[cfg(nova_aax_sdk)]
mod midi;
#[cfg(nova_aax_sdk)]
mod params;
#[cfg(nova_aax_sdk)]
mod quirks;
#[cfg(nova_aax_sdk)]
mod routing;
#[cfg(nova_aax_sdk)]
mod string;
#[cfg(nova_aax_sdk)]
mod transport;

/// The bindings generated from the developer's AAX SDK (`OUT_DIR/aax_sys.rs`). Public for
/// the fake host in this crate's tests; not an API.
#[cfg(nova_aax_sdk)]
#[doc(hidden)]
#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    missing_debug_implementations,
    unreachable_pub,
    unsafe_op_in_unsafe_fn,
    clippy::all,
    clippy::undocumented_unsafe_blocks,
    clippy::allow_attributes_without_reason,
    reason = "generated from the SDK's headers, in their names and shapes; which of these \
              fire depends on the SDK"
)]
pub mod sys {
    include!(concat!(env!("OUT_DIR"), "/aax_sys.rs"));
}

#[cfg(nova_aax_sdk)]
pub use entry::{AaxEntry, CreateProc};

#[cfg(nova_aax_sdk)]
#[doc(hidden)]
pub mod __private {
    pub use crate::entry::{
        can_unload_now, create_data_model, create_gui, get_class_factory, register_component,
        register_plugin, sdk_version, shutdown, startup,
    };
    pub use crate::sys::{ACFRESULT, acfUInt32, acfUInt64};
    pub use std::ffi::c_void;
}

/// Exports the ACF entry points of an AAX plug-in for `entry`, a `&'static dyn
/// PluginEntry`: `ACFRegisterPlugin` and the other six, and the create procedures the
/// describe phase registers for the data model and the GUI.
#[cfg(nova_aax_sdk)]
#[macro_export]
macro_rules! export_aax_entry {
    (entry: $entry:expr $(,)?) => {
        #[allow(
            non_snake_case,
            unsafe_code,
            reason = "ACF's entry points are exported under the names the host looks up; `unsafe_code` fires only in a crate that restricts it"
        )]
        mod __nova_aax_exports {
            use $crate::__private::{ACFRESULT, acfUInt32, acfUInt64, c_void};

            static ENTRY: $crate::AaxEntry =
                $crate::AaxEntry::new($entry, create_data_model, create_gui);

            extern "C" fn create_data_model() -> *mut c_void {
                $crate::__private::create_data_model(&ENTRY)
            }

            extern "C" fn create_gui() -> *mut c_void {
                $crate::__private::create_gui(&ENTRY)
            }

            #[unsafe(no_mangle)]
            pub extern "system" fn ACFRegisterPlugin(
                host: *mut c_void,
                definition: *mut *mut c_void,
            ) -> ACFRESULT {
                // SAFETY: the host passes its unknown and an out pointer.
                unsafe { $crate::__private::register_plugin(&ENTRY, host, definition) }
            }

            #[unsafe(no_mangle)]
            pub extern "system" fn ACFRegisterComponent(
                host: *mut c_void,
                index: acfUInt32,
                definition: *mut *mut c_void,
            ) -> ACFRESULT {
                // SAFETY: the host passes an out pointer or null.
                unsafe { $crate::__private::register_component(host, index, definition) }
            }

            #[unsafe(no_mangle)]
            pub extern "system" fn ACFGetClassFactory(
                host: *mut c_void,
                class_id: *const c_void,
                interface_id: *const c_void,
                factory: *mut *mut c_void,
            ) -> ACFRESULT {
                // SAFETY: the host passes an out pointer or null.
                unsafe {
                    $crate::__private::get_class_factory(host, class_id, interface_id, factory)
                }
            }

            #[unsafe(no_mangle)]
            pub extern "system" fn ACFCanUnloadNow(host: *mut c_void) -> ACFRESULT {
                $crate::__private::can_unload_now(host)
            }

            #[unsafe(no_mangle)]
            pub extern "system" fn ACFStartup(host: *mut c_void) -> ACFRESULT {
                $crate::__private::startup(&ENTRY, host)
            }

            #[unsafe(no_mangle)]
            pub extern "system" fn ACFShutdown(host: *mut c_void) -> ACFRESULT {
                $crate::__private::shutdown(&ENTRY, host)
            }

            #[unsafe(no_mangle)]
            pub extern "system" fn ACFGetSDKVersion(version: *mut acfUInt64) -> ACFRESULT {
                // SAFETY: the host passes an out pointer.
                unsafe { $crate::__private::sdk_version(version) }
            }
        }
    };
}

/// Without an AAX SDK there is no backend to export: a plugin built for AAX fails here,
/// saying what to set.
#[cfg(not(nova_aax_sdk))]
#[macro_export]
macro_rules! export_aax_entry {
    (entry: $entry:expr $(,)?) => {
        ::core::compile_error!(
            "the native AAX backend needs your AAX SDK: set NOVA_AAX_SDK (or AAX_SDK_ROOT) to the SDK from Avid's developer portal and rebuild"
        );
    };
}
