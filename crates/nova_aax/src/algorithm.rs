//! The algorithm: Nova's context block and the Native process callback.
//!
//! Every member of a context block is pointer-sized, and a member's field index is its
//! position. The host fills each block per instance. The algorithm reaches the instance
//! through a private-data field that the data model's `ResetFieldData` points at it, which
//! a Native plug-in may do because its data model and algorithm share memory. Parameter
//! values, the master bypass among them, reach it through the instance too; only the
//! packet that says when they may do so travels through a data-in port
//! ([`crate::instance::ReleasePacket`]).
//!
//! The callback is real-time safe: no allocation, no lock it can wait on (the processing
//! state is `try_lock`ed), no system call. Whenever a block is not processed (the state
//! is busy, the processor answered an error, something panicked in this block or an
//! earlier one, the buffers can't be bound), every output channel the host gave the
//! instance is zeroed, so the host never plays what was left in its buffers.

use std::ffi::c_void;
use std::sync::atomic::Ordering;

use nova_format_runtime::Outcome;
use nova_plugin_api::{
    AudioPortBuffer, AudioProcessBuffer, EventLists, InputEvents, OutputEvent, OutputEvents,
    ProcessContext,
};

use crate::instance::{
    Instance, MAX_FRAMES, Proc, ReleasePacket, Sink, Source, param_event, queue_edits,
};
use crate::sys::{AAX_CFieldIndex, AAX_CMidiPacket, AAX_IMIDINode};

/// Nova's algorithm context. Field order is the field indices the describe phase
/// registers; AAX allows no gaps, so a field a component doesn't use is registered as
/// private data of one pointer.
#[repr(C)]
pub(crate) struct Context {
    audio_in: *const *const f32,
    audio_out: *const *mut f32,
    buffer_length: *const i32,
    midi_in: *mut AAX_IMIDINode,
    midi_out: *mut AAX_IMIDINode,
    /// Private data holding the instance pointer.
    instance: *const InstanceSlot,
    /// The meter taps: one float per meter, written each block.
    meters: *const *mut f32,
    /// The side-chain's position among the inputs; 0 when nothing is connected.
    sidechain: *const i32,
    /// The data-in port of the packet that releases the host's values.
    release: *const ReleasePacket,
}

/// The private data block of [`Context::instance`].
#[repr(C)]
pub(crate) struct InstanceSlot(pub(crate) *const Instance);

const POINTER: usize = std::mem::size_of::<*const c_void>();

pub(crate) mod field {
    use super::{AAX_CFieldIndex, Context, POINTER};
    use std::mem::offset_of;

    const fn index(offset: usize) -> AAX_CFieldIndex {
        (offset / POINTER) as AAX_CFieldIndex
    }

    pub(crate) const AUDIO_IN: AAX_CFieldIndex = index(offset_of!(Context, audio_in));
    pub(crate) const AUDIO_OUT: AAX_CFieldIndex = index(offset_of!(Context, audio_out));
    pub(crate) const BUFFER_LENGTH: AAX_CFieldIndex = index(offset_of!(Context, buffer_length));
    pub(crate) const MIDI_IN: AAX_CFieldIndex = index(offset_of!(Context, midi_in));
    pub(crate) const MIDI_OUT: AAX_CFieldIndex = index(offset_of!(Context, midi_out));
    pub(crate) const INSTANCE: AAX_CFieldIndex = index(offset_of!(Context, instance));
    pub(crate) const METERS: AAX_CFieldIndex = index(offset_of!(Context, meters));
    pub(crate) const SIDECHAIN: AAX_CFieldIndex = index(offset_of!(Context, sidechain));
    pub(crate) const RELEASE: AAX_CFieldIndex = index(offset_of!(Context, release));
}

/// Size of the private data registered for the fields a component doesn't use.
pub(crate) const UNUSED_FIELD_SIZE: i32 = POINTER as i32;

