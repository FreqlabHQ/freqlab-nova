//! The host's side of the C ABI: the `nova_editor_host` table Nova gives an editor, the
//! block behind it, and the functions in the table.

use std::ffi::{CStr, CString, c_char, c_void};
use std::mem::size_of;
use std::ptr::NonNull;

use nova_format_runtime::guard;
use nova_params::ParamKind;

use super::{
    ABI_VERSION, EditorContext, HandlePtr, HostPtr, NovaEditorHost, NovaMessage, NovaParamInfo,
    NovaSize, PARAM_AUTOMATABLE, PARAM_BOOL, PARAM_BYPASS, PARAM_CHOICE, PARAM_FLOAT, PARAM_HIDDEN,
    PARAM_INT, PARAM_INVERTED, PARAM_READONLY,
};
use crate::Message;

/// The owner of one [`HostBlock`]. The editor holds pointers into the block for as long
/// as its window is open, so the block stays behind one raw pointer from the moment it is
/// made, with no `Box` moved (and so claimed unique again) while those pointers are live.
pub(crate) struct HostHandle(NonNull<HostBlock>);

impl HostHandle {
    pub(crate) fn new(context: EditorContext) -> Self {
        let block = NonNull::from(Box::leak(Box::new(HostBlock::new(context))));
        // SAFETY: just allocated, and nothing else points at it yet.
        unsafe { (*block.as_ptr()).table.host_data = block.as_ptr().cast() };
        Self(block)
    }

    pub(crate) fn as_ptr(&self) -> HostPtr {
        // SAFETY: the block lives until this handle is dropped.
        unsafe { &raw const (*self.0.as_ptr()).table }
    }

    /// Keeps the block for the life of the process, for a window that can't be destroyed.
    pub(super) fn leak(self) {
        std::mem::forget(self);
    }
}

