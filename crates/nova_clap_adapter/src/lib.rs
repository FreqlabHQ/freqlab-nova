//! The CLAP backend of the plugin core: drives `nova_plugin_api`'s traits from the CLAP
//! ABI, and exports the `clap_entry` that clap-wrapper's AAX build wraps.

mod abi;
#[cfg(test)]
mod c_header;
mod clap_draft;
mod clap_wrapper_h;
mod convert;
mod descriptor;
mod entry;
mod factory;
mod host_proxy;
mod nova_h;
mod quirks;
mod yield_wait;

/// Macro support items used by [`export_clap_entry!`].
///
/// Public only because the exported macro reaches them through `$crate`; not part of the API.
pub mod __private {
    pub use crate::entry::EntryRegistration;

    pub use ::clap_sys::entry::clap_plugin_entry as ClapPluginEntry;
    pub use ::clap_sys::version::CLAP_VERSION;
    pub use ::std::ffi::{c_char, c_void};

    /// Initializes the registered CLAP entry.
    ///
    /// # Safety
    ///
    /// `plugin_path` must be null or the NUL-terminated plugin path the host passes to
    /// `clap_entry.init`, valid for the call.
    pub unsafe fn entry_init(
        registration: &'static EntryRegistration,
        plugin_path: *const c_char,
    ) -> bool {
        // SAFETY: guaranteed by the caller.
        unsafe { crate::abi::entry_init(registration, plugin_path) }
    }

    /// Deinitializes the registered CLAP entry.
    pub fn entry_deinit(registration: &'static EntryRegistration) {
        crate::abi::entry_deinit(registration)
    }

    /// Returns a factory pointer from the registered CLAP entry.
    ///
    /// # Safety
    ///
    /// `factory_id` must be null or the NUL-terminated factory ID the host passes to
    /// `clap_entry.get_factory`, valid for the call.
    pub unsafe fn entry_get_factory(
        registration: &'static EntryRegistration,
        factory_id: *const c_char,
    ) -> *const c_void {
        // SAFETY: guaranteed by the caller.
        unsafe { crate::abi::entry_get_factory(registration, factory_id) }
    }
}

/// Exports `clap_entry` for the plugins of `entry`, a `&'static dyn PluginEntry`.
#[macro_export]
macro_rules! export_clap_entry {
    (entry: $entry:expr $(,)?) => {
        mod __nova_clap_export {
            // The CLAP entry symbol must appear exactly once per binary, so this macro
            // expands in the plugin crate rather than in the adapter.
            static NOVA_CLAP_ENTRY_REGISTRATION: $crate::__private::EntryRegistration =
                $crate::__private::EntryRegistration::new($entry);

            unsafe extern "C" fn nova_clap_entry_init(
                plugin_path: *const $crate::__private::c_char,
            ) -> bool {
                // SAFETY: the host's `clap_entry.init` argument, passed through.
                unsafe { $crate::__private::entry_init(&NOVA_CLAP_ENTRY_REGISTRATION, plugin_path) }
            }

            unsafe extern "C" fn nova_clap_entry_deinit() {
                $crate::__private::entry_deinit(&NOVA_CLAP_ENTRY_REGISTRATION)
            }

            unsafe extern "C" fn nova_clap_entry_get_factory(
                factory_id: *const $crate::__private::c_char,
            ) -> *const $crate::__private::c_void {
                // SAFETY: the host's `clap_entry.get_factory` argument, passed through.
                unsafe {
                    $crate::__private::entry_get_factory(&NOVA_CLAP_ENTRY_REGISTRATION, factory_id)
                }
            }

            #[allow(
                unreachable_pub,
                reason = "exported by symbol; the lint fires only in crates that turn it on"
            )]
            #[unsafe(no_mangle)]
            pub static clap_entry: $crate::__private::ClapPluginEntry =
                $crate::__private::ClapPluginEntry {
                    clap_version: $crate::__private::CLAP_VERSION,
                    init: Some(nova_clap_entry_init),
                    deinit: Some(nova_clap_entry_deinit),
                    get_factory: Some(nova_clap_entry_get_factory),
                };

            /// The address of `clap_entry`, for a test host linked into the same binary and
            /// for the wrapper build, whose generated entry source calls it to keep
            /// `clap_entry` from being stripped. An integer so that either can declare and
            /// call it without the CLAP types.
            #[allow(
                unreachable_pub,
                reason = "exported by symbol; the lint fires only in crates that turn it on"
            )]
            #[unsafe(no_mangle)]
            pub extern "C" fn get_clap_entry() -> usize {
                (&raw const clap_entry).addr()
            }
        }
    };
}