/// The Native process procedure: one call for a range of instances' contexts.
///
/// # Safety
///
/// The host calls this with the range of context pointers of the instances it renders,
/// each pointing at a context block laid out as the component described it and filled
/// for this call.
pub(crate) unsafe extern "C" fn process(
    contexts_begin: *const *mut c_void,
    contexts_end: *const c_void,
) {
    let end = contexts_end.cast::<*mut Context>();
    let mut cursor = contexts_begin.cast::<*mut Context>();
    while cursor < end {
        // SAFETY: `cursor` is inside the host's range, whose entries each point at a
        // context block valid for the call.
        let context = unsafe { &**cursor };
        // SAFETY: the context is the host's for this call.
        if let Some((instance, frames)) = unsafe { target(context) } {
            // One latch for the whole block: a panic in the processor, in a parameter
            // query the backend makes for it, or in the backend's own code leaves the
            // processing state half-written all the same.
            let processed = instance.fault.run("aax algorithm", || {
                // SAFETY: the context is the host's for this call and belongs to
                // `instance`.
                unsafe { process_one(context, instance, frames) }
            });
            if processed != Outcome::Ran(true) {
                // SAFETY: the context is the host's for this call and belongs to
                // `instance`.
                unsafe { silence(context, instance, frames) };
            }
        }
        // SAFETY: `cursor < end`, so one past it is at most the end of the range.
        cursor = unsafe { cursor.add(1) };
    }
}

/// The instance a context belongs to and the block's length. `None` before the data
/// model has pointed the context at its instance: until then there is no stem
/// configuration to tell how many output channels the host's array has, so nothing can
/// be written.
///
/// # Safety
///
/// `context` is a context block the host filled for this call.
unsafe fn target(context: &Context) -> Option<(&Instance, usize)> {
    // SAFETY: the buffer-length field points at the host's frame count, or is null.
    let frames = unsafe { context.buffer_length.as_ref() }.map_or(0, |&length| length.max(0));
    // SAFETY: the private-data field points at the slot the host allocated at the size
    // the component registered, zeroed until the data model's `ResetFieldData` wrote
    // the instance into it.
    let instance = unsafe { context.instance.as_ref() }?.0;
    // SAFETY: the slot holds null or the pointer of the data model's `Arc<Instance>`,
    // and the host stops processing a context before it uninitialises that data model.
    let instance = unsafe { instance.as_ref() }?;
    Some((instance, frames as usize))
}

/// Runs one block if the processing state is free. False when the host's outputs were
/// not (all) written and must be silenced.
///
/// # Safety
///
/// `context` is a context block the host filled for this call, and `instance` and
/// `frames` are its [`target`].
unsafe fn process_one(context: &Context, instance: &Instance, frames: usize) -> bool {
    // Counted before the lock, so a block that finds the main thread flushing still
    // tells it the algorithm runs: it doesn't flush again at the next tick.
    instance.blocks.fetch_add(1, Ordering::Release);
    // The buffers here are sized for AAX's largest block; a longer one is refused whole.
    frames <= MAX_FRAMES as usize
        && instance.proc.try_lock().is_some_and(|mut proc| {
            // SAFETY: the context is the host's for this call, sized for the
            // instance's stem configuration.
            unsafe { process_block(instance, &mut proc, context, frames as u32) }
        })
}

/// Zeroes `frames` samples of every output channel the host gave the instance.
///
/// # Safety
///
/// `context` is the host's for this call and belongs to `instance`: its output array
/// has `instance.routing.aax_outputs` channels (the main stem's and the accepted aux
/// stems'), each null or at least `frames` samples long.
unsafe fn silence(context: &Context, instance: &Instance, frames: usize) {
    if context.audio_out.is_null() {
        return;
    }
    for channel in 0..instance.routing.aax_outputs as usize {
        // SAFETY: `channel` is below the array's channel count (the caller's guarantee).
        let output = unsafe { *context.audio_out.add(channel) };
        if !output.is_null() {
            // SAFETY: a host output channel of at least `frames` samples, which nothing
            // else references during this call.
            unsafe { std::slice::from_raw_parts_mut(output, frames) }.fill(0.0);
        }
    }
}

