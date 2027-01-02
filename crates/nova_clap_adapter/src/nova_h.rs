//! The Rust mirror of `clapwrapper/nova.h` (`vendor/clap_wrapper_builder/clap-wrapper/
//! include/clapwrapper/nova.h`): the extensions clap-wrapper's VST3, AU and AAX builds ask
//! a Nova plugin for where their format wants what CLAP cannot carry, and the one host
//! extension they offer back.
//!
//! Every ID, flag and struct of the header is here and nowhere else in the crate. The test
//! below reads the header and fails when the two drift apart.

use std::ffi::{CStr, c_char, c_void};

use clap_sys::string_sizes::CLAP_NAME_SIZE;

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

pub(crate) const PLUGIN_PARAM_RELEASE_ORDER: &CStr = c"com.freqlab.nova.param-release-order/1";

/// `nova_plugin_param_release_order_t`: `get(plugin, ids, capacity)` writes up to
/// `capacity` IDs of the release order and returns how many it has. `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginParamReleaseOrder {
    pub(crate) get: Option<unsafe extern "C" fn(*const clap_plugin, *mut clap_id, u32) -> u32>,
}

pub(crate) const PLUGIN_AU_PARAM_UNIT: &CStr = c"com.freqlab.nova.au-param-unit/1";

/// `nova_plugin_au_param_unit_t`: `get(plugin, param_id, &unit, &display_flags, unit_name,
/// unit_name_capacity)`. `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginAuParamUnit {
    pub(crate) get: Option<
        unsafe extern "C" fn(
            *const clap_plugin,
            clap_id,
            *mut u32,
            *mut u32,
            *mut c_char,
            u32,
        ) -> bool,
    >,
}

pub(crate) const PLUGIN_MIDI_MAPPING: &CStr = c"com.freqlab.nova.midi-mapping/1";

/// `NOVA_MIDI_CONTROLLER_*`: a controller's kind.
pub(crate) const MIDI_CONTROLLER_CC: u16 = 0;
pub(crate) const MIDI_CONTROLLER_CHANNEL_PRESSURE: u16 = 1;
pub(crate) const MIDI_CONTROLLER_PITCH_BEND: u16 = 2;
pub(crate) const MIDI_CONTROLLER_PROGRAM_CHANGE: u16 = 3;
pub(crate) const MIDI_CONTROLLER_POLY_PRESSURE: u16 = 4;

/// `nova_midi_mapping_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NovaMidiMapping {
    /// 0..=15, or -1 for every channel.
    pub(crate) channel: i16,
    pub(crate) kind: u16,
    pub(crate) number: u16,
    pub(crate) param_id: clap_id,
}

/// `nova_plugin_midi_mapping_t`: `get(plugin, port, channel, kind, number, &param_id)` and
/// `list(plugin, mappings, capacity)`. `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginMidiMapping {
    pub(crate) get:
        Option<unsafe extern "C" fn(*const clap_plugin, u16, u8, u16, u16, *mut clap_id) -> bool>,
    pub(crate) list:
        Option<unsafe extern "C" fn(*const clap_plugin, *mut NovaMidiMapping, u32) -> u32>,
}

pub(crate) const PLUGIN_MIDI_LEARN: &CStr = c"com.freqlab.nova.midi-learn/1";

/// `nova_plugin_midi_learn_t`. `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginMidiLearn {
    pub(crate) live_controller:
        Option<unsafe extern "C" fn(*const clap_plugin, u16, u8, u16, u16) -> bool>,
    pub(crate) set:
        Option<unsafe extern "C" fn(*const clap_plugin, *const NovaMidiMapping, bool) -> bool>,
    pub(crate) learn: Option<unsafe extern "C" fn(*const clap_plugin, clap_id) -> bool>,
    pub(crate) learning: Option<unsafe extern "C" fn(*const clap_plugin, *mut clap_id) -> bool>,
}

pub(crate) const HOST_MIDI_MAPPING: &CStr = c"com.freqlab.nova.host-midi-mapping/1";

/// `nova_host_midi_mapping_t`: `changed(host)`. `[main-thread]`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NovaHostMidiMapping {
    pub(crate) changed: Option<unsafe extern "C" fn(*const clap_host)>,
}

pub(crate) const PLUGIN_KEYSWITCHES: &CStr = c"com.freqlab.nova.keyswitches/1";

/// `nova_keyswitch_t`.
#[repr(C)]
pub(crate) struct NovaKeyswitch {
    pub(crate) name: [c_char; CLAP_NAME_SIZE],
    pub(crate) short_name: [c_char; 16],
    pub(crate) key_min: u8,
    pub(crate) key_max: u8,
}

