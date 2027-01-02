//! Nova's extensions for clap-wrapper's AU build, so it reports what Nova's own AU backend
//! does: the parameters' release order and AU units, the key names file, the plugin's own
//! user presets as `.aupreset` files name them, and the device's audio workgroup. The ABI is
//! `crate::nova_h`; the AU answers themselves are `nova_format_runtime`'s, shared with the
//! native backend.

use std::ffi::{CStr, CString, c_char, c_void};

use clap_sys::factory::preset_discovery::CLAP_PRESET_DISCOVERY_LOCATION_FILE;
use clap_sys::id::clap_id;
use clap_sys::plugin::clap_plugin;
use nova_format_runtime::au_param;

use super::ffi::{ffi_bool, ffi_u32, ffi_unit, write_c_str_buffer};
use super::{PluginInstanceState, PluginRuntime, Via};
use crate::nova_h::{
    NovaPluginAuParamUnit, NovaPluginAudioWorkgroup, NovaPluginMidnam, NovaPluginParamReleaseOrder,
    NovaPluginUserPresetFile,
};

pub(super) static RELEASE_ORDER: NovaPluginParamReleaseOrder = NovaPluginParamReleaseOrder {
    get: Some(release_order_get),
};

/// Offered to a plugin that records a release order (`params.lock`).
pub(super) fn has_release_order(runtime: &PluginRuntime) -> bool {
    !runtime.parameters.release_order().is_empty()
}

unsafe extern "C" fn release_order_get(
    plugin: *const clap_plugin,
    ids: *mut clap_id,
    capacity: u32,
) -> u32 {
    ffi_u32(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "param_release_order.get", Via::MainThread)
        }) else {
            return 0;
        };
        let order = runtime.parameters.release_order();
        if !ids.is_null() {
            for (at, &id) in order.iter().take(capacity as usize).enumerate() {
                // SAFETY: the caller gives `ids` room for `capacity` IDs.
                unsafe { ids.add(at).write(id) };
            }
        }
        order.len() as u32
    })
}

pub(super) static AU_PARAM_UNIT: NovaPluginAuParamUnit = NovaPluginAuParamUnit {
    get: Some(au_param_unit_get),
};

unsafe extern "C" fn au_param_unit_get(
    plugin: *const clap_plugin,
    param_id: clap_id,
    unit: *mut u32,
    display_flags: *mut u32,
    unit_name: *mut c_char,
    unit_name_capacity: u32,
) -> bool {
    ffi_bool(|| {
        if unit.is_null() || display_flags.is_null() {
            log::warn!("au_param_unit.get: null output pointer");
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "au_param_unit.get", Via::MainThread)
        }) else {
            return false;
        };
        let Some(info) = runtime.parameters.get_info_by_id(param_id) else {
            return false;
        };
        let is_meter = runtime.parameters.meter(param_id).is_some();
        let (au_unit, flags) =
            au_param::unit_and_display(&info, is_meter, runtime.parameters.display_curve(param_id));
        // SAFETY: checked non-null; the wrapper's values to fill.
        unsafe {
            *unit = au_unit;
            *display_flags = flags;
        }
        if !unit_name.is_null() && unit_name_capacity > 0 {
            let name = au_param::unit_name(&info).unwrap_or_default();
            // SAFETY: the wrapper gives `unit_name` room for `unit_name_capacity` bytes.
            unsafe { write_c_str_buffer(unit_name, unit_name_capacity, name) };
        }
        true
    })
}

pub(super) static MIDNAM: NovaPluginMidnam = NovaPluginMidnam {
    write: Some(midnam_write),
};

/// Offered to a plugin with note names, as the native AU answers `MIDIXMLNames`.
pub(super) fn has_note_names(runtime: &PluginRuntime) -> bool {
    runtime.note_name.is_some()
}

unsafe extern "C" fn midnam_write(
    plugin: *const clap_plugin,
    path: *mut c_char,
    path_capacity: u32,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((instance, runtime)) =
            (unsafe { PluginInstanceState::initialized(plugin, "midnam.write", Via::MainThread) })
        else {
            return false;
        };
        let Some(names) = runtime.note_name.as_ref() else {
            return false;
        };
        let Some(descriptor) = instance.descriptor() else {
            return false;
        };
        let Some(file) = nova_format_runtime::midnam::write(
            descriptor.id,
            names.names(),
            descriptor.vendor,
            descriptor.name,
        ) else {
            return false;
        };
        let Some(file) = file.to_str() else {
            log::warn!("midnam.write: {} isn't UTF-8", file.display());
            return false;
        };
        if file.len() >= path_capacity as usize {
            log::warn!("midnam.write: no room for the path {file}");
            return false;
        }
        // SAFETY: the wrapper gives `path` room for `path_capacity` bytes.
        unsafe { write_c_str_buffer(path, path_capacity, file) }
    })
}

pub(super) static USER_PRESET_FILE: NovaPluginUserPresetFile = NovaPluginUserPresetFile {
    load: Some(user_preset_file_load),
};

unsafe extern "C" fn user_preset_file_load(
    plugin: *const clap_plugin,
    file_name: *const c_char,
) -> bool {
    ffi_bool(|| {
        if file_name.is_null() {
            log::warn!("user_preset_file.load: null file name");
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, loader)) = (unsafe {
            PluginInstanceState::extension(
                plugin,
                "user_preset_file.load",
                Via::MainThread,
                |runtime| runtime.preset_load.as_ref(),
            )
        }) else {
            return false;
        };
        // SAFETY: checked non-null; a NUL-terminated name from the wrapper.
        let file = unsafe { CStr::from_ptr(file_name) }.to_string_lossy();
        let presets = loader.user_presets();
        let Some(preset) = nova_format_runtime::user_presets::user_preset_by_file(&presets, &file)
        else {
            log::warn!("user_preset_file.load: no user preset {file:?} to load");
            return false;
        };
        let Some(path) = preset
            .path
            .to_str()
            .and_then(|path| CString::new(path).ok())
        else {
            log::warn!(
                "user_preset_file.load: {:?} isn't a path the plugin takes",
                preset.path
            );
            return false;
        };
        // The same load a host's preset browser makes, errors reported to it alike.
        //
        // SAFETY: this callback's own plugin, on its thread; `path` lives for the call.
        unsafe {
            super::preset_discovery::PRESET_LOAD
                .from_location
                .is_some_and(|load| {
                    load(
                        plugin,
                        CLAP_PRESET_DISCOVERY_LOCATION_FILE,
                        path.as_ptr(),
                        std::ptr::null(),
                    )
                })
        }
    })
}

pub(super) static AUDIO_WORKGROUP: NovaPluginAudioWorkgroup = NovaPluginAudioWorkgroup {
    changed: Some(audio_workgroup_changed),
};

unsafe extern "C" fn audio_workgroup_changed(plugin: *const clap_plugin, workgroup: *mut c_void) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let extension = unsafe {
            PluginInstanceState::extension(
                plugin,
                "audio_workgroup.changed",
                Via::Realtime,
                |runtime| runtime.audio_workgroup.as_ref(),
            )
        };
        let Some((_, extension)) = extension else {
            return;
        };
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        // SAFETY: the wrapper passes null or a live `os_workgroup_t`; the plugin's copy is
        // retained here.
        let workgroup = unsafe { nova_plugin_api::AudioWorkgroup::retain_raw(workgroup) };
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let workgroup = {
            let _ = workgroup;
            None
        };
        extension.workgroup_changed(workgroup);
    })
}
