use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::factory::preset_discovery::{
    CLAP_PRESET_DISCOVERY_FACTORY_ID, CLAP_PRESET_DISCOVERY_FACTORY_ID_COMPAT,
};
use clap_sys::host::clap_host;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::version::clap_version_is_compatible;
use nova_host_context::{HostContext, LoadedFormat};

use super::PluginInstanceState;
use super::ffi::{ffi_bool, ffi_ptr, ffi_u32, ffi_unit, four_char_code};
use crate::clap_wrapper_h::{
    CLAP_PLUGIN_FACTORY_AAX_EXTENSIONS, CLAP_PLUGIN_FACTORY_INFO_AAX,
    CLAP_PLUGIN_FACTORY_INFO_AUV2, CLAP_PLUGIN_FACTORY_INFO_VST3, CLAP_PLUGIN_FACTORY_INFO_VST3_V1,
    ClapPluginFactoryAaxExtensions, ClapPluginFactoryAsAax, ClapPluginFactoryAsAuv2,
    ClapPluginFactoryAsVst3, ClapPluginInfoAsAax, ClapPluginInfoAsAuv2, ClapPluginInfoAsVst3,
    PluginMainThreadHook, WRAC_PLUGIN_MAIN_THREAD_HOOK,
};
use crate::entry::EntryRegistration;
use crate::factory::{
    AaxExtensionsFactoryState, AaxFactoryState, Auv2FactoryState, ClapFactoryState,
    MainThreadHookState, Vst3FactoryState, VtableState,
};