/// `nova_plugin_keyswitches_t`: `count(plugin)` and `get(plugin, index, &keyswitch)`.
/// `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginKeyswitches {
    pub(crate) count: Option<unsafe extern "C" fn(*const clap_plugin) -> u32>,
    pub(crate) get:
        Option<unsafe extern "C" fn(*const clap_plugin, u32, *mut NovaKeyswitch) -> bool>,
}

pub(crate) const PLUGIN_MIDNAM: &CStr = c"com.freqlab.nova.midnam/1";

/// `nova_plugin_midnam_t`: `write(plugin, path, path_capacity)`. `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginMidnam {
    pub(crate) write: Option<unsafe extern "C" fn(*const clap_plugin, *mut c_char, u32) -> bool>,
}

pub(crate) const PLUGIN_USER_PRESET_FILE: &CStr = c"com.freqlab.nova.user-preset-file/1";

/// `nova_plugin_user_preset_file_t`: `load(plugin, file_name)`. `[main-thread]`
#[repr(C)]
pub(crate) struct NovaPluginUserPresetFile {
    pub(crate) load: Option<unsafe extern "C" fn(*const clap_plugin, *const c_char) -> bool>,
}

pub(crate) const PLUGIN_AUDIO_WORKGROUP: &CStr = c"com.freqlab.nova.audio-workgroup/1";

/// `nova_plugin_audio_workgroup_t`: `changed(plugin, workgroup)`. `[audio-thread]`
#[repr(C)]
pub(crate) struct NovaPluginAudioWorkgroup {
    pub(crate) changed: Option<unsafe extern "C" fn(*const clap_plugin, *mut c_void)>,
}

pub(crate) const PLUGIN_TRANSPORT_CONTEXT: &CStr = c"com.freqlab.nova.transport-context/1";

/// `NOVA_TRANSPORT_*` and `NOVA_TIMECODE_*`: which fields of [`NovaTransportContext`] are
/// filled, and the timecode's kind.
pub(crate) const TRANSPORT_HAS_SYSTEM_TIME: u32 = 1 << 0;
pub(crate) const TRANSPORT_HAS_TIMECODE: u32 = 1 << 1;
pub(crate) const TRANSPORT_HAS_CHORD: u32 = 1 << 2;
pub(crate) const TRANSPORT_HAS_SCALE: u32 = 1 << 3;
pub(crate) const TRANSPORT_HAS_CLOCK: u32 = 1 << 4;
pub(crate) const TIMECODE_PULL_DOWN: u32 = 1 << 5;
pub(crate) const TIMECODE_DROP_FRAME: u32 = 1 << 6;

/// `nova_transport_context_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct NovaTransportContext {
    pub(crate) system_time_ns: u64,
    pub(crate) flags: u32,
    pub(crate) frames_per_second: u32,
    pub(crate) smpte_offset_subframes: i32,
    pub(crate) samples_to_next_clock: u32,
    pub(crate) chord_mask: u16,
    pub(crate) scale_mask: u16,
    pub(crate) chord_root: u8,
    pub(crate) chord_bass: i8,
    pub(crate) scale_root: u8,
    pub(crate) reserved: u8,
}

/// `nova_plugin_transport_context_t`: `set(plugin, &context)`. `[audio-thread]`
#[repr(C)]
pub(crate) struct NovaPluginTransportContext {
    pub(crate) set: Option<unsafe extern "C" fn(*const clap_plugin, *const NovaTransportContext)>,
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use nova_plugin_api::ParamRole;

    use super::*;
    use crate::c_header::{declarations, strings};

    const HEADER: &str = include_str!(
        "../../../vendor/clap_wrapper_builder/clap-wrapper/include/clapwrapper/nova.h"
    );

    /// Every `NAME = 1 << n` enumerator of the header, as its value.
    fn flags(declarations: &str) -> BTreeMap<&str, u32> {
        declarations
            .split(['{', ',', '}'])
            .filter_map(|item| item.trim().split_once(" = 1 << "))
            .map(|(name, shift)| (name, 1 << shift.trim().parse::<u32>().expect("a shift")))
            .collect()
    }