impl Drop for HostHandle {
    fn drop(&mut self) {
        // SAFETY: made by `Box::leak` in `new` and freed once, here, after the window that
        // held pointers into it was destroyed (or never made).
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

/// One editor window's `nova_editor_host`: the function table, the context behind it and
/// the parameter strings `param_info` hands out. Owned by a [`HostHandle`], which points
/// `host_data` back at it.
struct HostBlock {
    table: NovaEditorHost,
    context: EditorContext,
    /// Each parameter's key, name, unit and group, NUL-terminated.
    strings: Vec<[CString; 4]>,
}

impl HostBlock {
    fn new(context: EditorContext) -> Self {
        let strings = context
            .shared()
            .info
            .params
            .iter()
            .map(|spec| [spec.key, spec.name, spec.unit, spec.group].map(c_string))
            .collect();
        Self {
            table: NovaEditorHost {
                struct_size: size_of::<NovaEditorHost>() as u32,
                abi_version: ABI_VERSION,
                host_data: std::ptr::null_mut(),
                param_count,
                param_info,
                param_value,
                param_normalized,
                format_param,
                parse_param,
                begin_edit,
                set_param,
                set_param_normalized,
                end_edit,
                reset_param,
                drain_param_changes,
                send_to_dsp,
                drain_messages,
                data,
                set_data,
                data_changed,
                editor_state,
                set_editor_state,
                request_resize,
                show_param_menu,
                plugin_format,
                log: log_line,
                new_handle,
                processor_faulted,
                fault_message,
                fault_changed,
                request_reload,
                param_menu,
                perform_param_menu,
                bus_config,
                request_bus_config,
            },
            context,
            strings,
        }
    }

    /// `index` as a parameter index, when there is such a parameter.
    fn param(&self, index: u32) -> Option<usize> {
        let index = index as usize;
        (index < self.context.param_count()).then_some(index)
    }
}

/// A NUL-terminated copy of `text`; interior NULs (which plugin.toml can't produce) are
/// dropped.
fn c_string(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

/// The block behind `host`, or `None` when `host` is null.
///
/// # Safety
///
/// `host` is null or a `nova_editor_host` Nova made, still open (as every editor call
/// below receives it).
unsafe fn host_block<'a>(host: HostPtr) -> Option<&'a HostBlock> {
    // SAFETY: the caller's promise; `host_data` points at the block holding the table.
    unsafe { host.as_ref()?.host_data.cast::<HostBlock>().as_ref() }
}

/// The `struct_size` an editor's struct begins with, or `None` for null. Read through the
/// raw pointer: the struct may be shorter than `T`, and this is how the caller finds out.
///
/// # Safety
///
/// `pointer` is null or points at a struct of nova_editor.h, each of which begins with
/// its `uint32_t struct_size`.
pub(super) unsafe fn struct_size_of<T>(pointer: *const T) -> Option<usize> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: the caller's promise: at least the leading `uint32_t` is there.
    Some(unsafe { pointer.cast::<u32>().read() } as usize)
}

/// Copies `text` into the editor's `buffer` (`capacity` bytes, truncated at a character
/// boundary and NUL-terminated) and returns its full length, as `snprintf` does.
///
/// # Safety
///
/// `buffer` is null or valid for `capacity` bytes.
pub(super) unsafe fn copy_out(text: &str, buffer: *mut c_char, capacity: usize) -> usize {
    if !buffer.is_null() && capacity > 0 {
        let prefix = nova_format_runtime::utf8_prefix(text, capacity - 1);
        // SAFETY: `prefix.len() + 1 <= capacity` bytes of the editor's buffer.
        unsafe {
            std::ptr::copy_nonoverlapping(prefix.as_ptr(), buffer.cast::<u8>(), prefix.len());
            *buffer.add(prefix.len()) = 0;
        }
    }
    text.len()
}

/// The editor's NUL-terminated UTF-8 string, or `None` when null or not UTF-8.
///
/// # Safety
///
/// `text` is null or a NUL-terminated string valid for the call.
pub(super) unsafe fn read_str<'a>(text: *const c_char) -> Option<&'a str> {
    if text.is_null() {
        return None;
    }
    // SAFETY: the caller's promise.
    unsafe { CStr::from_ptr(text) }.to_str().ok()
}

/// A JSON object from the editor, or `None` when the text isn't one.
///
/// # Safety
///
/// As [`read_str`].
unsafe fn read_json_object(
    json: *const c_char,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    // SAFETY: the caller's promise.
    match serde_json::from_str(unsafe { read_str(json) }?) {
        Ok(serde_json::Value::Object(object)) => Some(object),
        _ => None,
    }
}

// The functions in `nova_editor_host`. Nova gives the editor each one with its own host,
// which the editor passes back while the window is open.

unsafe extern "C" fn param_count(host: HostPtr) -> u32 {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0;
    };
    guard("nova_editor_host param_count", 0, || {
        block.context.param_count() as u32
    })
}

unsafe extern "C" fn param_info(host: HostPtr, index: u32, info: *mut NovaParamInfo) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host param_info", false, || {
        let Some(index) = block.param(index) else {
            return false;
        };
        // SAFETY: the editor's struct, or null.
        let Some(struct_size) = (unsafe { struct_size_of(info) }) else {
            return false;
        };
        if struct_size < size_of::<NovaParamInfo>() {
            return false;
        }
        // SAFETY: the editor's struct, as long as Nova's.
        let info = unsafe { &mut *info };
        let spec = &block.context.shared().info.params[index];
        let [key, name, unit, group] = &block.strings[index];
        let flags = [
            (spec.readonly, PARAM_READONLY),
            (spec.automatable, PARAM_AUTOMATABLE),
            (spec.hidden, PARAM_HIDDEN),
            (spec.bypass, PARAM_BYPASS),
            (spec.inverted, PARAM_INVERTED),
        ]
        .into_iter()
        .filter(|(set, _)| *set)
        .fold(0, |flags, (_, flag)| flags | flag);
        *info = NovaParamInfo {
            struct_size: info.struct_size,
            id: spec.id,
            key: key.as_ptr(),
            name: name.as_ptr(),
            unit: unit.as_ptr(),
            group: group.as_ptr(),
            kind: match spec.kind {
                ParamKind::Float => PARAM_FLOAT,
                ParamKind::Int => PARAM_INT,
                ParamKind::Bool => PARAM_BOOL,
                ParamKind::Choice => PARAM_CHOICE,
            },
            flags,
            min: spec.min,
            max: spec.max,
            default_value: spec.default,
            step_count: spec.step_count(),
            precision: u32::from(spec.precision),
        };
        true
    })
}

unsafe extern "C" fn param_value(host: HostPtr, index: u32) -> f64 {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0.0;
    };
    guard("nova_editor_host param_value", 0.0, || {
        block
            .param(index)
            .map_or(0.0, |index| block.context.param(index))
    })
}

unsafe extern "C" fn param_normalized(host: HostPtr, index: u32) -> f64 {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0.0;
    };
    guard("nova_editor_host param_normalized", 0.0, || {
        block
            .param(index)
            .map_or(0.0, |index| block.context.param_normalized(index))
    })
}

