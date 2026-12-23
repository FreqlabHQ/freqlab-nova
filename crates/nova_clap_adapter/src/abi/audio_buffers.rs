use std::mem::{align_of, offset_of, size_of};
use std::ptr::NonNull;

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::process::clap_process;

use nova_plugin_api::{AudioBufferError, AudioPortBuffer, AudioProcessBuffer};

// The core's port buffer has CLAP's layout, so the host's arrays pass through as they are.
const _: () = {
    assert!(size_of::<AudioPortBuffer>() == size_of::<clap_audio_buffer>());
    assert!(align_of::<AudioPortBuffer>() == align_of::<clap_audio_buffer>());
    assert!(offset_of!(AudioPortBuffer, data32) == offset_of!(clap_audio_buffer, data32));
    assert!(offset_of!(AudioPortBuffer, data64) == offset_of!(clap_audio_buffer, data64));
    assert!(
        offset_of!(AudioPortBuffer, channel_count) == offset_of!(clap_audio_buffer, channel_count)
    );
    assert!(offset_of!(AudioPortBuffer, latency) == offset_of!(clap_audio_buffer, latency));
    assert!(
        offset_of!(AudioPortBuffer, constant_mask) == offset_of!(clap_audio_buffer, constant_mask)
    );
};

/// The host's port arrays as the core's buffer view, bound to the callback. Port and channel
/// layout is not interpreted here: alias detection and sample type checks are
/// `AudioProcessBuffer`'s.
///
/// # Safety
///
/// `process` must be the host's block for the running `process` call (port arrays of the
/// stated counts, each channel valid for `frames_count` samples), with no other view of
/// its buffers alive.
pub(super) unsafe fn audio_buffers(
    process: &clap_process,
) -> Result<AudioProcessBuffer<'_>, AudioBufferError> {
    let (inputs, input_count) = port_array(
        process.audio_inputs.cast::<AudioPortBuffer>().cast_mut(),
        process.audio_inputs_count,
    )?;
    let (outputs, output_count) = port_array(
        process.audio_outputs.cast::<AudioPortBuffer>(),
        process.audio_outputs_count,
    )?;
    // SAFETY: each array is `count` port buffers long per the caller (or empty, with a
    // dangling pointer), and the layout assertions above make a `clap_audio_buffer` an
    // `AudioPortBuffer`. The inputs are only read; the host lends the outputs to this
    // callback alone.
    let (inputs, outputs) = unsafe {
        (
            std::slice::from_raw_parts(inputs.as_ptr(), input_count),
            std::slice::from_raw_parts_mut(outputs.as_ptr(), output_count),
        )
    };
    // SAFETY: the host's channel arrays and channels are valid for the callback (caller).
    unsafe { AudioProcessBuffer::from_raw_buffers(inputs, outputs, process.frames_count) }
}

/// A host port array as a pointer and length fit for a slice: an empty array may come with
/// a null pointer, a non-empty one may not.
fn port_array(
    data: *mut AudioPortBuffer,
    count: u32,
) -> Result<(NonNull<AudioPortBuffer>, usize), AudioBufferError> {
    match NonNull::new(data) {
        Some(data) => Ok((data, count as usize)),
        None if count == 0 => Ok((NonNull::dangling(), 0)),
        None => Err(AudioBufferError::InvalidPortBuffer),
    }
}

/// Zeroes every output channel of a block whose buffers were refused for aliasing (the host
/// plays whatever is left in them). Writes through the raw pointers without forming slices,
/// so the overlap that got the block refused can't be turned into overlapping references.
/// Only for [`AudioBufferError::AliasedOutputBuffer`] and
/// [`AudioBufferError::AliasedInputBuffer`]: those are reported after every port and
/// channel pointer was checked to be non-null.
///
/// # Safety
///
/// `process` comes from the host's `process` call, whose channel pointers are valid for
/// `frames_count` samples.
pub(super) unsafe fn silence_refused_outputs(process: &clap_process, error: AudioBufferError) {
    if !matches!(
        error,
        AudioBufferError::AliasedOutputBuffer | AudioBufferError::AliasedInputBuffer
    ) || process.audio_outputs.is_null()
    {
        return;
    }
    let frames = process.frames_count as usize;
    for port in 0..process.audio_outputs_count as usize {
        // SAFETY: the port array holds `audio_outputs_count` buffers (checked non-null).
        let buffer = unsafe { &*process.audio_outputs.add(port) };
        for channel in 0..buffer.channel_count as usize {
            // SAFETY: validated non-null channel arrays of `channel_count` pointers, each
            // valid for `frames` samples; `write_bytes` makes no reference to them.
            unsafe {
                if !buffer.data32.is_null() {
                    let samples = *buffer.data32.add(channel);
                    if !samples.is_null() {
                        std::ptr::write_bytes(samples, 0, frames);
                    }
                }
                if !buffer.data64.is_null() {
                    let samples = *buffer.data64.add(channel);
                    if !samples.is_null() {
                        std::ptr::write_bytes(samples, 0, frames);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_refused_for_aliasing_has_its_outputs_silenced() {
        let mut shared = [1.0_f32; 8];
        let mut channels = [shared.as_mut_ptr(), shared.as_mut_ptr()];
        let mut outputs = [clap_audio_buffer {
            data32: channels.as_mut_ptr(),
            data64: std::ptr::null_mut(),
            channel_count: 2,
            latency: 0,
            constant_mask: 0,
        }];
        let process = clap_process {
            steady_time: 0,
            frames_count: 8,
            transport: std::ptr::null(),
            audio_inputs: std::ptr::null(),
            audio_outputs: outputs.as_mut_ptr(),
            audio_inputs_count: 0,
            audio_outputs_count: 1,
            in_events: std::ptr::null(),
            out_events: std::ptr::null(),
        };
        // SAFETY: `process` describes one port of two channels, each (the same) eight
        // samples, with no other view alive.
        let error = unsafe { audio_buffers(&process) }.expect_err("aliased");
        assert_eq!(error, AudioBufferError::AliasedOutputBuffer);
        // SAFETY: as above.
        unsafe { silence_refused_outputs(&process, error) };
        assert_eq!(shared, [0.0; 8]);
    }
}
