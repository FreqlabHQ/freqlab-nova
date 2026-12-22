//! nova_editor.h's structs as a C compiler lays them out (tests/abi_layout.c) against
//! nova_plugin's Rust mirrors: every size and every field offset must match. And the
//! header's `nova_message_tag` against `nova_plugin::message_tag`: an editor in C and a
//! DSP in Rust must give one name one tag.

use std::ffi::{CStr, c_char};
use std::mem::{offset_of, size_of};

use nova::plugin::native_editor::c_abi::{
    NovaEditor, NovaEditorHandle, NovaEditorHost, NovaEditorWindow, NovaMessage, NovaParamInfo,
    NovaParentWindow, NovaSize,
};

#[repr(C)]
struct Entry {
    name: *const c_char,
    value: usize,
}

#[link(name = "nova_abi_layout", kind = "static")]
unsafe extern "C" {
    fn nova_abi_layout(count: *mut usize) -> *const Entry;
    fn nova_abi_message_tag(name: *const c_char) -> u32;
}

/// The Rust side of an entry `abi_layout.c` reports.
fn rust_value(name: &str) -> Option<usize> {
    macro_rules! table {
        ($($text:literal => $value:expr,)*) => {
            match name { $($text => Some($value),)* _ => None }
        };
    }
    table! {
        "sizeof nova_size" => size_of::<NovaSize>(),
        "nova_size.height" => offset_of!(NovaSize, height),
        "sizeof nova_parent_window" => size_of::<NovaParentWindow>(),
        "nova_parent_window.api" => offset_of!(NovaParentWindow, api),
        "nova_parent_window.view" => offset_of!(NovaParentWindow, view),
        "nova_parent_window.x11_window" => offset_of!(NovaParentWindow, x11_window),
        "sizeof nova_param_info" => size_of::<NovaParamInfo>(),
        "nova_param_info.id" => offset_of!(NovaParamInfo, id),
        "nova_param_info.key" => offset_of!(NovaParamInfo, key),
        "nova_param_info.name" => offset_of!(NovaParamInfo, name),
        "nova_param_info.unit" => offset_of!(NovaParamInfo, unit),
        "nova_param_info.group" => offset_of!(NovaParamInfo, group),
        "nova_param_info.kind" => offset_of!(NovaParamInfo, kind),
        "nova_param_info.flags" => offset_of!(NovaParamInfo, flags),
        "nova_param_info.min" => offset_of!(NovaParamInfo, min),
        "nova_param_info.max" => offset_of!(NovaParamInfo, max),
        "nova_param_info.default_value" => offset_of!(NovaParamInfo, default_value),
        "nova_param_info.step_count" => offset_of!(NovaParamInfo, step_count),
        "nova_param_info.precision" => offset_of!(NovaParamInfo, precision),
        "sizeof nova_message" => size_of::<NovaMessage>(),
        "nova_message.values" => offset_of!(NovaMessage, values),
        "sizeof nova_editor_host" => size_of::<NovaEditorHost>(),
        "nova_editor_host.abi_version" => offset_of!(NovaEditorHost, abi_version),
        "nova_editor_host.host_data" => offset_of!(NovaEditorHost, host_data),
        "nova_editor_host.param_count" => offset_of!(NovaEditorHost, param_count),
        "nova_editor_host.param_info" => offset_of!(NovaEditorHost, param_info),
        "nova_editor_host.param_value" => offset_of!(NovaEditorHost, param_value),
        "nova_editor_host.param_normalized" => offset_of!(NovaEditorHost, param_normalized),
        "nova_editor_host.format_param" => offset_of!(NovaEditorHost, format_param),
        "nova_editor_host.parse_param" => offset_of!(NovaEditorHost, parse_param),
        "nova_editor_host.begin_edit" => offset_of!(NovaEditorHost, begin_edit),
        "nova_editor_host.set_param" => offset_of!(NovaEditorHost, set_param),
        "nova_editor_host.set_param_normalized" => offset_of!(NovaEditorHost, set_param_normalized),
        "nova_editor_host.end_edit" => offset_of!(NovaEditorHost, end_edit),
        "nova_editor_host.reset_param" => offset_of!(NovaEditorHost, reset_param),
        "nova_editor_host.drain_param_changes" => offset_of!(NovaEditorHost, drain_param_changes),
        "nova_editor_host.send_to_dsp" => offset_of!(NovaEditorHost, send_to_dsp),
        "nova_editor_host.drain_messages" => offset_of!(NovaEditorHost, drain_messages),
        "nova_editor_host.data" => offset_of!(NovaEditorHost, data),
        "nova_editor_host.set_data" => offset_of!(NovaEditorHost, set_data),
        "nova_editor_host.data_changed" => offset_of!(NovaEditorHost, data_changed),
        "nova_editor_host.editor_state" => offset_of!(NovaEditorHost, editor_state),
        "nova_editor_host.set_editor_state" => offset_of!(NovaEditorHost, set_editor_state),
        "nova_editor_host.request_resize" => offset_of!(NovaEditorHost, request_resize),
        "nova_editor_host.show_param_menu" => offset_of!(NovaEditorHost, show_param_menu),
        "nova_editor_host.plugin_format" => offset_of!(NovaEditorHost, plugin_format),
        "nova_editor_host.log" => offset_of!(NovaEditorHost, log),
        "nova_editor_host.new_handle" => offset_of!(NovaEditorHost, new_handle),
        "nova_editor_host.processor_faulted" => offset_of!(NovaEditorHost, processor_faulted),
        "nova_editor_host.fault_message" => offset_of!(NovaEditorHost, fault_message),
        "nova_editor_host.fault_changed" => offset_of!(NovaEditorHost, fault_changed),
        "nova_editor_host.request_reload" => offset_of!(NovaEditorHost, request_reload),
        "sizeof nova_editor_handle" => size_of::<NovaEditorHandle>(),
        "nova_editor_handle.retain" => offset_of!(NovaEditorHandle, retain),
        "nova_editor_handle.release" => offset_of!(NovaEditorHandle, release),
        "nova_editor_handle.param_count" => offset_of!(NovaEditorHandle, param_count),
        "nova_editor_handle.param_value" => offset_of!(NovaEditorHandle, param_value),
        "nova_editor_handle.param_normalized" => offset_of!(NovaEditorHandle, param_normalized),
        "nova_editor_handle.format_param" => offset_of!(NovaEditorHandle, format_param),
        "nova_editor_handle.parse_param" => offset_of!(NovaEditorHandle, parse_param),
        "nova_editor_handle.begin_edit" => offset_of!(NovaEditorHandle, begin_edit),
        "nova_editor_handle.set_param" => offset_of!(NovaEditorHandle, set_param),
        "nova_editor_handle.set_param_normalized" => offset_of!(NovaEditorHandle, set_param_normalized),
        "nova_editor_handle.end_edit" => offset_of!(NovaEditorHandle, end_edit),
        "nova_editor_handle.reset_param" => offset_of!(NovaEditorHandle, reset_param),
        "nova_editor_handle.drain_param_changes" => offset_of!(NovaEditorHandle, drain_param_changes),
        "nova_editor_handle.send_to_dsp" => offset_of!(NovaEditorHandle, send_to_dsp),
        "nova_editor_handle.drain_messages" => offset_of!(NovaEditorHandle, drain_messages),
        "nova_editor_handle.request_param_menu" => offset_of!(NovaEditorHandle, request_param_menu),
        "nova_editor_handle.plugin_format" => offset_of!(NovaEditorHandle, plugin_format),
        "sizeof nova_editor_window" => size_of::<NovaEditorWindow>(),
        "nova_editor_window.window_data" => offset_of!(NovaEditorWindow, window_data),
        "nova_editor_window.resized" => offset_of!(NovaEditorWindow, resized),
        "nova_editor_window.idle" => offset_of!(NovaEditorWindow, idle),
        "nova_editor_window.shown" => offset_of!(NovaEditorWindow, shown),
        "nova_editor_window.hidden" => offset_of!(NovaEditorWindow, hidden),
        "nova_editor_window.destroy" => offset_of!(NovaEditorWindow, destroy),
        "sizeof nova_editor" => size_of::<NovaEditor>(),
        "nova_editor.abi_version" => offset_of!(NovaEditor, abi_version),
        "nova_editor.editor_data" => offset_of!(NovaEditor, editor_data),
        "nova_editor.create" => offset_of!(NovaEditor, create),
    }
}