/// Writes the output channels no port of the plug-in writes: a copy of the input each
/// passes through, or silence.
///
/// # Safety
///
/// As [`silence`], for `routing`, the instance's; the input array likewise has the stem's
/// input channels, each null or at least `frames` samples long.
unsafe fn fill_unwritten(context: &Context, routing: &crate::routing::Routing, frames: usize) {
    if context.audio_out.is_null() {
        return;
    }
    for &(channel, source) in &routing.unwritten {
        // SAFETY: `channel` is below the output array's channel count (the routing's).
        let output = unsafe { *context.audio_out.add(channel as usize) };
        if output.is_null() {
            continue;
        }
        // SAFETY: the routing only names channels of the stem's input array.
        let input = source.map_or(std::ptr::null(), |index| unsafe {
            aax_input(context, index)
        });
        if input.is_null() {
            // SAFETY: a host output channel of at least `frames` samples.
            unsafe { std::slice::from_raw_parts_mut(output, frames) }.fill(0.0);
        } else {
            // SAFETY: both are host channels of at least `frames` samples; a host that
            // processes in place gives the same buffer for both, which `copy` allows.
            unsafe { std::ptr::copy(input, output, frames) };
        }
    }
}

/// Runs one block. False when the host's outputs were not (all) written and must be
/// silenced.
///
/// # Safety
///
/// As [`silence`]; the input array likewise has the stem's input channels, and `frames`
/// is at most [`MAX_FRAMES`].
unsafe fn process_block(
    instance: &Instance,
    proc: &mut Proc,
    context: &Context,
    frames: u32,
) -> bool {
    let length = frames as usize;
    let routing = &instance.routing;
    let sidechain = if instance.aax.sidechain_port.is_some() {
        // SAFETY: a component with a side-chain registered this field as its side-chain
        // input, so it points at the host's index for it, or is null.
        unsafe { context.sidechain.as_ref() }.map_or(0, |&index| index)
    } else {
        0
    };
    // The host's inputs are copied, so no input aliases an output the plug-in writes.
    for (port, sources) in routing.inputs.iter().enumerate() {
        for (channel, source) in sources.iter().enumerate() {
            let buffer = &mut proc.input_buffers[port][channel][..length];
            let from = match *source {
                // SAFETY: the routing only names channels of the stem's input array.
                Source::Aax(index) => unsafe { aax_input(context, index) },
                // The host gives the side-chain's index into the inputs; 0 is none.
                // SAFETY: the host's own index into its input array.
                Source::Sidechain if sidechain > 0 => unsafe {
                    aax_input(context, sidechain as u32)
                },
                _ => std::ptr::null(),
            };
            if from.is_null() {
                buffer.fill(0.0);
            } else {
                // SAFETY: a host input channel of at least `frames` samples, read-only
                // for the call.
                buffer.copy_from_slice(unsafe { std::slice::from_raw_parts(from, length) });
            }
            proc.input_pointers[port][channel] = buffer.as_mut_ptr();
        }
    }
    for (port, sinks) in routing.outputs.iter().enumerate() {
        for (channel, sink) in sinks.iter().enumerate() {
            let pointer = match *sink {
                Sink::Aax(index) if !context.audio_out.is_null() => {
                    // SAFETY: the routing's AAX sinks are all below `aax_outputs`, the
                    // output array's channel count.
                    unsafe { *context.audio_out.add(index as usize) }
                }
                _ => std::ptr::null_mut(),
            };
            proc.output_pointers[port][channel] = if pointer.is_null() {
                proc.output_scratch[port][channel].as_mut_ptr()
            } else {
                pointer
            };
        }
    }

    let bypassed = instance.backend_bypassed();
    if proc
        .bypass
        .as_ref()
        .is_some_and(|bypass| bypass.skips_processor(bypassed))
    {
        // The plug-in still takes the values the host sets: left queued, they would
        // stall every state save and in time overflow the queue.
        if instance.to_audio.has_pending() {
            // A flush the plug-in refuses can't be reported from this thread, and the
            // bypass doesn't depend on it.
            let _ = instance.flush_queued(proc);
        }
        // SAFETY: the output pointers were bound just above, each to `length` samples.
        unsafe { apply_bypass(proc, bypassed, length) };
        // SAFETY: the context is the host's for this call, sized for the instance's stem.
        unsafe { fill_unwritten(context, &instance.routing, length) };
        // SAFETY: the context is the host's for this call.
        unsafe { write_meters(instance, context) };
        return true;
    }

    // SAFETY: the component registered this field as a data-in port of one packet, so it
    // points at the port's latest packet (zeroed until the first), or is null.
    let packet = unsafe { context.release.as_ref() }.copied();
    let mut block = proc.queue.begin();
    let taken = instance
        .to_audio
        .drain_released(&mut proc.gate, packet, frames, |change| {
            block.push(param_event(change));
        });
    // The MIDI input node, in a component that takes MIDI (otherwise the field is unused
    // private data).
    let midi_in = if instance.aax.midi_input {
        context.midi_in
    } else {
        std::ptr::null_mut()
    };
    // SAFETY: a component that takes MIDI registered this field as its input node, so
    // it is the host's node, valid for the call, or null.
    if let Some(node) = unsafe { midi_in.as_mut() } {
        // SAFETY: the node is live and starts with its vtable pointer; the stream it
        // returns is valid for the call, or null.
        let stream = unsafe { ((*node.vtbl).GetNodeBuffer)((node as *mut AAX_IMIDINode).cast()) };
        // SAFETY: the node's stream, valid for the call, or null.
        if let Some(stream) = unsafe { stream.as_ref() }
            && !stream.mBuffer.is_null()
        {
            // SAFETY: the stream holds `mBufferSize` packets at `mBuffer`.
            let packets =
                unsafe { std::slice::from_raw_parts(stream.mBuffer, stream.mBufferSize as usize) };
            let dropped = crate::midi::read_input(packets, frames, &mut proc.sysex_in, &mut block);
            if dropped > 0 {
                nova_log::rtwarn!("aax: {dropped} SysEx messages dropped");
            }
        }
    }
    if block.dropped() > 0 {
        nova_log::rtwarn!("aax: {} input events dropped", block.dropped());
    }
    let transport = instance.transport.as_ref().map(|host| {
        crate::transport::transport_event(
            host,
            instance.sample_rate,
            instance.recording.load(Ordering::Relaxed),
        )
    });
    let ports = |pointers: &mut Vec<Vec<*mut f32>>| -> PortArrays {
        let mut arrays = PortArrays::default();
        for (index, port) in pointers.iter_mut().enumerate() {
            if index < arrays.ports.len() {
                arrays.ports[index] = AudioPortBuffer {
                    data32: port.as_mut_ptr(),
                    data64: std::ptr::null_mut(),
                    channel_count: port.len() as u32,
                    latency: 0,
                    constant_mask: 0,
                };
                arrays.count = index + 1;
            }
        }
        arrays
    };
    let inputs = ports(&mut proc.input_pointers);
    let mut outputs = ports(&mut proc.output_pointers);
    // SAFETY: every channel pointer was bound above to `frames` samples: the backend's
    // own buffers or the host's outputs, none overlapping.
    let audio = unsafe {
        AudioProcessBuffer::from_raw_buffers(
            &inputs.ports[..inputs.count],
            &mut outputs.ports[..outputs.count],
            frames,
        )
    };
    proc.output.clear();
    let audio = match audio {
        Ok(audio) => audio,
        Err(error) => {
            nova_log::rtwarn!("aax: the buffers were refused: {error}");
            return false;
        }
    };
    let Some(active) = proc.active.as_mut() else {
        return false;
    };
    let process_context = ProcessContext::new(
        frames,
        audio,
        EventLists {
            input: InputEvents::from_slice(block.events()),
            output: OutputEvents::from_buffer(&mut proc.output),
        },
        transport,
    );
    // A panic unwinds to the latch around the block (`process`): what the processor left
    // in the event buffer and the meters is not trusted.
    let answer = active.process(process_context);
    instance.to_audio.taken(taken);
    // SAFETY: the output pointers were bound above, each to `length` samples.
    unsafe { apply_bypass(proc, bypassed, length) };
    queue_edits(&instance.edits, &mut proc.gestures, &proc.output);
    if instance.aax.midi_output && !context.midi_out.is_null() {
        for event in proc.output.iter() {
            // SAFETY: a component that sends MIDI registered this field as its output
            // node, so it is the host's live node.
            unsafe { post_midi(context.midi_out, &event) };
        }
    }
    // SAFETY: the context is the host's for this call, sized for the instance's stem.
    unsafe { fill_unwritten(context, &instance.routing, length) };
    // SAFETY: the context is the host's for this call.
    unsafe { write_meters(instance, context) };
    instance.fault.block_result("aax", answer).is_some()
}

