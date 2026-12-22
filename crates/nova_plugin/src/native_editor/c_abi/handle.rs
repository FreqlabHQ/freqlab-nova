//! `nova_editor_handle`: [`EditorHandle`] in C. A reference-counted table the editor may
//! keep and call from any thread, made by `nova_editor_host.new_handle`.

use std::ffi::{c_char, c_void};
use std::mem::size_of;
use std::sync::Arc;

use nova_format_runtime::guard;

use super::host::{copy_out, read_str};
use super::{HandlePtr, NovaEditorHandle, NovaMessage};
use crate::Message;
use crate::native_editor::EditorHandle;

/// One `nova_editor_handle`: its function table and the [`EditorHandle`] behind it, in
/// an [`Arc`] whose count the editor's `retain` and `release` move. The table comes first,
/// so the pointer the editor holds is the [`Arc`]'s own.
#[repr(C)]
struct HandleBlock {
    table: NovaEditorHandle,
    handle: EditorHandle,
}

/// A new `nova_editor_handle` over `handle`, holding one reference for the editor.
pub(super) fn new_handle(handle: EditorHandle) -> HandlePtr {
    let block = Arc::new(HandleBlock {
        table: NovaEditorHandle {
            struct_size: size_of::<NovaEditorHandle>() as u32,
            retain,
            release,
            param_count,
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
            request_param_menu,
            plugin_format,
        },
        handle,
    });
    Arc::into_raw(block).cast()
}

/// The [`EditorHandle`] behind `handle`, or `None` when `handle` is null.
///
/// # Safety
///
/// `handle` is null or a `nova_editor_handle` from [`new_handle`] the editor still holds a
/// reference to.
unsafe fn editor_handle<'a>(handle: HandlePtr) -> Option<&'a EditorHandle> {
    // SAFETY: the caller's promise; the table is the first field of a live block.
    unsafe { handle.cast::<HandleBlock>().as_ref() }.map(|block| &block.handle)
}

/// `index` as a parameter index, when there is such a parameter: the C functions answer
/// a bad index with a neutral value, as nova_editor.h says, rather than the debug stop of
/// [`EditorHandle`].
fn param(handle: &EditorHandle, index: u32) -> Option<usize> {
    let index = index as usize;
    (index < handle.param_count()).then_some(index)
}

// The functions in `nova_editor_handle`, each given the handle by the editor, from any
// thread.

unsafe extern "C" fn retain(handle: HandlePtr) {
    if !handle.is_null() {
        // SAFETY: a handle from `new_handle` (an `Arc::into_raw` pointer, the table being
        // the block's first field) with a reference the editor still holds.
        unsafe { Arc::increment_strong_count(handle.cast::<HandleBlock>()) };
    }
}

unsafe extern "C" fn release(handle: HandlePtr) {
    if !handle.is_null() {
        // SAFETY: as in `retain`; the editor gives up the reference it held.
        unsafe { Arc::decrement_strong_count(handle.cast::<HandleBlock>()) };
    }
}

unsafe extern "C" fn param_count(handle: HandlePtr) -> u32 {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return 0;
    };
    guard("nova_editor_handle param_count", 0, || {
        handle.param_count() as u32
    })
}

unsafe extern "C" fn param_value(handle: HandlePtr, index: u32) -> f64 {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return 0.0;
    };
    guard("nova_editor_handle param_value", 0.0, || {
        param(handle, index).map_or(0.0, |index| handle.param(index))
    })
}

unsafe extern "C" fn param_normalized(handle: HandlePtr, index: u32) -> f64 {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return 0.0;
    };
    guard("nova_editor_handle param_normalized", 0.0, || {
        param(handle, index).map_or(0.0, |index| handle.param_normalized(index))
    })
}

unsafe extern "C" fn format_param(
    handle: HandlePtr,
    index: u32,
    plain: f64,
    buffer: *mut c_char,
    capacity: usize,
) -> usize {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return 0;
    };
    guard("nova_editor_handle format_param", 0, || {
        let text = param(handle, index)
            .map(|index| handle.format_param(index, plain))
            .unwrap_or_default();
        // SAFETY: the editor's buffer of `capacity` bytes.
        unsafe { copy_out(&text, buffer, capacity) }
    })
}