#[test]
fn the_rust_structs_match_the_header() {
    let mut count = 0;
    // SAFETY: abi_layout.c's static table of `count` entries with static names.
    let entries = unsafe { std::slice::from_raw_parts(nova_abi_layout(&mut count), count) };
    assert_eq!(count, 81, "every field of nova_editor.h is compared");
    for entry in entries {
        // SAFETY: a string literal in abi_layout.c.
        let name = unsafe { CStr::from_ptr(entry.name) }.to_str().unwrap();
        let rust = rust_value(name).unwrap_or_else(|| panic!("{name} has no Rust mirror"));
        assert_eq!(rust, entry.value, "{name}: Rust {rust}, C {}", entry.value);
    }
}

#[test]
fn the_header_hashes_message_names_as_rust_does() {
    // Bytes above 127 too: `char` is signed on some targets, and the hash is of bytes.
    for name in [
        c"level",
        c"",
        c"gain-reduction",
        c"Pegel\u{e4}nderung",
        c"\u{97f3}\u{91cf}",
    ] {
        // SAFETY: a NUL-terminated string, read to its end.
        let header = unsafe { nova_abi_message_tag(name.as_ptr()) };
        let rust = nova::plugin::message_tag(name.to_str().unwrap());
        assert_eq!(header, rust, "{name:?}");
    }
    assert_eq!(nova::plugin::message_tag("level"), 0x9b99_e7dd);
}