/// Up to this many ports per direction; the rest read silence and write nowhere.
const MAX_PORTS: usize = 32;

const NO_PORT: AudioPortBuffer = AudioPortBuffer {
    data32: std::ptr::null_mut(),
    data64: std::ptr::null_mut(),
    channel_count: 0,
    latency: 0,
    constant_mask: 0,
};

/// One block's port arrays, on the stack.
struct PortArrays {
    ports: [AudioPortBuffer; MAX_PORTS],
    count: usize,
}

impl Default for PortArrays {
    fn default() -> Self {
        Self {
            ports: [NO_PORT; MAX_PORTS],
            count: 0,
        }
    }
}

/// The host's input channel `index`, null when it gave no inputs.
///
/// # Safety
///
/// `context` is the host's for this call and `index` is a channel of its input array.
unsafe fn aax_input(context: &Context, index: u32) -> *const f32 {
    if context.audio_in.is_null() {
        return std::ptr::null();
    }
    // SAFETY: `index` is inside the input array (the caller's guarantee).
    unsafe { *context.audio_in.add(index as usize) }
}

/// The backend's bypass, when the plug-in has none of its own ([`crate::bypass`]).
///
/// # Safety
///
/// Every pointer in `proc.output_pointers` was bound for this block to `length`
/// samples nothing else references.
unsafe fn apply_bypass(proc: &mut Proc, bypassed: bool, length: usize) {
    let Proc {
        bypass,
        input_buffers,
        output_pointers,
        ..
    } = proc;
    if let Some(bypass) = bypass {
        let main = input_buffers.first().map_or(&[][..], Vec::as_slice);
        // SAFETY: guaranteed by the caller; inputs were copied into the backend's
        // buffers, so none aliases an output.
        unsafe { bypass.apply(bypassed, main, output_pointers, length) };
    }
}