unsafe extern "C" fn format_param(
    host: HostPtr,
    index: u32,
    plain: f64,
    buffer: *mut c_char,
    capacity: usize,
) -> usize {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0;
    };
    guard("nova_editor_host format_param", 0, || {
        let text = block
            .param(index)
            .map(|index| block.context.format_param(index, plain))
            .unwrap_or_default();
        // SAFETY: the editor's buffer of `capacity` bytes.
        unsafe { copy_out(&text, buffer, capacity) }
    })
}

unsafe extern "C" fn parse_param(
    host: HostPtr,
    index: u32,
    text: *const c_char,
    plain: *mut f64,
) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host parse_param", false, || {
        // SAFETY: the editor's string and out pointer.
        let (Some(index), Some(text), Some(plain)) =
            (block.param(index), unsafe { read_str(text) }, unsafe {
                plain.as_mut()
            })
        else {
            return false;
        };
        match block.context.parse_param(index, text) {
            Some(value) => {
                *plain = value;
                true
            }
            None => false,
        }
    })
}

unsafe extern "C" fn begin_edit(host: HostPtr, index: u32) {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return;
    };
    guard("nova_editor_host begin_edit", (), || {
        if let Some(index) = block.param(index) {
            block.context.begin_edit(index);
        }
    })
}

unsafe extern "C" fn set_param(host: HostPtr, index: u32, plain: f64) -> f64 {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0.0;
    };
    guard("nova_editor_host set_param", 0.0, || {
        block
            .param(index)
            .map_or(0.0, |index| block.context.set_param(index, plain))
    })
}

unsafe extern "C" fn set_param_normalized(host: HostPtr, index: u32, normalized: f64) -> f64 {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0.0;
    };
    guard("nova_editor_host set_param_normalized", 0.0, || {
        block.param(index).map_or(0.0, |index| {
            block.context.set_param_normalized(index, normalized)
        })
    })
}

unsafe extern "C" fn end_edit(host: HostPtr, index: u32) {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return;
    };
    guard("nova_editor_host end_edit", (), || {
        if let Some(index) = block.param(index) {
            block.context.end_edit(index);
        }
    })
}

unsafe extern "C" fn reset_param(host: HostPtr, index: u32) -> f64 {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0.0;
    };
    guard("nova_editor_host reset_param", 0.0, || {
        block
            .param(index)
            .map_or(0.0, |index| block.context.reset_param(index))
    })
}

unsafe extern "C" fn drain_param_changes(
    host: HostPtr,
    context: *mut c_void,
    changed: Option<unsafe extern "C" fn(*mut c_void, u32, f64)>,
) {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return;
    };
    guard("nova_editor_host drain_param_changes", (), || {
        block.context.drain_param_changes(|index, plain| {
            if let Some(changed) = changed {
                // SAFETY: the editor's callback with its own context.
                unsafe { changed(context, index as u32, plain) };
            }
        });
    })
}

unsafe extern "C" fn send_to_dsp(host: HostPtr, message: *const NovaMessage) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host send_to_dsp", false, || {
        // SAFETY: the editor's message, or null.
        let Some(message) = (unsafe { message.as_ref() }) else {
            return false;
        };
        block.context.send_to_dsp(Message {
            tag: message.tag,
            values: message.values,
        })
    })
}

unsafe extern "C" fn drain_messages(
    host: HostPtr,
    context: *mut c_void,
    received: Option<unsafe extern "C" fn(*mut c_void, *const NovaMessage)>,
) {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return;
    };
    guard("nova_editor_host drain_messages", (), || {
        block.context.drain_messages(|message| {
            if let Some(received) = received {
                let message = NovaMessage {
                    tag: message.tag,
                    values: message.values,
                };
                // SAFETY: the editor's callback, with a message alive for the call.
                unsafe { received(context, &message) };
            }
        });
    })
}

unsafe extern "C" fn data(host: HostPtr, buffer: *mut c_char, capacity: usize) -> usize {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0;
    };
    guard("nova_editor_host data", 0, || {
        let json = serde_json::Value::Object(block.context.data()).to_string();
        // SAFETY: the editor's buffer of `capacity` bytes.
        unsafe { copy_out(&json, buffer, capacity) }
    })
}

unsafe extern "C" fn set_data(host: HostPtr, json: *const c_char) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host set_data", false, || {
        // SAFETY: the editor's string.
        let Some(data) = (unsafe { read_json_object(json) }) else {
            return false;
        };
        block.context.set_data(data);
        true
    })
}

unsafe extern "C" fn data_changed(host: HostPtr) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host data_changed", false, || {
        block.context.data_changed()
    })
}

unsafe extern "C" fn editor_state(host: HostPtr, buffer: *mut c_char, capacity: usize) -> usize {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0;
    };
    guard("nova_editor_host editor_state", 0, || {
        let json = block.context.editor_state().to_string();
        // SAFETY: the editor's buffer of `capacity` bytes.
        unsafe { copy_out(&json, buffer, capacity) }
    })
}

