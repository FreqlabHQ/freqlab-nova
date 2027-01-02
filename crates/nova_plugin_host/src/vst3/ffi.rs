//! The C ABI of `vst3/shim.cpp`.

use std::ffi::{c_char, c_void};

/// Text a plugin wrote or will read: a VST3 `String128`, 128 UTF-16 units, converted with
/// [`fixed_utf16`](crate::strings::fixed_utf16) and
/// [`utf16_field`](crate::strings::utf16_field).
pub(crate) type Text = [u16; 128];

#[repr(C)]
pub(crate) struct NovaVst3Module {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct NovaVst3Plugin {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct NovaVst3ClassInfo {
    pub(crate) cid: [u8; 16],
    pub(crate) name: [c_char; 256],
    pub(crate) vendor: [c_char; 256],
    pub(crate) version: [c_char; 64],
    pub(crate) subcategories: [c_char; 256],
    pub(crate) sdk_version: [c_char; 64],
}

#[repr(C)]
pub(crate) struct NovaVst3BusInfo {
    pub(crate) channels: i32,
    pub(crate) name: Text,
    pub(crate) is_main: bool,
    pub(crate) default_active: bool,
    pub(crate) active: bool,
}

#[repr(C)]
pub(crate) struct NovaVst3Unit {
    pub(crate) id: i32,
    pub(crate) parent: i32,
    pub(crate) program_list: i32,
    pub(crate) name: Text,
}

#[repr(C)]
pub(crate) struct NovaVst3ProgramList {
    pub(crate) id: i32,
    pub(crate) count: i32,
    pub(crate) name: Text,
}

#[repr(C)]
pub(crate) struct NovaVst3MenuItem {
    pub(crate) name: Text,
    pub(crate) tag: i32,
    pub(crate) flags: i32,
}

#[repr(C)]
pub(crate) struct NovaVst3ParamInfo {
    pub(crate) id: u32,
    pub(crate) title: Text,
    pub(crate) short_title: Text,
    pub(crate) units: Text,
    pub(crate) step_count: i32,
    pub(crate) default_normalized: f64,
    pub(crate) unit_id: i32,
    pub(crate) flags: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NovaVst3Buffer {
    pub(crate) channels: i32,
    pub(crate) data: *mut *mut c_void,
}

/// [`NovaVst3Event::kind`], numbered as `vst3/shim.cpp` numbers them (`kEvent*`).
pub(crate) const EVENT_NOTE_ON: i32 = 0;
pub(crate) const EVENT_NOTE_OFF: i32 = 1;
pub(crate) const EVENT_POLY_PRESSURE: i32 = 2;
pub(crate) const EVENT_SYSEX: i32 = 3;
pub(crate) const EVENT_NOTE_EXPRESSION: i32 = 4;
/// Out only: a legacy MIDI CC event as MIDI 1.0 bytes packed into `note_id` (status |
/// data1 << 8 | data2 << 16).
pub(crate) const EVENT_LEGACY_MIDI: i32 = 5;

/// [`NovaVst3Transport::valid`] bits, as the shim's `kTransport*`.
pub(crate) const TRANSPORT_TEMPO: u32 = 1;
pub(crate) const TRANSPORT_BEATS: u32 = 2;
pub(crate) const TRANSPORT_TIME_SIGNATURE: u32 = 4;
pub(crate) const TRANSPORT_BAR: u32 = 8;
pub(crate) const TRANSPORT_LOOP: u32 = 16;
pub(crate) const TRANSPORT_SAMPLES: u32 = 32;

/// The kind [`nova_vst3_pop_edit`] gives an edit, as the shim's `kEdit*`.
pub(crate) const EDIT_VALUE: i32 = 0;
pub(crate) const EDIT_BEGIN: i32 = 1;
pub(crate) const EDIT_END: i32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NovaVst3Event {
    pub(crate) kind: i32,
    pub(crate) offset: i32,
    pub(crate) channel: i16,
    pub(crate) pitch: i16,
    pub(crate) velocity: f32,
    pub(crate) note_id: i32,
    pub(crate) expression: u32,
    pub(crate) value: f64,
    pub(crate) bytes: *const u8,
    pub(crate) size: u32,
    pub(crate) bus: i32,
}

impl Default for NovaVst3Event {
    fn default() -> Self {
        Self {
            kind: -1,
            offset: 0,
            channel: 0,
            pitch: 0,
            velocity: 0.0,
            note_id: -1,
            expression: 0,
            value: 0.0,
            bytes: std::ptr::null(),
            size: 0,
            bus: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct NovaVst3ParamPoint {
    pub(crate) id: u32,
    pub(crate) offset: i32,
    pub(crate) value: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct NovaVst3Transport {
    pub(crate) playing: i32,
    pub(crate) recording: i32,
    pub(crate) looping: i32,
    pub(crate) tempo: f64,
    pub(crate) beats: f64,
    pub(crate) bar_start: f64,
    pub(crate) loop_start: f64,
    pub(crate) loop_end: f64,
    pub(crate) numerator: i32,
    pub(crate) denominator: i32,
    pub(crate) valid: u32,
    /// The song position in samples (`projectTimeSamples`).
    pub(crate) project_samples: i64,
}

#[repr(C)]
pub(crate) struct NovaVst3Process {
    pub(crate) frames: i32,
    pub(crate) sample_time: i64,
    pub(crate) sample_rate: f64,
    pub(crate) num_inputs: i32,
    pub(crate) inputs: *mut NovaVst3Buffer,
    pub(crate) num_outputs: i32,
    pub(crate) outputs: *mut NovaVst3Buffer,
    pub(crate) events: *const NovaVst3Event,
    pub(crate) event_count: i32,
    pub(crate) params: *const NovaVst3ParamPoint,
    pub(crate) param_count: i32,
    pub(crate) transport: *const NovaVst3Transport,
    pub(crate) out_events: *mut NovaVst3Event,
    pub(crate) out_event_capacity: i32,
    pub(crate) out_event_count: i32,
    pub(crate) out_params: *mut NovaVst3ParamPoint,
    pub(crate) out_param_capacity: i32,
    pub(crate) out_param_count: i32,
}

pub(crate) type Write = unsafe extern "C" fn(context: *mut c_void, data: *const c_void, size: i64);

unsafe extern "C" {
    pub(crate) fn nova_vst3_module_load(
        path: *const c_char,
        error: *mut c_char,
        size: i32,
    ) -> *mut NovaVst3Module;
    pub(crate) fn nova_vst3_module_free(module: *mut NovaVst3Module);
    pub(crate) fn nova_vst3_class_count(module: *mut NovaVst3Module) -> i32;
    pub(crate) fn nova_vst3_class_info(
        module: *mut NovaVst3Module,
        index: i32,
        out: *mut NovaVst3ClassInfo,
    ) -> bool;
    pub(crate) fn nova_vst3_create(
        module: *mut NovaVst3Module,
        cid: *const u8,
        error: *mut c_char,
        size: i32,
    ) -> *mut NovaVst3Plugin;
    pub(crate) fn nova_vst3_destroy(plugin: *mut NovaVst3Plugin);
    pub(crate) fn nova_vst3_bus_count(
        plugin: *mut NovaVst3Plugin,
        media: i32,
        direction: i32,
    ) -> i32;
    pub(crate) fn nova_vst3_bus_info(
        plugin: *mut NovaVst3Plugin,
        media: i32,
        direction: i32,
        index: i32,
        out: *mut NovaVst3BusInfo,
    ) -> bool;
    pub(crate) fn nova_vst3_set_arrangements(
        plugin: *mut NovaVst3Plugin,
        inputs: *const u64,
        input_count: i32,
        outputs: *const u64,
        output_count: i32,
    ) -> bool;
    pub(crate) fn nova_vst3_get_arrangement(
        plugin: *mut NovaVst3Plugin,
        direction: i32,
        index: i32,
        out: *mut u64,
    ) -> bool;
    pub(crate) fn nova_vst3_param_count(plugin: *mut NovaVst3Plugin) -> i32;
    pub(crate) fn nova_vst3_param_info(
        plugin: *mut NovaVst3Plugin,
        index: i32,
        out: *mut NovaVst3ParamInfo,
    ) -> bool;
    pub(crate) fn nova_vst3_param_get(plugin: *mut NovaVst3Plugin, id: u32) -> f64;
    pub(crate) fn nova_vst3_param_set(plugin: *mut NovaVst3Plugin, id: u32, value: f64) -> bool;
    pub(crate) fn nova_vst3_param_to_text(
        plugin: *mut NovaVst3Plugin,
        id: u32,
        value: f64,
        out: *mut Text,
    ) -> bool;
    pub(crate) fn nova_vst3_param_from_text(
        plugin: *mut NovaVst3Plugin,
        id: u32,
        text: *const Text,
        out: *mut f64,
    ) -> bool;
    pub(crate) fn nova_vst3_param_to_plain(
        plugin: *mut NovaVst3Plugin,
        id: u32,
        normalized: f64,
    ) -> f64;
    pub(crate) fn nova_vst3_param_to_normalized(
        plugin: *mut NovaVst3Plugin,
        id: u32,
        plain: f64,
    ) -> f64;
    pub(crate) fn nova_vst3_save_component(
        plugin: *mut NovaVst3Plugin,
        write: Write,
        context: *mut c_void,
    ) -> bool;
    pub(crate) fn nova_vst3_save_controller(
        plugin: *mut NovaVst3Plugin,
        write: Write,
        context: *mut c_void,
    ) -> bool;
    pub(crate) fn nova_vst3_load(
        plugin: *mut NovaVst3Plugin,
        component: *const u8,
        component_size: i64,
        controller: *const u8,
        controller_size: i64,
    ) -> bool;
    pub(crate) fn nova_vst3_load_preset(
        plugin: *mut NovaVst3Plugin,
        cid: *const u8,
        bytes: *const u8,
        size: i64,
    ) -> bool;
    pub(crate) fn nova_vst3_supports_double(plugin: *mut NovaVst3Plugin) -> bool;
    pub(crate) fn nova_vst3_activate(
        plugin: *mut NovaVst3Plugin,
        sample_rate: f64,
        max_block: i32,
        double_precision: bool,
        off_bus_buffers: bool,
        offline: bool,
    ) -> bool;
    pub(crate) fn nova_vst3_deactivate(plugin: *mut NovaVst3Plugin);
    pub(crate) fn nova_vst3_reset(plugin: *mut NovaVst3Plugin);
    pub(crate) fn nova_vst3_latency(plugin: *mut NovaVst3Plugin) -> u32;
    pub(crate) fn nova_vst3_tail(plugin: *mut NovaVst3Plugin) -> u32;
    pub(crate) fn nova_vst3_process(
        plugin: *mut NovaVst3Plugin,
        process: *mut NovaVst3Process,
    ) -> i32;
    pub(crate) fn nova_vst3_take_restart_flags(plugin: *mut NovaVst3Plugin) -> i32;
    pub(crate) fn nova_vst3_take_dirty(plugin: *mut NovaVst3Plugin) -> bool;
    pub(crate) fn nova_vst3_pop_edit(
        plugin: *mut NovaVst3Plugin,
        id: *mut u32,
        value: *mut f64,
        kind: *mut i32,
    ) -> bool;
    pub(crate) fn nova_vst3_program_count(plugin: *mut NovaVst3Plugin, list_id: *mut i32) -> i32;
    pub(crate) fn nova_vst3_program_name(
        plugin: *mut NovaVst3Plugin,
        list_id: i32,
        index: i32,
        out: *mut Text,
    ) -> bool;
    pub(crate) fn nova_vst3_take_program_list_changed(plugin: *mut NovaVst3Plugin) -> bool;
    pub(crate) fn nova_vst3_has_pitch_names(
        plugin: *mut NovaVst3Plugin,
        list_id: i32,
        program: i32,
    ) -> bool;
    pub(crate) fn nova_vst3_pitch_name(
        plugin: *mut NovaVst3Plugin,
        list_id: i32,
        program: i32,
        pitch: i16,
        out: *mut Text,
    ) -> bool;
    pub(crate) fn nova_vst3_program_param(
        plugin: *mut NovaVst3Plugin,
        list_id: i32,
        id: *mut u32,
        steps: *mut i32,
    ) -> bool;
    pub(crate) fn nova_vst3_midi_mapping(
        plugin: *mut NovaVst3Plugin,
        bus: i32,
        channel: i16,
        controller: i16,
        id: *mut u32,
    ) -> bool;
    pub(crate) fn nova_vst3_view_supported(
        plugin: *mut NovaVst3Plugin,
        platform: *const c_char,
    ) -> bool;
    pub(crate) fn nova_vst3_view_open(
        plugin: *mut NovaVst3Plugin,
        parent: *mut c_void,
        platform: *const c_char,
        width: *mut i32,
        height: *mut i32,
    ) -> bool;
    pub(crate) fn nova_vst3_view_size(
        plugin: *mut NovaVst3Plugin,
        width: *mut i32,
        height: *mut i32,
    ) -> bool;
    pub(crate) fn nova_vst3_view_can_resize(plugin: *mut NovaVst3Plugin) -> bool;
    pub(crate) fn nova_vst3_view_check_size(
        plugin: *mut NovaVst3Plugin,
        width: *mut i32,
        height: *mut i32,
    ) -> bool;
    pub(crate) fn nova_vst3_view_set_scale(plugin: *mut NovaVst3Plugin, scale: f32) -> bool;
    pub(crate) fn nova_vst3_view_resize(
        plugin: *mut NovaVst3Plugin,
        width: i32,
        height: i32,
    ) -> bool;
    pub(crate) fn nova_vst3_take_resize_request(
        plugin: *mut NovaVst3Plugin,
        width: *mut i32,
        height: *mut i32,
    ) -> bool;
    pub(crate) fn nova_vst3_view_close(plugin: *mut NovaVst3Plugin);
    /// Linux: runs the plugin's `IRunLoop` descriptors and timers (the frame's).
    #[cfg(target_os = "linux")]
    pub(crate) fn nova_vst3_run_loop(plugin: *mut NovaVst3Plugin);
    pub(crate) fn nova_vst3_set_bus_active(
        plugin: *mut NovaVst3Plugin,
        media: i32,
        direction: i32,
        index: i32,
        active: bool,
    ) -> bool;
    pub(crate) fn nova_vst3_unit_count(plugin: *mut NovaVst3Plugin) -> i32;
    pub(crate) fn nova_vst3_unit_info(
        plugin: *mut NovaVst3Plugin,
        index: i32,
        out: *mut NovaVst3Unit,
    ) -> bool;
    pub(crate) fn nova_vst3_program_list_count(plugin: *mut NovaVst3Plugin) -> i32;
    pub(crate) fn nova_vst3_program_list_info(
        plugin: *mut NovaVst3Plugin,
        index: i32,
        out: *mut NovaVst3ProgramList,
    ) -> bool;
    pub(crate) fn nova_vst3_unit_by_bus(
        plugin: *mut NovaVst3Plugin,
        bus: i32,
        channel: i32,
        unit: *mut i32,
    ) -> bool;
    pub(crate) fn nova_vst3_set_host_menu(
        plugin: *mut NovaVst3Plugin,
        items: *const NovaVst3MenuItem,
        count: i32,
    );
    pub(crate) fn nova_vst3_take_menu_popup(
        plugin: *mut NovaVst3Plugin,
        has_param: *mut bool,
        param: *mut u32,
        x: *mut i32,
        y: *mut i32,
    ) -> bool;
    pub(crate) fn nova_vst3_menu_item_count(plugin: *mut NovaVst3Plugin) -> i32;
    pub(crate) fn nova_vst3_menu_item(
        plugin: *mut NovaVst3Plugin,
        index: i32,
        out: *mut NovaVst3MenuItem,
    ) -> bool;
    pub(crate) fn nova_vst3_menu_perform(plugin: *mut NovaVst3Plugin, index: i32) -> bool;
    pub(crate) fn nova_vst3_menu_close(plugin: *mut NovaVst3Plugin);
    pub(crate) fn nova_vst3_take_menu_action(
        plugin: *mut NovaVst3Plugin,
        tag: *mut i32,
        has_param: *mut bool,
        param: *mut u32,
    ) -> bool;
    pub(crate) fn nova_vst3_set_channel_context(
        plugin: *mut NovaVst3Plugin,
        name: *const Text,
        has_color: bool,
        argb: u32,
        index: i64,
    ) -> i32;
    #[cfg(feature = "vst3-test-support")]
    pub(crate) fn nova_vst3_emulate_plugin_menu(
        plugin: *mut NovaVst3Plugin,
        has_param: bool,
        param: u32,
        x: i32,
        y: i32,
    ) -> i32;
    #[cfg(feature = "vst3-test-support")]
    pub(crate) fn nova_vst3_emulated_plugin_menu_executed() -> i32;
}

pub(crate) const MENU_IS_SEPARATOR: i32 = 1;
pub(crate) const MENU_IS_DISABLED: i32 = 1 << 1;
pub(crate) const MENU_IS_CHECKED: i32 = 1 << 2;
pub(crate) const MENU_IS_GROUP_START: i32 = (1 << 3) | MENU_IS_DISABLED;
pub(crate) const MENU_IS_GROUP_END: i32 = (1 << 4) | MENU_IS_SEPARATOR;
pub(crate) const NO_PROGRAM_LIST: i32 = -1;
pub(crate) const ROOT_UNIT: i32 = 0;

pub(crate) const RESTART_RELOAD_COMPONENT: i32 = 1;
pub(crate) const RESTART_IO_CHANGED: i32 = 1 << 1;
pub(crate) const RESTART_PARAM_VALUES_CHANGED: i32 = 1 << 2;
pub(crate) const RESTART_LATENCY_CHANGED: i32 = 1 << 3;
pub(crate) const RESTART_PARAM_TITLES_CHANGED: i32 = 1 << 4;

pub(crate) const PARAM_CAN_AUTOMATE: i32 = 1;
pub(crate) const PARAM_IS_READ_ONLY: i32 = 1 << 1;
pub(crate) const PARAM_IS_WRAP_AROUND: i32 = 1 << 2;
pub(crate) const PARAM_IS_LIST: i32 = 1 << 3;
pub(crate) const PARAM_IS_HIDDEN: i32 = 1 << 4;
pub(crate) const PARAM_IS_BYPASS: i32 = 1 << 16;
