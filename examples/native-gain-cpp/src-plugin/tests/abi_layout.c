/* The layout a C compiler gives nova_editor.h's structs, and the header's one function,
 * for tests/abi_layout.rs to compare with nova_plugin's Rust side. */
#include <stddef.h>

#include "nova_editor.h"

typedef struct nova_layout_entry {
    const char *name;
    size_t value;
} nova_layout_entry;

#define SIZE(type) {"sizeof " #type, sizeof(type)}
#define FIELD(type, field) {#type "." #field, offsetof(type, field)}

static const nova_layout_entry layout[] = {
    SIZE(nova_size),
    FIELD(nova_size, height),
    SIZE(nova_parent_window),
    FIELD(nova_parent_window, api),
    FIELD(nova_parent_window, view),
    FIELD(nova_parent_window, x11_window),
    SIZE(nova_param_info),
    FIELD(nova_param_info, id),
    FIELD(nova_param_info, key),
    FIELD(nova_param_info, name),
    FIELD(nova_param_info, unit),
    FIELD(nova_param_info, group),
    FIELD(nova_param_info, kind),
    FIELD(nova_param_info, flags),
    FIELD(nova_param_info, min),
    FIELD(nova_param_info, max),
    FIELD(nova_param_info, default_value),
    FIELD(nova_param_info, step_count),
    FIELD(nova_param_info, precision),
    SIZE(nova_message),
    FIELD(nova_message, values),
    SIZE(nova_editor_host),
    FIELD(nova_editor_host, abi_version),
    FIELD(nova_editor_host, host_data),
    FIELD(nova_editor_host, param_count),
    FIELD(nova_editor_host, param_info),
    FIELD(nova_editor_host, param_value),
    FIELD(nova_editor_host, param_normalized),
    FIELD(nova_editor_host, format_param),
    FIELD(nova_editor_host, parse_param),
    FIELD(nova_editor_host, begin_edit),
    FIELD(nova_editor_host, set_param),
    FIELD(nova_editor_host, set_param_normalized),
    FIELD(nova_editor_host, end_edit),
    FIELD(nova_editor_host, reset_param),
    FIELD(nova_editor_host, drain_param_changes),
    FIELD(nova_editor_host, send_to_dsp),
    FIELD(nova_editor_host, drain_messages),
    FIELD(nova_editor_host, data),
    FIELD(nova_editor_host, set_data),
    FIELD(nova_editor_host, data_changed),
    FIELD(nova_editor_host, editor_state),
    FIELD(nova_editor_host, set_editor_state),
    FIELD(nova_editor_host, request_resize),
    FIELD(nova_editor_host, show_param_menu),
    FIELD(nova_editor_host, plugin_format),
    FIELD(nova_editor_host, log),
    FIELD(nova_editor_host, new_handle),
    FIELD(nova_editor_host, processor_faulted),
    FIELD(nova_editor_host, fault_message),
    FIELD(nova_editor_host, fault_changed),
    FIELD(nova_editor_host, request_reload),
    SIZE(nova_editor_handle),
    FIELD(nova_editor_handle, retain),
    FIELD(nova_editor_handle, release),
    FIELD(nova_editor_handle, param_count),
    FIELD(nova_editor_handle, param_value),
    FIELD(nova_editor_handle, param_normalized),
    FIELD(nova_editor_handle, format_param),
    FIELD(nova_editor_handle, parse_param),
    FIELD(nova_editor_handle, begin_edit),
    FIELD(nova_editor_handle, set_param),
    FIELD(nova_editor_handle, set_param_normalized),
    FIELD(nova_editor_handle, end_edit),
    FIELD(nova_editor_handle, reset_param),
    FIELD(nova_editor_handle, drain_param_changes),
    FIELD(nova_editor_handle, send_to_dsp),
    FIELD(nova_editor_handle, drain_messages),
    FIELD(nova_editor_handle, request_param_menu),
    FIELD(nova_editor_handle, plugin_format),
    SIZE(nova_editor_window),
    FIELD(nova_editor_window, window_data),
    FIELD(nova_editor_window, resized),
    FIELD(nova_editor_window, idle),
    FIELD(nova_editor_window, shown),
    FIELD(nova_editor_window, hidden),
    FIELD(nova_editor_window, destroy),
    SIZE(nova_editor),
    FIELD(nova_editor, abi_version),
    FIELD(nova_editor, editor_data),
    FIELD(nova_editor, create),
};

const nova_layout_entry *nova_abi_layout(size_t *count) {
    *count = sizeof layout / sizeof layout[0];
    return layout;
}

/* The header's `nova_message_tag`, for the test to compare with `nova_plugin::message_tag`. */
uint32_t nova_abi_message_tag(const char *name) {
    return nova_message_tag(name);
}
