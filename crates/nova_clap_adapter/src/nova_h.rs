//! The Rust mirror of `clapwrapper/nova.h` (`vendor/clap_wrapper_builder/clap-wrapper/
//! include/clapwrapper/nova.h`): the extensions clap-wrapper's VST3, AU and AAX builds ask
//! a Nova plugin for where their format wants what CLAP cannot carry, and the one host
//! extension they offer back.
//!
//! Every ID, flag and struct of the header is here and nowhere else in the crate. The test
//! below reads the header and fails when the two drift apart.

use std::ffi::{CStr, c_char};

use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::clap_plugin;

pub(crate) const PLUGIN_PARAM_SHORT_NAMES: &CStr = c"com.freqlab.nova.param-short-names/1";

/// `nova_plugin_param_short_names_t`: `get(plugin, param_id, max_chars, name,
/// name_capacity)` writes the longest of the parameter's names of at most `max_chars`
/// characters; false, writing nothing, when none fits. `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginParamShortNames {
    pub(crate) get:
        Option<unsafe extern "C" fn(*const clap_plugin, clap_id, u32, *mut c_char, u32) -> bool>,
}

pub(crate) const PLUGIN_PARAM_ROLES: &CStr = c"com.freqlab.nova.param-roles/1";

/// `nova_plugin_param_roles_t`: `find(plugin, role, &param_id)` writes the ID of the
/// parameter with `role` (a `NOVA_PARAM_ROLE_*` name, `ParamRole::from_name` on this
/// side); false when the plugin has none. `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginParamRoles {
    pub(crate) find:
        Option<unsafe extern "C" fn(*const clap_plugin, *const c_char, *mut clap_id) -> bool>,
}

pub(crate) const PLUGIN_AUDIO_PORTS_DEFAULT_ACTIVE: &CStr =
    c"com.freqlab.nova.audio-ports-default-active/1";

/// `nova_plugin_audio_ports_default_active_t`: `is_default_active(plugin, is_input, index)`
/// is false when the port should start switched off in a host that keeps a per-bus switch
/// (VST3 `BusInfo::kDefaultActive`). `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginAudioPortsDefaultActive {
    pub(crate) is_default_active:
        Option<unsafe extern "C" fn(*const clap_plugin, bool, u32) -> bool>,
}

pub(crate) const PLUGIN_PARAM_INFO: &CStr = c"com.freqlab.nova.param-info/1";

/// Changing the parameter changes other parameters.
pub(crate) const PARAM_INFO_META: u32 = 1 << 0;
/// Drawn from maximum to minimum.
pub(crate) const PARAM_INFO_INVERTED: u32 = 1 << 1;
/// Left out of generic editors.
pub(crate) const PARAM_INFO_HIDE_IN_GENERIC_UI: u32 = 1 << 2;
/// The host value already runs from maximum to minimum.
pub(crate) const PARAM_INFO_REVERSED: u32 = 1 << 3;

/// `nova_plugin_param_info_t`: `get_flags(plugin, param_id, &flags)` writes the
/// parameter's `PARAM_INFO_*` flags; false for an unknown parameter. `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginParamInfo {
    pub(crate) get_flags:
        Option<unsafe extern "C" fn(*const clap_plugin, clap_id, *mut u32) -> bool>,
}

pub(crate) const PLUGIN_RESPONSE_CURVE: &CStr = c"com.freqlab.nova.response-curve/1";

/// `nova_plugin_response_curve_t`: `evaluate(plugin, kind, x, y, count)` fills `y[i]`
/// with the response at `x[i]` and returns false when the plugin has no curve of `kind`.
/// `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginResponseCurve {
    pub(crate) evaluate:
        Option<unsafe extern "C" fn(*const clap_plugin, u32, *const f32, *mut f32, u32) -> bool>,
}

pub(crate) const PLUGIN_VST3_PARAM_REMAP: &CStr = c"com.freqlab.nova.vst3-param-remap/1";

/// `nova_plugin_vst3_param_remap_t`: `remap(plugin, class_id, old_id, &new_id)` writes
/// the ID of the parameter that takes over parameter `old_id` of the VST3 class
/// `class_id` (16 bytes); false when none does. `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginVst3ParamRemap {
    pub(crate) remap:
        Option<unsafe extern "C" fn(*const clap_plugin, *const u8, u32, *mut clap_id) -> bool>,
}

pub(crate) const PLUGIN_AUTOMATION_STATE: &CStr = c"com.freqlab.nova.automation-state/1";

/// The host plays automation back (VST3 `kReadState`).
pub(crate) const AUTOMATION_READ: u32 = 1 << 0;
/// The host records parameter edits as automation (VST3 `kWriteState`).
pub(crate) const AUTOMATION_WRITE: u32 = 1 << 1;