unsafe extern "C" fn set_editor_state(host: HostPtr, json: *const c_char) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host set_editor_state", false, || {
        // SAFETY: the editor's string.
        let Some(state) = (unsafe { read_json_object(json) }) else {
            return false;
        };
        block
            .context
            .set_editor_state(serde_json::Value::Object(state));
        true
    })
}

unsafe extern "C" fn request_resize(host: HostPtr, size: NovaSize, result: *mut NovaSize) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host request_resize", false, || {
        let Some(accepted) = block.context.request_resize(size.into()) else {
            return false;
        };
        // SAFETY: the editor's out pointer, or null.
        if let Some(result) = unsafe { result.as_mut() } {
            *result = accepted.into();
        }
        true
    })
}

unsafe extern "C" fn show_param_menu(host: HostPtr, index: u32, x: f64, y: f64) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host show_param_menu", false, || {
        block
            .param(index)
            .is_some_and(|index| block.context.show_param_menu(index, x, y))
    })
}

unsafe extern "C" fn plugin_format(host: HostPtr) -> u32 {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0;
    };
    guard("nova_editor_host plugin_format", 0, || {
        u32::from(block.context.plugin_format().to_u8())
    })
}

unsafe extern "C" fn log_line(host: HostPtr, level: u32, message: *const c_char) {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return;
    };
    guard("nova_editor_host log", (), || {
        let unreadable = if message.is_null() {
            "(no message)"
        } else {
            "(not UTF-8)"
        };
        // SAFETY: the editor's string.
        let message = unsafe { read_str(message) }.unwrap_or(unreadable);
        let level = match level {
            1 => log::Level::Error,
            2 => log::Level::Warn,
            3 => log::Level::Info,
            _ => log::Level::Debug,
        };
        log::log!(
            level,
            "{}: editor: {message}",
            block.context.shared().info.name
        );
    })
}

unsafe extern "C" fn new_handle(host: HostPtr) -> HandlePtr {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return std::ptr::null();
    };
    guard("nova_editor_host new_handle", std::ptr::null(), || {
        super::handle::new_handle(block.context.handle())
    })
}

unsafe extern "C" fn processor_faulted(host: HostPtr) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host processor_faulted", false, || {
        block.context.fault().is_some()
    })
}

unsafe extern "C" fn fault_message(host: HostPtr, buffer: *mut c_char, capacity: usize) -> usize {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0;
    };
    guard("nova_editor_host fault_message", 0, || {
        let message = block
            .context
            .fault()
            .and_then(|fault| fault.message)
            .unwrap_or_default();
        // SAFETY: the editor's buffer of `capacity` bytes.
        unsafe { copy_out(&message, buffer, capacity) }
    })
}

unsafe extern "C" fn fault_changed(host: HostPtr) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host fault_changed", false, || {
        block.context.fault_changed()
    })
}

unsafe extern "C" fn request_reload(host: HostPtr) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host request_reload", false, || {
        block.context.request_reload()
    })
}

unsafe extern "C" fn param_menu(
    host: HostPtr,
    index: u32,
    buffer: *mut c_char,
    capacity: usize,
) -> usize {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0;
    };
    guard("nova_editor_host param_menu", 0, || {
        let items = block
            .param(index)
            .map(|index| block.context.param_menu(index))
            .unwrap_or_default();
        let json = crate::param_menu::to_json(&items).to_string();
        // SAFETY: the editor's buffer of `capacity` bytes.
        unsafe { copy_out(&json, buffer, capacity) }
    })
}

unsafe extern "C" fn perform_param_menu(host: HostPtr, index: u32, action: u32) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host perform_param_menu", false, || {
        block
            .param(index)
            .is_some_and(|index| block.context.perform_param_menu(index, action))
    })
}

unsafe extern "C" fn bus_config(host: HostPtr, buffer: *mut c_char, capacity: usize) -> usize {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return 0;
    };
    guard("nova_editor_host bus_config", 0, || {
        let json = block.context.shared().bus_config_json().to_string();
        // SAFETY: the editor's buffer of `capacity` bytes.
        unsafe { copy_out(&json, buffer, capacity) }
    })
}

unsafe extern "C" fn request_bus_config(host: HostPtr, index: u32) -> bool {
    // SAFETY: Nova's host, passed back by the editor.
    let Some(block) = (unsafe { host_block(host) }) else {
        return false;
    };
    guard("nova_editor_host request_bus_config", false, || {
        block.context.request_bus_config(index as usize)
    })
}
