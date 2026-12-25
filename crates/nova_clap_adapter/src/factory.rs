use std::ffi::c_void;
use std::ptr;

use clap_sys::factory::plugin_factory::clap_plugin_factory;

use crate::clap_wrapper_h::{
    ClapPluginFactoryAaxExtensions, ClapPluginFactoryAsAax, ClapPluginFactoryAsAuv2,
    ClapPluginFactoryAsVst3, PluginMainThreadHook,
};
use crate::descriptor::ClapDescriptorStorage;
use crate::entry::EntryRegistration;

pub(crate) struct PluginRegistrationStorage {
    pub(crate) clap_factory: ClapFactoryState,
    pub(crate) main_thread_hook: MainThreadHookState,
    pub(crate) auv2_factory: Auv2FactoryState,
    pub(crate) vst3_factory: Vst3FactoryState,
    pub(crate) aax_factory: AaxFactoryState,
    pub(crate) aax_extensions_factory: AaxExtensionsFactoryState,
    pub(crate) descriptors: Vec<ClapDescriptorStorage>,
}

impl PluginRegistrationStorage {
    pub(crate) fn new(registration: &'static EntryRegistration) -> Self {
        let descriptors = registration
            .entry()
            .plugin_factory()
            .map(|factory| {
                (0..factory.plugin_count())
                    .filter_map(|index| factory.plugin_descriptor(index))
                    .filter_map(listable)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Self {
            clap_factory: ClapFactoryState {
                factory: clap_plugin_factory {
                    get_plugin_count: Some(crate::abi::factory_get_plugin_count),
                    get_plugin_descriptor: Some(crate::abi::factory_get_plugin_descriptor),
                    create_plugin: Some(crate::abi::factory_create_plugin),
                },
                registration,
            },
            main_thread_hook: MainThreadHookState {
                hook: PluginMainThreadHook {
                    attach_main_thread: Some(crate::abi::main_thread_hook_attach),
                    detach_main_thread: Some(crate::abi::main_thread_hook_detach),
                },
                registration,
            },
            auv2_factory: Auv2FactoryState {
                factory: ClapPluginFactoryAsAuv2 {
                    manufacturer_code: descriptors
                        .iter()
                        .find_map(ClapDescriptorStorage::auv2_manufacturer_code_ptr)
                        .unwrap_or(ptr::null()),
                    manufacturer_name: descriptors
                        .iter()
                        .find_map(ClapDescriptorStorage::auv2_manufacturer_name_ptr)
                        .unwrap_or(ptr::null()),
                    get_auv2_info: Some(crate::abi::auv2_get_info),
                },
                registration,
            },
            vst3_factory: Vst3FactoryState {
                factory: ClapPluginFactoryAsVst3 {
                    vendor: descriptors
                        .first()
                        .map(ClapDescriptorStorage::vendor_ptr)
                        .unwrap_or(ptr::null()),
                    vendor_url: descriptors
                        .first()
                        .map(ClapDescriptorStorage::url_ptr)
                        .unwrap_or(ptr::null()),
                    email_contact: descriptors
                        .first()
                        .map(ClapDescriptorStorage::email_contact_ptr)
                        .unwrap_or(ptr::null()),
                    get_vst3_info: Some(crate::abi::vst3_get_info),
                    get_vst3_compatibility: Some(crate::abi::vst3_get_compatibility),
                },
                registration,
                compatibility: nova_format_runtime::vst3_compatibility_json(
                    descriptors
                        .iter()
                        .filter_map(|descriptor| descriptor.descriptor().vst3),
                )
                .and_then(|json| std::ffi::CString::new(json).ok()),
            },
            aax_factory: AaxFactoryState {
                factory: ClapPluginFactoryAsAax {
                    // AAX package fields describe the binary package, not an individual
                    // product. clap-wrapper reads them before selecting a plugin index.
                    package_name: descriptors
                        .iter()
                        .find_map(ClapDescriptorStorage::aax_package_name_ptr)
                        .unwrap_or(ptr::null()),
                    package_manufacturer: descriptors
                        .first()
                        .map(ClapDescriptorStorage::vendor_ptr)
                        .unwrap_or(ptr::null()),
                    package_version: descriptors
                        .iter()
                        .find_map(ClapDescriptorStorage::aax_package_version)
                        .unwrap_or(0),
                    get_aax_info: Some(crate::abi::aax_get_info),
                    // Nova describes static AAX products only: a configuration callback
                    // would tell clap-wrapper that dynamic AAX configurations are supported.
                    can_apply_configuration: None,
                },
                registration,
            },
            aax_extensions_factory: AaxExtensionsFactoryState {
                factory: ClapPluginFactoryAaxExtensions {
                    get_extension: Some(crate::abi::aax_get_extension),
                },
                registration,
            },
            descriptors,
        }
    }
}

/// The storage for a plugin the factory can list. One whose descriptor can't be put into
/// C strings is left out, with an error in the log, so the binary's other plugins load.
fn listable(descriptor: nova_plugin_api::PluginDescriptor) -> Option<ClapDescriptorStorage> {
    ClapDescriptorStorage::new(descriptor)
        .inspect_err(|error| {
            log::error!(
                "plugin {:?} is left out of the CLAP factory: {error}",
                descriptor.id
            );
        })
        .ok()
}

// Factory callbacks receive only the factory pointer, so each state puts the C struct first
// and is recovered from it through `VtableState`.
#[repr(C)]
pub(crate) struct ClapFactoryState {
    pub factory: clap_plugin_factory,
    pub registration: &'static EntryRegistration,
}

#[repr(C)]
pub(crate) struct MainThreadHookState {
    pub hook: PluginMainThreadHook,
    pub registration: &'static EntryRegistration,
}

#[repr(C)]
pub(crate) struct Auv2FactoryState {
    pub factory: ClapPluginFactoryAsAuv2,
    pub registration: &'static EntryRegistration,
}

#[repr(C)]
pub(crate) struct Vst3FactoryState {
    pub factory: ClapPluginFactoryAsVst3,
    pub registration: &'static EntryRegistration,
    /// The VST3 IPluginCompatibility JSON, when any plugin replaces older classes.
    pub compatibility: Option<std::ffi::CString>,
}

#[repr(C)]
pub(crate) struct AaxFactoryState {
    pub factory: ClapPluginFactoryAsAax,
    pub registration: &'static EntryRegistration,
}

#[repr(C)]
pub(crate) struct AaxExtensionsFactoryState {
    pub factory: ClapPluginFactoryAaxExtensions,
    pub registration: &'static EntryRegistration,
}

/// A `#[repr(C)]` state whose first field is the C struct handed to the host, so the
/// host's pointer to that struct is also a pointer to the state.
///
/// # Safety
///
/// `Self` must be `#[repr(C)]` with a `Vtable` as its first field.
pub(crate) unsafe trait VtableState: Sized + 'static {
    type Vtable;

    /// The pointer to hand to the host.
    fn vtable_ptr(&'static self) -> *const c_void {
        (self as *const Self).cast()
    }

    /// The state behind a pointer from [`vtable_ptr`](Self::vtable_ptr).
    ///
    /// # Safety
    ///
    /// `vtable` must be null or a pointer [`vtable_ptr`](Self::vtable_ptr) returned.
    unsafe fn from_vtable(vtable: *const Self::Vtable) -> Option<&'static Self> {
        // SAFETY: guaranteed by the caller; the vtable is at offset 0 of `Self`.
        unsafe { vtable.cast::<Self>().as_ref() }
    }
}

// SAFETY: each state below is `#[repr(C)]` with the named vtable first.
unsafe impl VtableState for ClapFactoryState {
    type Vtable = clap_plugin_factory;
}
// SAFETY: as above.
unsafe impl VtableState for MainThreadHookState {
    type Vtable = PluginMainThreadHook;
}
// SAFETY: as above.
unsafe impl VtableState for Auv2FactoryState {
    type Vtable = ClapPluginFactoryAsAuv2;
}
// SAFETY: as above.
unsafe impl VtableState for Vst3FactoryState {
    type Vtable = ClapPluginFactoryAsVst3;
}
// SAFETY: as above.
unsafe impl VtableState for AaxFactoryState {
    type Vtable = ClapPluginFactoryAsAax;
}
// SAFETY: as above.
unsafe impl VtableState for AaxExtensionsFactoryState {
    type Vtable = ClapPluginFactoryAaxExtensions;
}