/// `nova_plugin_automation_state_t`: `set(plugin, state)` reports the host's automation
/// mode, a combination of [`AUTOMATION_READ`] and [`AUTOMATION_WRITE`]. `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginAutomationState {
    pub(crate) set: Option<unsafe extern "C" fn(*const clap_plugin, u32)>,
}

pub(crate) const PLUGIN_PARAM_AT_POINT: &CStr = c"com.freqlab.nova.param-at-point/1";

/// `nova_plugin_param_at_point_t`: `get(plugin, x, y, &param_id)` writes the ID of the
/// parameter whose editor control is at `(x, y)`; false when there is none.
/// `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginParamAtPoint {
    pub(crate) get:
        Option<unsafe extern "C" fn(*const clap_plugin, i32, i32, *mut clap_id) -> bool>,
}

pub(crate) const HOST_PARAM_CONTROL_CLICK: &CStr = c"com.freqlab.nova.host-param-control-click/1";

/// The click came from the secondary (right) mouse button.
pub(crate) const CONTROL_CLICK_SECONDARY: u32 = 1 << 0;

/// `nova_host_param_control_click_t`: `mouse_down(host, param_id, flags)` offers the
/// host a click on a parameter's control (Pro Tools' automation menu and lane, through
/// AAX `HandleParameterMouseDown`); true when the host took it. `[main-thread]`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NovaHostParamControlClick {
    pub(crate) mouse_down: Option<unsafe extern "C" fn(*const clap_host, clap_id, u32) -> bool>,
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use nova_plugin_api::ParamRole;

    use super::*;

    const HEADER: &str = include_str!(
        "../../../vendor/clap_wrapper_builder/clap-wrapper/include/clapwrapper/nova.h"
    );

    /// The header with comments removed and whitespace runs collapsed, so a declaration
    /// reads the same however clang-format wrapped it.
    fn declarations() -> String {
        let code: String = HEADER
            .lines()
            .map(|line| line.split("//").next().unwrap_or_default())
            .collect::<Vec<_>>()
            .join(" ");
        code.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Every `static const CLAP_CONSTEXPR char NAME[] = "value";` of the header.
    fn strings(declarations: &str) -> BTreeMap<&str, &str> {
        declarations
            .split("static const CLAP_CONSTEXPR char ")
            .skip(1)
            .map(|rest| {
                let (name, rest) = rest.split_once("[] = \"").expect("a string constant");
                let (value, _) = rest.split_once('"').expect("a closing quote");
                (name, value)
            })
            .collect()
    }

    /// Every `NAME = 1 << n` enumerator of the header, as its value.
    fn flags(declarations: &str) -> BTreeMap<&str, u32> {
        declarations
            .split(['{', ',', '}'])
            .filter_map(|item| item.trim().split_once(" = 1 << "))
            .map(|(name, shift)| (name, 1 << shift.trim().parse::<u32>().expect("a shift")))
            .collect()
    }

    /// The parameter types of `callback` in `struct`, as the header spells them.
    fn callback(declarations: &str, name: &str, callback: &str) -> String {
        let body = declarations
            .split_once(&format!("typedef struct {name} {{"))
            .and_then(|(_, rest)| rest.split_once(&format!("}} {name}_t;")))
            .unwrap_or_else(|| panic!("nova.h has no struct {name}"))
            .0;
        assert_eq!(
            body.matches("(CLAP_ABI *").count(),
            1,
            "{name} has one callback, as its mirror does"
        );
        let (result, rest) = body
            .split_once(&format!("(CLAP_ABI *{callback})("))
            .unwrap_or_else(|| panic!("{name} has no callback {callback}"));
        let (parameters, _) = rest.split_once(");").expect("a parameter list");
        format!("{}({parameters})", result.trim())
    }

    #[test]
    fn the_extension_ids_are_the_headers() {
        let declarations = declarations();
        let mirrored = BTreeMap::from([
            ("NOVA_PLUGIN_PARAM_SHORT_NAMES", PLUGIN_PARAM_SHORT_NAMES),
            ("NOVA_PLUGIN_PARAM_ROLES", PLUGIN_PARAM_ROLES),
            (
                "NOVA_PLUGIN_AUDIO_PORTS_DEFAULT_ACTIVE",
                PLUGIN_AUDIO_PORTS_DEFAULT_ACTIVE,
            ),
            ("NOVA_PLUGIN_PARAM_INFO", PLUGIN_PARAM_INFO),
            ("NOVA_PLUGIN_RESPONSE_CURVE", PLUGIN_RESPONSE_CURVE),
            ("NOVA_PLUGIN_VST3_PARAM_REMAP", PLUGIN_VST3_PARAM_REMAP),
            ("NOVA_PLUGIN_AUTOMATION_STATE", PLUGIN_AUTOMATION_STATE),
            ("NOVA_PLUGIN_PARAM_AT_POINT", PLUGIN_PARAM_AT_POINT),
            ("NOVA_HOST_PARAM_CONTROL_CLICK", HOST_PARAM_CONTROL_CLICK),
        ]);
        let in_header: BTreeMap<&str, &str> = strings(&declarations)
            .into_iter()
            .filter(|(name, _)| !name.starts_with("NOVA_PARAM_ROLE_"))
            .collect();
        let mirrored: BTreeMap<&str, &str> = mirrored
            .into_iter()
            .map(|(name, id)| (name, id.to_str().unwrap()))
            .collect();
        // Both ways: an extension added to the header needs its mirror here.
        assert_eq!(in_header, mirrored);
    }

    #[test]
    fn every_role_the_header_names_is_one_the_core_knows() {
        let declarations = declarations();
        let roles: Vec<&str> = strings(&declarations)
            .into_iter()
            .filter(|(name, _)| name.starts_with("NOVA_PARAM_ROLE_"))
            .map(|(_, role)| role)
            .collect();
        assert_eq!(roles.len(), 4);
        for role in roles {
            assert!(ParamRole::from_name(role).is_some(), "{role}");
        }
    }

    #[test]
    fn the_flags_are_the_headers() {
        let mirrored = BTreeMap::from([
            ("NOVA_PARAM_INFO_META", PARAM_INFO_META),
            ("NOVA_PARAM_INFO_INVERTED", PARAM_INFO_INVERTED),
            (
                "NOVA_PARAM_INFO_HIDE_IN_GENERIC_UI",
                PARAM_INFO_HIDE_IN_GENERIC_UI,
            ),
            ("NOVA_PARAM_INFO_REVERSED", PARAM_INFO_REVERSED),
            ("NOVA_AUTOMATION_READ", AUTOMATION_READ),
            ("NOVA_AUTOMATION_WRITE", AUTOMATION_WRITE),
            ("NOVA_CONTROL_CLICK_SECONDARY", CONTROL_CLICK_SECONDARY),
        ]);
        assert_eq!(flags(&declarations()), mirrored);
    }

    #[test]
    fn each_struct_has_the_headers_one_callback() {
        let declarations = declarations();
        let signature = |name, field| callback(&declarations, name, field);
        // Each mirror is one function pointer whose Rust signature was written against the
        // C one quoted here: a change to the header fails this test at the struct to revisit.
        assert_eq!(size_of::<NovaPluginParamShortNames>(), size_of::<usize>());
        assert_eq!(
            signature("nova_plugin_param_short_names", "get"),
            "bool(const struct clap_plugin *plugin, clap_id param_id, uint32_t max_chars, \
             char *name, uint32_t name_capacity)"
        );
        assert_eq!(size_of::<NovaPluginParamRoles>(), size_of::<usize>());
        assert_eq!(
            signature("nova_plugin_param_roles", "find"),
            "bool(const struct clap_plugin *plugin, const char *role, clap_id *param_id)"
        );
        assert_eq!(
            size_of::<NovaPluginAudioPortsDefaultActive>(),
            size_of::<usize>()
        );
        assert_eq!(
            signature(
                "nova_plugin_audio_ports_default_active",
                "is_default_active"
            ),
            "bool(const struct clap_plugin *plugin, bool is_input, uint32_t index)"
        );
        assert_eq!(size_of::<NovaPluginParamInfo>(), size_of::<usize>());
        assert_eq!(
            signature("nova_plugin_param_info", "get_flags"),
            "bool(const struct clap_plugin *plugin, clap_id param_id, uint32_t *flags)"
        );
        assert_eq!(size_of::<NovaPluginResponseCurve>(), size_of::<usize>());
        assert_eq!(
            signature("nova_plugin_response_curve", "evaluate"),
            "bool(const struct clap_plugin *plugin, uint32_t kind, const float *x, float *y, \
             uint32_t count)"
        );
        assert_eq!(size_of::<NovaPluginVst3ParamRemap>(), size_of::<usize>());
        assert_eq!(
            signature("nova_plugin_vst3_param_remap", "remap"),
            "bool(const struct clap_plugin *plugin, const uint8_t *class_id, uint32_t old_id, \
             clap_id *new_id)"
        );
        assert_eq!(size_of::<NovaPluginAutomationState>(), size_of::<usize>());
        assert_eq!(
            signature("nova_plugin_automation_state", "set"),
            "void(const struct clap_plugin *plugin, uint32_t state)"
        );
        assert_eq!(size_of::<NovaPluginParamAtPoint>(), size_of::<usize>());
        assert_eq!(
            signature("nova_plugin_param_at_point", "get"),
            "bool(const struct clap_plugin *plugin, int32_t x, int32_t y, clap_id *param_id)"
        );
        assert_eq!(size_of::<NovaHostParamControlClick>(), size_of::<usize>());
        assert_eq!(
            signature("nova_host_param_control_click", "mouse_down"),
            "bool(const struct clap_host *host, clap_id param_id, uint32_t flags)"
        );
    }
}