/// Each meter's tap: the parameter's normalized value, or for a gain-reduction meter its
/// distance from the default (no reduction).
///
/// # Safety
///
/// `context` is the host's for this call and belongs to `instance`.
unsafe fn write_meters(instance: &Instance, context: &Context) {
    if instance.aax.meters.is_empty() || context.meters.is_null() {
        return;
    }
    // SAFETY: a component with meters registered this field as its meter taps, so it
    // points at the host's pointer to them.
    let taps = unsafe { *context.meters };
    if taps.is_null() {
        return;
    }
    for (index, meter) in instance.aax.meters.iter().enumerate() {
        let Some(info) = instance.meter_info(index) else {
            continue;
        };
        let value = instance
            .caps
            .params
            .get_value(meter.param_id)
            .unwrap_or(info.default_value);
        let normalized = crate::params::to_normalized(info, value);
        let tap = if crate::describe::is_reduction_meter(meter.meter_type) {
            (normalized - crate::params::to_normalized(info, info.default_value)).abs()
        } else {
            normalized
        };
        // SAFETY: the host allocates one float per meter the component registered, and
        // `index` counts those meters.
        unsafe { taps.add(index).write(tap as f32) };
    }
}

/// Posts one of the plug-in's output events to the host's MIDI output node: a channel
/// message or a note as one packet, SysEx as a run of them.
///
/// # Safety
///
/// `node` is the host's live MIDI output node.
unsafe fn post_midi(node: *mut AAX_IMIDINode, event: &OutputEvent<'_>) {
    // A refused packet (the host's queue is full) is lost: the audio thread can't wait
    // for room.
    let post = |time: u32, data: [u8; 4], length: u32| {
        let mut packet = AAX_CMidiPacket {
            mTimestamp: time,
            mLength: length,
            mData: data,
            mIsImmediate: 0,
        };
        // SAFETY: the node is live (the caller's guarantee) and starts with its vtable
        // pointer; the packet is copied during the call.
        unsafe { ((*(*node).vtbl).PostMIDIPacket)(node.cast(), &mut packet) };
    };
    match event {
        OutputEvent::Midi(event) => {
            let length = crate::midi::channel_message_length(event.data[0]);
            if length > 0 {
                post(
                    event.time,
                    [event.data[0], event.data[1], event.data[2], 0],
                    length,
                );
            }
        }
        OutputEvent::NoteOn(note) | OutputEvent::NoteOff(note) => {
            let channel = note.channel.clamp(0, 15) as u8;
            let key = note.key.clamp(0, 127) as u8;
            let data = if matches!(event, OutputEvent::NoteOn(_)) {
                nova_midi::message::note_on_unit(channel, key, note.velocity)
            } else {
                nova_midi::message::note_off_unit(channel, key, note.velocity)
            };
            post(note.time, [data[0], data[1], data[2], 0], 3);
        }
        OutputEvent::MidiSysex(sysex) => {
            for (data, length) in crate::midi::sysex_packets(sysex.data) {
                post(sysex.time, data, length);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::Routing;

    const STEREO: u32 = (0x7F02 << 16) | 2;

    fn context(inputs: &[*const f32], outputs: &[*mut f32]) -> Context {
        Context {
            audio_in: inputs.as_ptr(),
            audio_out: outputs.as_ptr(),
            buffer_length: std::ptr::null(),
            midi_in: std::ptr::null_mut(),
            midi_out: std::ptr::null_mut(),
            instance: std::ptr::null(),
            meters: std::ptr::null(),
            sidechain: std::ptr::null(),
            release: std::ptr::null(),
        }
    }

    #[test]
    fn a_plugin_without_audio_passes_its_stem_through() {
        let routing = Routing::new(&[], &[], (STEREO, STEREO), (None, None), None, &[]);
        let input = [vec![0.5f32; 8], vec![-0.5; 8]];
        let mut output = [vec![9.0f32; 8], vec![9.0; 8]];
        let inputs = [input[0].as_ptr(), input[1].as_ptr()];
        let outputs = [output[0].as_mut_ptr(), output[1].as_mut_ptr()];
        // SAFETY: two input and two output channels of 8 samples, alive for the call.
        unsafe { fill_unwritten(&context(&inputs, &outputs), &routing, 8) };
        assert_eq!(output, input);
    }

    #[test]
    fn in_place_buffers_pass_through_unchanged() {
        let routing = Routing::new(&[], &[], (STEREO, STEREO), (None, None), None, &[]);
        let mut buffers = [vec![0.25f32; 8], vec![0.75; 8]];
        let outputs = [buffers[0].as_mut_ptr(), buffers[1].as_mut_ptr()];
        let inputs = outputs.map(|pointer| pointer.cast_const());
        // SAFETY: as above, with each output the input's own buffer.
        unsafe { fill_unwritten(&context(&inputs, &outputs), &routing, 8) };
        assert_eq!(buffers, [vec![0.25; 8], vec![0.75; 8]]);
    }

    #[test]
    fn a_channel_a_narrower_port_leaves_is_silenced() {
        let routing = Routing::new(&[1], &[1], (STEREO, STEREO), (None, None), None, &[]);
        let input = [vec![0.5f32; 8], vec![0.5; 8]];
        let mut output = [vec![9.0f32; 8], vec![9.0; 8]];
        let inputs = [input[0].as_ptr(), input[1].as_ptr()];
        let outputs = [output[0].as_mut_ptr(), output[1].as_mut_ptr()];
        // SAFETY: as above.
        unsafe { fill_unwritten(&context(&inputs, &outputs), &routing, 8) };
        assert_eq!(
            output[0], [9.0; 8],
            "the plug-in's own channel is left to it"
        );
        assert_eq!(output[1], [0.0; 8]);
    }
}
