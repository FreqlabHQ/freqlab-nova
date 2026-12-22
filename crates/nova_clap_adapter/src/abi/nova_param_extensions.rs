//! Nova's own parameter extensions, which clap-wrapper asks for where VST3, AU and AAX
//! want what CLAP cannot carry: shorter names, roles, extra flags, response curves, the
//! control under a point and the VST3 ID remap. The ABI is `crate::nova_h`.

use std::ffi::{CStr, c_char};

use clap_sys::id::clap_id;
use clap_sys::plugin::clap_plugin;

use super::ffi::{ffi_bool, write_c_str_buffer};
use super::{PluginInstanceState, Via};
use crate::nova_h::{
    NovaPluginParamAtPoint, NovaPluginParamInfo, NovaPluginParamRoles, NovaPluginParamShortNames,
    NovaPluginResponseCurve, NovaPluginVst3ParamRemap, PARAM_INFO_HIDE_IN_GENERIC_UI,
    PARAM_INFO_INVERTED, PARAM_INFO_META, PARAM_INFO_REVERSED,
};
use nova_plugin_api::{ParamFlags, ParamRole};

pub(super) static VST3_REMAP: NovaPluginVst3ParamRemap = NovaPluginVst3ParamRemap {
    remap: Some(vst3_remap),
};

/// One map for every class the plugin replaces (plugin.toml `vst3_old_ids`), so the class
/// the host names isn't consulted.
unsafe extern "C" fn vst3_remap(
    plugin: *const clap_plugin,
    _class_id: *const u8,
    old_id: u32,
    new_id: *mut clap_id,
) -> bool {
    ffi_bool(|| {
        if new_id.is_null() {
            log::warn!("vst3_param_remap.remap: null output pointer");
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "vst3_param_remap.remap", Via::MainThread)
        }) else {
            return false;
        };
        let Some(id) = runtime.parameters.param_for_vst3_old_id(old_id) else {
            return false;
        };
        // SAFETY: checked non-null above; the wrapper's `clap_id` to fill.
        unsafe { *new_id = id };
        true
    })
}
pub(super) static PARAM_AT_POINT_EXTENSION: NovaPluginParamAtPoint = NovaPluginParamAtPoint {
    get: Some(param_at_point_get),
};

unsafe extern "C" fn param_at_point_get(
    plugin: *const clap_plugin,
    x: i32,
    y: i32,
    param_id: *mut clap_id,
) -> bool {
    ffi_bool(|| {
        if param_id.is_null() {
            log::warn!("param_at_point.get: null output pointer");
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "param_at_point.get", Via::MainThread)
        }) else {
            return false;
        };
        let Some(id) = runtime.parameters.param_at_point(x, y) else {
            return false;
        };
        // SAFETY: checked non-null above; the wrapper's `clap_id` to fill.
        unsafe { *param_id = id };
        true
    })
}

pub(super) static PARAM_INFO_EXTENSION: NovaPluginParamInfo = NovaPluginParamInfo {
    get_flags: Some(param_info_get_flags),
};

/// The `PARAM_INFO_*` flags of a parameter: what CLAP's param info has no field for.
fn nova_param_info_flags(flags: ParamFlags) -> u32 {
    [
        (flags.is_meta, PARAM_INFO_META),
        (flags.is_inverted, PARAM_INFO_INVERTED),
        (flags.hide_in_generic_ui, PARAM_INFO_HIDE_IN_GENERIC_UI),
        (flags.is_reversed, PARAM_INFO_REVERSED),
    ]
    .into_iter()
    .filter(|&(set, _)| set)
    .fold(0, |bits, (_, bit)| bits | bit)
}

unsafe extern "C" fn param_info_get_flags(
    plugin: *const clap_plugin,
    param_id: clap_id,
    flags: *mut u32,
) -> bool {
    ffi_bool(|| {
        if flags.is_null() {
            log::warn!("param_info.get_flags: null output pointer");
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "param_info.get_flags", Via::MainThread)
        }) else {
            return false;
        };
        let Some(info) = runtime.parameters.get_info_by_id(param_id) else {
            return false;
        };
        // SAFETY: checked non-null; the wrapper's `uint32_t` to fill.
        unsafe { *flags = nova_param_info_flags(info.flags) };
        true
    })
}

