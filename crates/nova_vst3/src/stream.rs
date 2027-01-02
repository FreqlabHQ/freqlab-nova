//! The host's `IBStream`: what it says about a state stream, and writing to one.

use std::ffi::c_char;

use vst3::ComRef;
use vst3::Steinberg::Vst::TChar;
use vst3::Steinberg::kResultOk;
use vst3::Steinberg::{IBStream, IBStreamTrait, int32};

use crate::text::read_utf16;

/// What the host says about a state stream (`IStreamAttributes`): where it comes from, and a
/// preset file's name and path. Empty for a host that says nothing.
///
/// # Safety
///
/// `stream` must be null or a valid `IBStream` for the call.
pub(crate) unsafe fn stream_context(stream: *mut IBStream) -> nova_plugin_api::StateContext {
    use nova_plugin_api::{StateContext, StateKind};
    use vst3::Steinberg::Vst::PresetAttributes::{kFilePathStringType, kName, kStateType};
    use vst3::Steinberg::Vst::{IStreamAttributes, IStreamAttributesTrait};
    let mut context = StateContext::default();
    // SAFETY: guaranteed by the caller.
    let Some(attributes) =
        unsafe { ComRef::from_raw(stream) }.and_then(|stream| stream.cast::<IStreamAttributes>())
    else {
        return context;
    };
    // SAFETY: the host's attribute list for the call, or null.
    let Some(list) = (unsafe { ComRef::from_raw(attributes.getAttributes()) }) else {
        return context;
    };
    let text = |key: *const c_char| {
        // SAFETY: the host's list for the call; the keys are the SDK's static strings.
        unsafe { attribute_text::<1024>(&list, key) }.filter(|text| !text.is_empty())
    };
    context.kind = text(kStateType).map(|kind| match kind.as_str() {
        "Default" => StateKind::Default,
        // A track preset restores a whole channel, as a project does.
        "Project" | "TrackPreset" => StateKind::Project,
        _ => StateKind::Preset,
    });
    context.preset_name = text(kName);
    context.preset_path = text(kFilePathStringType).map(std::path::PathBuf::from);
    context
}

/// A string attribute of at most `N` UTF-16 units, `None` when the list has none.
///
/// # Safety
///
/// `list` must be live for the call and `key` a NUL-terminated string.
pub(crate) unsafe fn attribute_text<const N: usize>(
    list: &ComRef<'_, vst3::Steinberg::Vst::IAttributeList>,
    key: *const c_char,
) -> Option<String> {
    use vst3::Steinberg::Vst::IAttributeListTrait;
    // Room for a host that reads the size as units (`quirks::attribute_buffer_units`).
    let mut value = vec![0 as TChar; crate::quirks::attribute_buffer_units(N)];
    // SAFETY: the caller's contract; the buffer is writable for twice the byte size
    // passed.
    let found = unsafe { list.getString(key, value.as_mut_ptr(), (N * size_of::<TChar>()) as u32) }
        == kResultOk;
    // SAFETY: the buffer is `value.len()` units long whether or not the host terminated
    // it; a host that kept to the size left the rest zero.
    found
        .then(|| unsafe { read_utf16(value.as_ptr(), value.len()) })
        .flatten()
}

/// Writes all of `bytes` to a host stream.
///
/// # Safety
///
/// `stream` must be null or a valid `IBStream` for the call.
pub(crate) unsafe fn write_stream(stream: *mut IBStream, bytes: &[u8]) -> bool {
    // SAFETY: guaranteed by the caller.
    let Some(stream) = (unsafe { ComRef::from_raw(stream) }) else {
        return false;
    };
    let mut written_total = 0;
    while written_total < bytes.len() {
        let chunk = &bytes[written_total..];
        let len = chunk.len().min(i32::MAX as usize) as int32;
        let mut written: int32 = 0;
        // SAFETY: the stream only reads `len` bytes of `chunk`.
        let result = unsafe { stream.write(chunk.as_ptr().cast_mut().cast(), len, &mut written) };
        if result != kResultOk || written <= 0 {
            return false;
        }
        written_total += written as usize;
    }
    true
}
