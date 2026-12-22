use std::ffi::{CStr, c_char};

use clap_sys::color::clap_color;
use clap_sys::ext::param_indication::{
    CLAP_PARAM_INDICATION_AUTOMATION_OVERRIDING, CLAP_PARAM_INDICATION_AUTOMATION_PLAYING,
    CLAP_PARAM_INDICATION_AUTOMATION_PRESENT, CLAP_PARAM_INDICATION_AUTOMATION_RECORDING,
    clap_plugin_param_indication,
};
use clap_sys::id::clap_id;
use clap_sys::plugin::clap_plugin;

use super::ffi::ffi_unit;
use super::{PluginInstanceState, Via};
use nova_plugin_api::{ParamAutomation, PluginParamIndicationExtension};

pub(super) static PARAM_INDICATION: clap_plugin_param_indication = clap_plugin_param_indication {
    set_mapping: Some(set_mapping),
    set_automation: Some(set_automation),
};

/// The plugin's param-indication capability, for `callback`.
///
/// # Safety
///
/// As [`PluginInstanceState::from_plugin`].
unsafe fn extension<'a>(
    plugin: *const clap_plugin,
    callback: &str,
) -> Option<&'a dyn PluginParamIndicationExtension> {
    // SAFETY: guaranteed by the caller.
    unsafe {
        PluginInstanceState::extension(plugin, callback, Via::MainThread, |runtime| {
            runtime.param_indication.as_ref()
        })
    }
    .map(|(_, extension)| extension)
}

/// # Safety
///
/// `color` must be null or a `clap_color` valid for the call.
unsafe fn color(color: *const clap_color) -> Option<[u8; 4]> {
    // SAFETY: guaranteed by the caller.
    unsafe { color.as_ref() }.map(|c| [c.red, c.green, c.blue, c.alpha])
}

/// The host's text, `None` for null or empty.
///
/// # Safety
///
/// `text` must be null or a NUL-terminated string valid for the call.
unsafe fn text(text: *const c_char) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: non-null and NUL-terminated per the caller.
    let text = unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned();
    (!text.is_empty()).then_some(text)
}

unsafe extern "C" fn set_mapping(
    plugin: *const clap_plugin,
    param_id: clap_id,
    has_mapping: bool,
    mapping_color: *const clap_color,
    label: *const c_char,
    description: *const c_char,
) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(extension) = (unsafe { extension(plugin, "param_indication.set_mapping") }) else {
            return;
        };
        // SAFETY: the host's colour and strings for the call, each of which may be null.
        let (color, label, description) =
            unsafe { (color(mapping_color), text(label), text(description)) };
        extension.set_mapping(param_id, has_mapping, color, label, description);
    })
}

unsafe extern "C" fn set_automation(
    plugin: *const clap_plugin,
    param_id: clap_id,
    automation_state: u32,
    automation_color: *const clap_color,
) {
    ffi_unit(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some(extension) = (unsafe { extension(plugin, "param_indication.set_automation") })
        else {
            return;
        };
        let state = match automation_state {
            CLAP_PARAM_INDICATION_AUTOMATION_PRESENT => ParamAutomation::Present,
            CLAP_PARAM_INDICATION_AUTOMATION_PLAYING => ParamAutomation::Playing,
            CLAP_PARAM_INDICATION_AUTOMATION_RECORDING => ParamAutomation::Recording,
            CLAP_PARAM_INDICATION_AUTOMATION_OVERRIDING => ParamAutomation::Overriding,
            _ => ParamAutomation::None,
        };
        // SAFETY: the host's colour for the call, or null.
        let color = unsafe { color(automation_color) };
        extension.set_automation(param_id, state, color);
    })
}