    /// The body of `struct name` in the header.
    fn body<'a>(declarations: &'a str, name: &str) -> &'a str {
        declarations
            .split_once(&format!("typedef struct {name} {{"))
            .and_then(|(_, rest)| rest.split_once(&format!("}} {name}_t;")))
            .unwrap_or_else(|| panic!("nova.h has no struct {name}"))
            .0
    }

    /// The parameter types of `callback` in `struct`, as the header spells them.
    fn callback(declarations: &str, name: &str, callback: &str) -> String {
        let (result, rest) = body(declarations, name)
            .split_once(&format!("(CLAP_ABI *{callback})("))
            .unwrap_or_else(|| panic!("{name} has no callback {callback}"));
        // The previous callback ends at its `;`.
        let result = result.rsplit(';').next().unwrap_or(result);
        let (parameters, _) = rest.split_once(");").expect("a parameter list");
        format!("{}({parameters})", result.trim())
    }

    /// How many callbacks `struct name` has.
    fn callbacks(declarations: &str, name: &str) -> usize {
        body(declarations, name).matches("(CLAP_ABI *").count()
    }

    #[test]
    fn the_extension_ids_are_the_headers() {
        let declarations = declarations(HEADER);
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
            (
                "NOVA_PLUGIN_PARAM_RELEASE_ORDER",
                PLUGIN_PARAM_RELEASE_ORDER,
            ),
            ("NOVA_PLUGIN_AU_PARAM_UNIT", PLUGIN_AU_PARAM_UNIT),
            ("NOVA_PLUGIN_MIDI_MAPPING", PLUGIN_MIDI_MAPPING),
            ("NOVA_PLUGIN_MIDI_LEARN", PLUGIN_MIDI_LEARN),
            ("NOVA_HOST_MIDI_MAPPING", HOST_MIDI_MAPPING),
            ("NOVA_PLUGIN_KEYSWITCHES", PLUGIN_KEYSWITCHES),
            ("NOVA_PLUGIN_MIDNAM", PLUGIN_MIDNAM),
            ("NOVA_PLUGIN_USER_PRESET_FILE", PLUGIN_USER_PRESET_FILE),
            ("NOVA_PLUGIN_AUDIO_WORKGROUP", PLUGIN_AUDIO_WORKGROUP),
            ("NOVA_PLUGIN_TRANSPORT_CONTEXT", PLUGIN_TRANSPORT_CONTEXT),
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
        let declarations = declarations(HEADER);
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
            ("NOVA_TRANSPORT_HAS_SYSTEM_TIME", TRANSPORT_HAS_SYSTEM_TIME),
            ("NOVA_TRANSPORT_HAS_TIMECODE", TRANSPORT_HAS_TIMECODE),
            ("NOVA_TRANSPORT_HAS_CHORD", TRANSPORT_HAS_CHORD),
            ("NOVA_TRANSPORT_HAS_SCALE", TRANSPORT_HAS_SCALE),
            ("NOVA_TRANSPORT_HAS_CLOCK", TRANSPORT_HAS_CLOCK),
            ("NOVA_TIMECODE_PULL_DOWN", TIMECODE_PULL_DOWN),
            ("NOVA_TIMECODE_DROP_FRAME", TIMECODE_DROP_FRAME),
        ]);
        assert_eq!(flags(&declarations(HEADER)), mirrored);
    }

    #[test]
    fn the_controller_kinds_are_the_headers() {
        let declarations = declarations(HEADER);
        let kinds: BTreeMap<&str, u16> = declarations
            .split(['{', ',', '}'])
            .filter_map(|item| item.trim().split_once(" = "))
            .filter(|(name, _)| name.starts_with("NOVA_MIDI_CONTROLLER_"))
            .map(|(name, value)| (name, value.trim().parse().expect("a number")))
            .collect();
        let mirrored = BTreeMap::from([
            ("NOVA_MIDI_CONTROLLER_CC", MIDI_CONTROLLER_CC),
            (
                "NOVA_MIDI_CONTROLLER_CHANNEL_PRESSURE",
                MIDI_CONTROLLER_CHANNEL_PRESSURE,
            ),
            (
                "NOVA_MIDI_CONTROLLER_PITCH_BEND",
                MIDI_CONTROLLER_PITCH_BEND,
            ),
            (
                "NOVA_MIDI_CONTROLLER_PROGRAM_CHANGE",
                MIDI_CONTROLLER_PROGRAM_CHANGE,
            ),
            (
                "NOVA_MIDI_CONTROLLER_POLY_PRESSURE",
                MIDI_CONTROLLER_POLY_PRESSURE,
            ),
        ]);
        assert_eq!(kinds, mirrored);
    }

    /// The data structs, laid out as C lays out the header's (fields in order, natural
    /// alignment): sizes written against the header.
    #[test]
    fn the_data_structs_have_the_headers_layout() {
        assert_eq!(size_of::<NovaMidiMapping>(), 12);
        assert_eq!(std::mem::offset_of!(NovaMidiMapping, param_id), 8);
        assert_eq!(size_of::<NovaKeyswitch>(), CLAP_NAME_SIZE + 16 + 2);
        assert_eq!(size_of::<NovaTransportContext>(), 32);
        assert_eq!(std::mem::offset_of!(NovaTransportContext, chord_mask), 24);
        assert_eq!(std::mem::offset_of!(NovaTransportContext, reserved), 31);
    }

    #[test]
    fn each_struct_has_the_headers_callbacks() {
        let declarations = declarations(HEADER);
        let signature = |name, field| callback(&declarations, name, field);
        let one = |name| assert_eq!(callbacks(&declarations, name), 1, "{name}");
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
        for name in [
            "nova_plugin_param_short_names",
            "nova_plugin_param_roles",
            "nova_plugin_audio_ports_default_active",
            "nova_plugin_param_info",
            "nova_plugin_response_curve",
            "nova_plugin_vst3_param_remap",
            "nova_plugin_automation_state",
            "nova_plugin_param_at_point",
            "nova_host_param_control_click",
        ] {
            one(name);
        }
        let count = |name, expected: usize, size: usize| {
            assert_eq!(callbacks(&declarations, name), expected, "{name}");
            assert_eq!(size, expected * size_of::<usize>(), "{name}");
        };
        count(
            "nova_plugin_param_release_order",
            1,
            size_of::<NovaPluginParamReleaseOrder>(),
        );
        assert_eq!(
            signature("nova_plugin_param_release_order", "get"),
            "uint32_t(const struct clap_plugin *plugin, clap_id *ids, uint32_t capacity)"
        );
        count(
            "nova_plugin_au_param_unit",
            1,
            size_of::<NovaPluginAuParamUnit>(),
        );
        assert_eq!(
            signature("nova_plugin_au_param_unit", "get"),
            "bool(const struct clap_plugin *plugin, clap_id param_id, uint32_t *unit, uint32_t \
             *display_flags, char *unit_name, uint32_t unit_name_capacity)"
        );
        count(
            "nova_plugin_midi_mapping",
            2,
            size_of::<NovaPluginMidiMapping>(),
        );
        assert_eq!(
            signature("nova_plugin_midi_mapping", "get"),
            "bool(const struct clap_plugin *plugin, uint16_t port, uint8_t channel, uint16_t \
             kind, uint16_t number, clap_id *param_id)"
        );
        assert_eq!(
            signature("nova_plugin_midi_mapping", "list"),
            "uint32_t(const struct clap_plugin *plugin, nova_midi_mapping_t *mappings, uint32_t \
             capacity)"
        );
        count(
            "nova_plugin_midi_learn",
            4,
            size_of::<NovaPluginMidiLearn>(),
        );
        assert_eq!(
            signature("nova_plugin_midi_learn", "live_controller"),
            "bool(const struct clap_plugin *plugin, uint16_t port, uint8_t channel, uint16_t \
             kind, uint16_t number)"
        );
        assert_eq!(
            signature("nova_plugin_midi_learn", "set"),
            "bool(const struct clap_plugin *plugin, const nova_midi_mapping_t *mapping, bool \
             assign)"
        );
        assert_eq!(
            signature("nova_plugin_midi_learn", "learn"),
            "bool(const struct clap_plugin *plugin, clap_id param_id)"
        );
        assert_eq!(
            signature("nova_plugin_midi_learn", "learning"),
            "bool(const struct clap_plugin *plugin, clap_id *param_id)"
        );
        count(
            "nova_host_midi_mapping",
            1,
            size_of::<NovaHostMidiMapping>(),
        );
        assert_eq!(
            signature("nova_host_midi_mapping", "changed"),
            "void(const struct clap_host *host)"
        );
        count(
            "nova_plugin_keyswitches",
            2,
            size_of::<NovaPluginKeyswitches>(),
        );
        assert_eq!(
            signature("nova_plugin_keyswitches", "count"),
            "uint32_t(const struct clap_plugin *plugin)"
        );
        assert_eq!(
            signature("nova_plugin_keyswitches", "get"),
            "bool(const struct clap_plugin *plugin, uint32_t index, nova_keyswitch_t *keyswitch)"
        );
        count("nova_plugin_midnam", 1, size_of::<NovaPluginMidnam>());
        assert_eq!(
            signature("nova_plugin_midnam", "write"),
            "bool(const struct clap_plugin *plugin, char *path, uint32_t path_capacity)"
        );
        count(
            "nova_plugin_user_preset_file",
            1,
            size_of::<NovaPluginUserPresetFile>(),
        );
        assert_eq!(
            signature("nova_plugin_user_preset_file", "load"),
            "bool(const struct clap_plugin *plugin, const char *file_name)"
        );
        count(
            "nova_plugin_audio_workgroup",
            1,
            size_of::<NovaPluginAudioWorkgroup>(),
        );
        assert_eq!(
            signature("nova_plugin_audio_workgroup", "changed"),
            "void(const struct clap_plugin *plugin, void *workgroup)"
        );
        count(
            "nova_plugin_transport_context",
            1,
            size_of::<NovaPluginTransportContext>(),
        );
        assert_eq!(
            signature("nova_plugin_transport_context", "set"),
            "void(const struct clap_plugin *plugin, const nova_transport_context_t *context)"
        );
    }
}