/// # Safety
///
/// `host` must be null or a valid `clap_host`.
unsafe fn clap_host_name(host: *const clap_host) -> Option<String> {
    // SAFETY: guaranteed by the caller.
    let name = unsafe { host.as_ref() }?.name;
    if name.is_null() {
        return None;
    }
    Some(
        // SAFETY: a valid `clap_host`'s name is a NUL-terminated string.
        unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// `clap_entry.init`.
///
/// # Safety
///
/// `plugin_path` must be null or a NUL-terminated string valid for the call.
pub(crate) unsafe fn entry_init(
    registration: &'static EntryRegistration,
    plugin_path: *const c_char,
) -> bool {
    ffi_bool(|| {
        let plugin_path = if plugin_path.is_null() {
            Ok(None)
        } else {
            // SAFETY: guaranteed by the caller.
            unsafe { CStr::from_ptr(plugin_path) }.to_str().map(Some)
        };
        registration.init(plugin_path)
    })
}

/// `clap_entry.deinit`.
pub(crate) fn entry_deinit(registration: &'static EntryRegistration) {
    ffi_unit(|| registration.deinit())
}

/// `clap_entry.get_factory`. The returned pointer is into the registration's static
/// storage.
///
/// # Safety
///
/// `factory_id` must be null or a NUL-terminated string valid for the call.
pub(crate) unsafe fn entry_get_factory(
    registration: &'static EntryRegistration,
    factory_id: *const c_char,
) -> *const c_void {
    ffi_ptr(|| {
        if factory_id.is_null() {
            return ptr::null();
        }
        // SAFETY: checked non-null; NUL-terminated per the caller.
        let factory_id = unsafe { CStr::from_ptr(factory_id) };
        let storage = registration.storage();
        if factory_id == CLAP_PLUGIN_FACTORY_ID {
            storage.clap_factory.vtable_ptr()
        } else if (factory_id == CLAP_PRESET_DISCOVERY_FACTORY_ID
            || factory_id == CLAP_PRESET_DISCOVERY_FACTORY_ID_COMPAT)
            && super::preset_discovery::has_presets(registration)
        {
            registration
                .preset_factory
                .get_or_init(|| crate::abi::PresetFactoryState::new(registration))
                .factory_ptr()
        } else if factory_id == WRAC_PLUGIN_MAIN_THREAD_HOOK {
            storage.main_thread_hook.vtable_ptr()
        } else if factory_id == CLAP_PLUGIN_FACTORY_INFO_AUV2
            && storage
                .descriptors
                .iter()
                .any(|descriptor| descriptor.descriptor().auv2.is_some())
        {
            storage.auv2_factory.vtable_ptr()
        } else if (factory_id == CLAP_PLUGIN_FACTORY_INFO_VST3
            || factory_id == CLAP_PLUGIN_FACTORY_INFO_VST3_V1)
            && storage
                .descriptors
                .iter()
                .any(|descriptor| descriptor.descriptor().vst3.is_some())
        {
            storage.vst3_factory.vtable_ptr()
        } else if factory_id == CLAP_PLUGIN_FACTORY_INFO_AAX
            && storage
                .descriptors
                .iter()
                .any(|descriptor| descriptor.descriptor().aax.is_some())
        {
            storage.aax_factory.vtable_ptr()
        } else if factory_id == CLAP_PLUGIN_FACTORY_AAX_EXTENSIONS
            && storage
                .descriptors
                .iter()
                .any(|descriptor| descriptor.descriptor().aax.is_some())
        {
            storage.aax_extensions_factory.vtable_ptr()
        } else {
            ptr::null()
        }
    })
}

pub(crate) unsafe extern "C" fn main_thread_hook_attach(hook: *const PluginMainThreadHook) {
    ffi_unit(|| {
        // SAFETY: the host passes back the pointer `entry_get_factory` handed out.
        let Some(state) = (unsafe { MainThreadHookState::from_vtable(hook) }) else {
            log::warn!("main_thread_hook.attach: invalid hook pointer");
            return;
        };
        state.registration.entry().attach_main_thread();
    })
}

pub(crate) unsafe extern "C" fn main_thread_hook_detach(hook: *const PluginMainThreadHook) {
    ffi_unit(|| {
        // SAFETY: the host passes back the pointer `entry_get_factory` handed out.
        let Some(state) = (unsafe { MainThreadHookState::from_vtable(hook) }) else {
            log::warn!("main_thread_hook.detach: invalid hook pointer");
            return;
        };
        state.registration.entry().detach_main_thread();
    })
}

pub(crate) unsafe extern "C" fn aax_get_info(
    factory: *const ClapPluginFactoryAsAax,
    index: u32,
) -> *const ClapPluginInfoAsAax {
    ffi_ptr(|| {
        // SAFETY: the host passes back the pointer `entry_get_factory` handed out.
        let Some(AaxFactoryState { registration, .. }) =
            (unsafe { AaxFactoryState::from_vtable(factory) })
        else {
            log::warn!("aax.get_info: invalid factory pointer");
            return ptr::null();
        };
        let Some(descriptor) = registration.storage().descriptors.get(index as usize) else {
            log::warn!("aax.get_info: descriptor not found index={index}");
            return ptr::null();
        };
        descriptor.aax_info_ptr().unwrap_or(ptr::null())
    })
}

pub(crate) unsafe extern "C" fn aax_get_extension(
    factory: *const ClapPluginFactoryAaxExtensions,
    index: u32,
    extension_id: *const c_char,
) -> *const c_void {
    ffi_ptr(|| {
        // SAFETY: the host passes back the pointer `entry_get_factory` handed out.
        let Some(AaxExtensionsFactoryState { registration, .. }) =
            (unsafe { AaxExtensionsFactoryState::from_vtable(factory) })
        else {
            log::warn!("aax.get_extension: invalid factory pointer");
            return ptr::null();
        };
        if extension_id.is_null() {
            return ptr::null();
        }
        // SAFETY: the wrapper passes a NUL-terminated extension id.
        let id = unsafe { CStr::from_ptr(extension_id) };
        registration
            .storage()
            .descriptors
            .get(index as usize)
            .map_or(ptr::null(), |descriptor| descriptor.aax_extension_ptr(id))
    })
}

pub(crate) unsafe extern "C" fn vst3_get_info(
    factory: *const ClapPluginFactoryAsVst3,
    index: u32,
) -> *const ClapPluginInfoAsVst3 {
    ffi_ptr(|| {
        // SAFETY: the host passes back the pointer `entry_get_factory` handed out.
        let Some(Vst3FactoryState { registration, .. }) =
            (unsafe { Vst3FactoryState::from_vtable(factory) })
        else {
            log::warn!("vst3.get_info: invalid factory pointer");
            return ptr::null();
        };
        let Some(descriptor) = registration.storage().descriptors.get(index as usize) else {
            log::warn!("vst3.get_info: descriptor not found index={index}");
            return ptr::null();
        };
        descriptor.vst3_info_ptr().unwrap_or(ptr::null())
    })
}

pub(crate) unsafe extern "C" fn vst3_get_compatibility(
    factory: *const ClapPluginFactoryAsVst3,
) -> *const std::ffi::c_char {
    ffi_ptr(|| {
        // SAFETY: the host passes back the pointer `entry_get_factory` handed out.
        unsafe { Vst3FactoryState::from_vtable(factory) }
            .and_then(|state| state.compatibility.as_ref())
            .map_or(ptr::null(), |json| json.as_ptr())
    })
}

pub(crate) unsafe extern "C" fn auv2_get_info(
    factory: *const ClapPluginFactoryAsAuv2,
    index: u32,
    info: *mut ClapPluginInfoAsAuv2,
) -> bool {
    ffi_bool(|| {
        if info.is_null() {
            log::warn!("auv2.get_info: null info pointer index={index}");
            return false;
        }

        // SAFETY: the host passes back the pointer `entry_get_factory` handed out.
        let Some(Auv2FactoryState { registration, .. }) =
            (unsafe { Auv2FactoryState::from_vtable(factory) })
        else {
            log::warn!("auv2.get_info: invalid factory pointer");
            return false;
        };
        let Some(descriptor) = registration.storage().descriptors.get(index as usize) else {
            log::warn!("auv2.get_info: descriptor not found index={index}");
            return false;
        };
        let Some(auv2) = descriptor.descriptor().auv2 else {
            log::warn!("auv2.get_info: descriptor has no AUv2 info index={index}");
            return false;
        };

        // SAFETY: checked non-null above; the wrapper's info struct to fill.
        unsafe {
            (*info).au_type = four_char_code(auv2.plugin_type);
            (*info).au_subt = four_char_code(auv2.plugin_subtype);
        }
        true
    })
}

pub(crate) unsafe extern "C" fn factory_get_plugin_count(
    factory: *const clap_plugin_factory,
) -> u32 {
    // Inside ffi_u32: building the descriptors runs product code, and a
    // panic must not unwind into (and abort) the host.
    ffi_u32(|| {
        // SAFETY: the host passes back the pointer `entry_get_factory` handed out.
        let Some(state) = (unsafe { ClapFactoryState::from_vtable(factory) }) else {
            log::warn!("factory.get_plugin_count: invalid factory pointer");
            return 0;
        };
        state.registration.storage().descriptors.len() as u32
    })
}

pub(crate) unsafe extern "C" fn factory_get_plugin_descriptor(
    factory: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    ffi_ptr(|| {
        // SAFETY: the host passes back the pointer `entry_get_factory` handed out.
        let Some(state) = (unsafe { ClapFactoryState::from_vtable(factory) }) else {
            log::warn!("factory.get_plugin_descriptor: invalid factory pointer");
            return ptr::null();
        };
        let Some(descriptor) = state.registration.storage().descriptors.get(index as usize) else {
            log::warn!("factory.get_plugin_descriptor: invalid index={index}");
            return ptr::null();
        };
        descriptor.clap_descriptor()
    })
}

pub(crate) unsafe extern "C" fn factory_create_plugin(
    factory: *const clap_plugin_factory,
    host: *const clap_host,
    plugin_id: *const c_char,
) -> *const clap_plugin {
    ffi_ptr(|| {
        if host.is_null() || plugin_id.is_null() {
            log::warn!(
                "factory.create_plugin: invalid arguments host_is_null={} plugin_id_is_null={}",
                host.is_null(),
                plugin_id.is_null()
            );
            return ptr::null();
        }
        // SAFETY: checked non-null; the host's `clap_host`, valid for the plugin's life.
        if !clap_version_is_compatible(unsafe { (*host).clap_version }) {
            log::warn!("factory.create_plugin: incompatible CLAP version");
            return ptr::null();
        }

        // SAFETY: the host passes back the pointer `entry_get_factory` handed out.
        let Some(factory_state) = (unsafe { ClapFactoryState::from_vtable(factory) }) else {
            log::warn!("factory.create_plugin: invalid factory pointer");
            return ptr::null();
        };
        let registration = factory_state.registration;
        // SAFETY: checked non-null; CLAP passes a NUL-terminated plugin id.
        let plugin_id = match unsafe { CStr::from_ptr(plugin_id) }.to_str() {
            Ok(plugin_id) => plugin_id,
            Err(error) => {
                log::warn!("factory.create_plugin: invalid UTF-8 plugin id: {error}");
                return ptr::null();
            }
        };
        let storage = registration.storage();
        let Some(descriptor_index) = storage
            .descriptors
            .iter()
            .position(|descriptor| descriptor.descriptor().id == plugin_id)
        else {
            log::warn!("factory.create_plugin: requested unknown plugin id");
            return ptr::null();
        };

        // SAFETY: the host's `clap_host` (checked non-null above).
        let clap_host_name = unsafe { clap_host_name(host) };
        let (host_context, au_host_identifier) =
            HostContext::detect_current(clap_host_name.as_deref());
        // The VST3, AU v2 and AAX wrappers drive the entry's main-thread hook themselves
        // (`main_thread_hook_attach`). Everywhere else the instance's own life is the
        // main-thread lifetime. Decided from the host's name: CLAP allows no question to
        // the host before `plugin.init`.
        let attach_in_adapter = host_context.plugin_format == LoadedFormat::Clap;
        if attach_in_adapter {
            registration.entry().attach_main_thread();
        }

        let Some(instance) = PluginInstanceState::new(
            registration,
            descriptor_index,
            host,
            clap_host_name,
            host_context,
            au_host_identifier,
            attach_in_adapter,
        ) else {
            if attach_in_adapter {
                registration.entry().detach_main_thread();
            }
            log::warn!("factory.create_plugin: failed to allocate plugin instance state");
            return ptr::null();
        };
        registration.runtime().retain_instance();
        // Owned by the host from here; `plugin_destroy` reclaims it.
        instance.into_host()
    })
}