unsafe extern "C" fn parse_param(
    handle: HandlePtr,
    index: u32,
    text: *const c_char,
    plain: *mut f64,
) -> bool {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return false;
    };
    guard("nova_editor_handle parse_param", false, || {
        // SAFETY: the editor's string and out pointer.
        let (Some(index), Some(text), Some(plain)) =
            (param(handle, index), unsafe { read_str(text) }, unsafe {
                plain.as_mut()
            })
        else {
            return false;
        };
        handle
            .parse_param(index, text)
            .map(|value| *plain = value)
            .is_some()
    })
}

unsafe extern "C" fn begin_edit(handle: HandlePtr, index: u32) {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return;
    };
    guard("nova_editor_handle begin_edit", (), || {
        if let Some(index) = param(handle, index) {
            handle.begin_edit(index);
        }
    })
}

unsafe extern "C" fn set_param(handle: HandlePtr, index: u32, plain: f64) -> f64 {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return 0.0;
    };
    guard("nova_editor_handle set_param", 0.0, || {
        param(handle, index).map_or(0.0, |index| handle.set_param(index, plain))
    })
}

unsafe extern "C" fn set_param_normalized(handle: HandlePtr, index: u32, normalized: f64) -> f64 {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return 0.0;
    };
    guard("nova_editor_handle set_param_normalized", 0.0, || {
        param(handle, index).map_or(0.0, |index| handle.set_param_normalized(index, normalized))
    })
}

unsafe extern "C" fn end_edit(handle: HandlePtr, index: u32) {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return;
    };
    guard("nova_editor_handle end_edit", (), || {
        if let Some(index) = param(handle, index) {
            handle.end_edit(index);
        }
    })
}

unsafe extern "C" fn reset_param(handle: HandlePtr, index: u32) -> f64 {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return 0.0;
    };
    guard("nova_editor_handle reset_param", 0.0, || {
        param(handle, index).map_or(0.0, |index| handle.reset_param(index))
    })
}

unsafe extern "C" fn drain_param_changes(
    handle: HandlePtr,
    context: *mut c_void,
    changed: Option<unsafe extern "C" fn(*mut c_void, u32, f64)>,
) {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return;
    };
    guard("nova_editor_handle drain_param_changes", (), || {
        handle.drain_param_changes(|index, plain| {
            if let Some(changed) = changed {
                // SAFETY: the editor's callback with its own context.
                unsafe { changed(context, index as u32, plain) };
            }
        });
    })
}

unsafe extern "C" fn send_to_dsp(handle: HandlePtr, message: *const NovaMessage) -> bool {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return false;
    };
    guard("nova_editor_handle send_to_dsp", false, || {
        // SAFETY: the editor's message, or null.
        let Some(message) = (unsafe { message.as_ref() }) else {
            return false;
        };
        handle.send_to_dsp(Message {
            tag: message.tag,
            values: message.values,
        })
    })
}

unsafe extern "C" fn drain_messages(
    handle: HandlePtr,
    context: *mut c_void,
    received: Option<unsafe extern "C" fn(*mut c_void, *const NovaMessage)>,
) {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return;
    };
    guard("nova_editor_handle drain_messages", (), || {
        handle.drain_messages(|message| {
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

unsafe extern "C" fn request_param_menu(handle: HandlePtr, index: u32, x: f64, y: f64) {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return;
    };
    guard("nova_editor_handle request_param_menu", (), || {
        if let Some(index) = param(handle, index) {
            handle.request_param_menu(index, x, y);
        }
    })
}

unsafe extern "C" fn plugin_format(handle: HandlePtr) -> u32 {
    // SAFETY: a handle the editor holds.
    let Some(handle) = (unsafe { editor_handle(handle) }) else {
        return 0;
    };
    guard("nova_editor_handle plugin_format", 0, || {
        u32::from(handle.plugin_format().to_u8())
    })
}