/// `x` and `y` may be the same array or overlap: the inputs are copied before any output
/// is written.
pub(super) static RESPONSE: NovaPluginResponseCurve = NovaPluginResponseCurve {
    evaluate: Some(response_evaluate),
};

unsafe extern "C" fn response_evaluate(
    plugin: *const clap_plugin,
    kind: u32,
    x: *const f32,
    y: *mut f32,
    count: u32,
) -> bool {
    ffi_bool(|| {
        if x.is_null() || y.is_null() || count == 0 {
            log::warn!("response_curve.evaluate: null array or zero count");
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "response_curve.evaluate", Via::MainThread)
        }) else {
            return false;
        };
        // SAFETY: the caller's `count` readable x values (checked non-null).
        let inputs = unsafe { read_curve_inputs(x, count as usize) };
        // SAFETY: the caller's `count` writable y slots (checked non-null). `inputs` is a
        // copy, so no reference into the caller's memory is live but this one, whether or
        // not the two arrays overlap.
        let outputs = unsafe { std::slice::from_raw_parts_mut(y, count as usize) };
        runtime.parameters.response_curve(kind, &inputs, outputs)
    })
}

/// Copies the curve's x values out of the caller's array. `nova.h` does not promise that
/// the x and y arrays are distinct, and the AAX wrapper passes on whatever two buffers its
/// host gave it, so a shared `&[f32]` over x could not soundly coexist with `&mut [f32]`
/// over y.
///
/// # Safety
///
/// `x` must be readable for `count` values.
unsafe fn read_curve_inputs(x: *const f32, count: usize) -> Vec<f32> {
    // SAFETY: guaranteed by the caller; the slice is dropped before this returns.
    unsafe { std::slice::from_raw_parts(x, count) }.to_vec()
}

pub(super) static SHORT_NAMES: NovaPluginParamShortNames = NovaPluginParamShortNames {
    get: Some(short_name_get),
};

pub(super) static ROLES: NovaPluginParamRoles = NovaPluginParamRoles {
    find: Some(role_find),
};

unsafe extern "C" fn short_name_get(
    plugin: *const clap_plugin,
    param_id: clap_id,
    max_chars: u32,
    name: *mut c_char,
    name_capacity: u32,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "param_short_names.get", Via::MainThread)
        }) else {
            return false;
        };
        let Some(short) = runtime.parameters.short_name(param_id, max_chars as usize) else {
            return false;
        };
        // Writing a prefix would break the length promise for multi-byte text.
        if name.is_null() || short.len() >= name_capacity as usize {
            log::warn!("param_short_names.get: no room for the name param_id={param_id}");
            return false;
        }
        // SAFETY: checked non-null; the wrapper gives `name` room for `name_capacity` bytes.
        unsafe { write_c_str_buffer(name, name_capacity, &short) }
    })
}

unsafe extern "C" fn role_find(
    plugin: *const clap_plugin,
    role: *const c_char,
    param_id: *mut clap_id,
) -> bool {
    ffi_bool(|| {
        if role.is_null() || param_id.is_null() {
            log::warn!("param_roles.find: null pointer");
            return false;
        }
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((_, runtime)) = (unsafe {
            PluginInstanceState::initialized(plugin, "param_roles.find", Via::MainThread)
        }) else {
            return false;
        };
        // SAFETY: checked non-null; a NUL-terminated role name from `nova.h`.
        let Ok(role) = unsafe { CStr::from_ptr(role) }.to_str() else {
            return false;
        };
        let Some(id) =
            ParamRole::from_name(role).and_then(|role| runtime.parameters.param_for_role(role))
        else {
            return false;
        };
        // SAFETY: checked non-null above; the wrapper's `clap_id` to fill.
        unsafe { *param_id = id };
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_inputs_are_copied_so_the_output_may_be_the_same_array() {
        // In place: the host hands one buffer as both x and y.
        let mut shared = [1.0_f32, 2.0, 3.0];
        let pointer = shared.as_mut_ptr();
        // SAFETY: `pointer` is readable and writable for three values, and the copy is
        // finished before the mutable slice is made.
        let (inputs, outputs) = unsafe {
            (
                read_curve_inputs(pointer, 3),
                std::slice::from_raw_parts_mut(pointer, 3),
            )
        };
        for (output, input) in outputs.iter_mut().zip(&inputs) {
            *output = input * 10.0;
        }
        assert_eq!(shared, [10.0, 20.0, 30.0]);
    }
}
