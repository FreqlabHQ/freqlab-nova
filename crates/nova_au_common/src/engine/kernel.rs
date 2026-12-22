//! The render kernel: the buses' buffers, the plugin's ports bound to the bus channels in
//! the plugin's order, the host's events and transport in, and the plugin's edits and MIDI
//! out. One per activation, made off the render thread with everything a render uses:
//! rendering allocates nothing and only ever tries the event queue's lock.
//!
//! A front end drives it through [`Kernel::render`] and supplies what its API version does
//! differently as a [`RenderHost`]: where inputs are pulled from, how the transport is
//! read, where MIDI goes.
//!
//! The usual render is one output bus whose buffers the host supplies and reuses from
//! block to block. That render binds the plugin's channel pointers straight to the host's
//! buffers and, while no pointer moves, keeps the verdict of the last buffer check
//! ([`ValidatedBuffers`]) instead of checking again.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::Ordering;

use nova_format_runtime::{
    Held, MAX_BLOCK_EVENTS, MAX_OPEN_GESTURES, MAX_SYSEX_BYTES, OpenGestures, Outcome,
};
use nova_plugin_api::{
    ActiveProcessor, AudioPortBuffer, AudioProcessBuffer, EventBuffer, EventLists, InputEventQueue,
    InputEvents, OutputEvent, OutputEvents, ParamFlushContext, ProcessContext, TransportEvent,
    ValidatedBuffers,
};

use super::{Announce, Edit, Engine};
use crate::buffers::{BufferList, Supplied, check_host_buffers};
use crate::elements::Buses;
use crate::midi::{self, Dialect, MidiOutput};
use crate::params::ParamTable;
use crate::pending::{Pending, Taken};
use crate::sys::{
    AudioBuffer, AudioBufferList, AudioTimeStamp, AudioUnitRenderActionFlags,
    nanoseconds_per_host_tick,
};

/// `kAudioUnitRenderAction_OutputIsSilence`.
const OUTPUT_IS_SILENCE: u32 = AudioUnitRenderActionFlags::UnitRenderAction_OutputIsSilence.0;
const SAMPLE_TIME_VALID: u32 = crate::sys::AudioTimeStampFlags::SampleTimeValid.bits();
const HOST_TIME_VALID: u32 = crate::sys::AudioTimeStampFlags::HostTimeValid.bits();

/// One bus's buffers: its list, and its own samples when it keeps any.
struct Bus {
    channels: u32,
    /// `channels × max_frames` samples of up to 8 bytes (Float32 or Float64); empty for an
    /// input the host said not to allocate for.
    storage: Vec<f64>,
    list: BufferList,
}

impl Bus {
    fn new(channels: u32, frames: usize, allocate: bool) -> Self {
        Self {
            channels,
            storage: if allocate {
                vec![0.0; channels as usize * frames]
            } else {
                Vec::new()
            },
            list: BufferList::new(channels),
        }
    }

    /// Where `channel`'s own samples start, for buses of `frames` samples of
    /// `sample_bytes`; null when the bus keeps none or has no such channel.
    fn own_channel(&mut self, channel: u32, frames: usize, sample_bytes: usize) -> *mut c_void {
        if self.storage.is_empty() || channel >= self.channels {
            return ptr::null_mut();
        }
        // In bounds: the storage holds `channels × frames` samples of 8 bytes, and
        // `sample_bytes` is at most 8.
        self.storage
            .as_mut_ptr()
            .cast::<u8>()
            .wrapping_add(channel as usize * frames * sample_bytes)
            .cast()
    }

    /// Points the list at the bus's own samples (null where it keeps none).
    fn point_own(&mut self, frames: usize, sample_bytes: usize, bytes: u32) {
        let base = self.storage.as_mut_ptr().cast::<u8>();
        let own = !self.storage.is_empty();
        self.list.point(
            |channel| {
                if own {
                    base.wrapping_add(channel as usize * frames * sample_bytes)
                        .cast()
                } else {
                    ptr::null_mut()
                }
            },
            bytes,
        );
    }
}

/// An input bus during a pull: the front end points its list and hands it to the host.
pub struct InputBus<'a> {
    bus: &'a mut Bus,
    frames: usize,
    sample_bytes: usize,
    bytes: u32,
}

impl std::fmt::Debug for InputBus<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputBus")
            .field("channels", &self.bus.channels)
            .field("frames", &self.frames)
            .field("sample_bytes", &self.sample_bytes)
            .finish_non_exhaustive()
    }
}

impl InputBus<'_> {
    /// Points the list at the bus's own samples for the host to fill, or at nothing when
    /// the host said the unit needn't allocate for this bus (it then supplies buffers).
    pub fn point_own(&mut self) {
        self.bus
            .point_own(self.frames, self.sample_bytes, self.bytes);
    }

    /// Points the list at nothing: an upstream unit supplies its own buffers.
    pub fn point_nothing(&mut self) {
        self.bus.list.point(|_| ptr::null_mut(), self.bytes);
    }

    /// The list to pull into.
    pub fn list(&mut self) -> *mut AudioBufferList {
        self.bus.list.as_mut_ptr()
    }
}

/// One render as the host asked for it.
#[derive(Debug)]
pub struct RenderCall<'a> {
    /// The host's `AudioUnitRenderActionFlags`; the kernel sets or clears
    /// `OutputIsSilence` on them.
    pub flags: &'a mut u32,
    /// The block's time stamp.
    pub time: &'a AudioTimeStamp,
    /// The output bus asked for.
    pub bus: usize,
    /// The block's length in samples.
    pub frames: u32,
    /// The host's buffers for `bus`, and what [`Kernel::check`] said of them.
    pub buffers: &'a mut [AudioBuffer],
    /// Whether every host buffer came with memory.
    pub supplied: Supplied,
    /// Whether a second render at one sample time is the same block asked again (another
    /// output bus, or a host reading it twice), to be served from what the first
    /// rendered. False renders the plugin for every call.
    pub stamp_identifies_block: bool,
}

/// Why a render was refused before the plugin ran; each backend answers its own status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderError {
    /// More frames than the unit was set up to render.
    TooManyFrames,
    /// The output bus asked for doesn't exist.
    NoSuchBus,
    /// The host passed a buffer count other than the bus's channel count.
    ChannelCount,
    /// A host buffer holds fewer bytes than the block needs.
    BufferTooSmall,
    /// The processor panicked in this block: the outputs are silent, and it is not
    /// called again until the next activation.
    Panicked,
}

/// What a front end does for a render. Every method runs on the render thread.
pub trait RenderHost {
    /// Queues the events the host passed with this render, before the kernel takes the
    /// queue.
    fn queue_events(&mut self, _pending: &mut Pending, _params: &ParamTable, _frames: u32) {}

    /// The events of a render that found the queue busy: another thread is copying events
    /// in or out, the render doesn't wait for it, and what the queue holds stays for the
    /// next block. A front end whose host passes events with the render takes those
    /// through a queue of its own, so they still arrive in the block they are timed for.
    fn events_without_queue(&mut self, taken: &mut Taken, _params: &ParamTable, _frames: u32) {
        taken.clear();
    }

    /// Fills in the host's transport; the kernel has set the clocks from the time stamp.
    /// Fields the host leaves unset keep their last values.
    fn transport(&mut self, transport: &mut TransportEvent, sample_rate: f64);

    /// Pulls input bus `index` for the block; false when the host has no audio for it.
    fn pull_input(
        &mut self,
        index: usize,
        input: &mut InputBus<'_>,
        flags: u32,
        time: &AudioTimeStamp,
        frames: u32,
    ) -> bool;

    /// The host bypasses a plugin that has no bypass parameter: the kernel passes the
    /// main input through instead of running it.
    fn passes_through(&self) -> bool {
        false
    }

    /// Hands output port `cable`'s MIDI for the block to the host.
    fn deliver_midi(&mut self, cable: usize, output: &MidiOutput, time: &AudioTimeStamp);
}

/// How running the plugin over a block ended.
enum Ran {
    /// To the end: the outputs hold the block.
    Whole,
    /// To an error ([`FaultLatch::block_result`](nova_format_runtime::FaultLatch::block_result)):
    /// the outputs may hold part of a block, and the events it sent stand.
    Failed,
    /// Not at all: the buffers were refused. The outputs hold whatever they held.
    Refused,
    /// The processor panicked, now or earlier. The outputs may hold part of a block.
    Faulted,
}

/// The processor's per-activation buffers and the bookkeeping that spans blocks.
pub struct Kernel {
    dialect: Dialect,
    /// The engine's table, replaced through its hand-off after a rescan.
    params: Held<ParamTable>,
    sample_rate: f64,
    /// The longest block the host may ask for.
    max_frames: u32,
    /// The frames every buffer holds: `max_frames`, and never none.
    frames: usize,
    /// 4 (Float32) or 8 (Float64), every bus alike.
    sample_bytes: usize,
    taken: Taken,
    queue: InputEventQueue,
    output: EventBuffer,
    transport: TransportEvent,
    /// `mHostTime` ticks to nanoseconds.
    ns_per_host_tick: f64,
    inputs: Vec<Bus>,
    outputs: Vec<Bus>,
    plugin_inputs: usize,
    plugin_outputs: usize,
    /// The pointers hold addresses of either sample type; the ports take them as their
    /// `data32` or `data64`.
    in_pointers: Vec<Vec<*mut f32>>,
    out_pointers: Vec<Vec<*mut f32>>,
    /// Each port's channel array is its pointer vector above, set once: the vectors are
    /// never resized, so their storage stays where it is when the kernel moves.
    in_ports: Vec<AudioPortBuffer>,
    out_ports: Vec<AudioPortBuffer>,
    /// The last buffer check the ports passed, kept while no channel pointer has moved.
    validated: Option<ValidatedBuffers>,
    /// For each plugin channel, the bus channel that carries it: a permutation of the
    /// bus's channels ([`channel_order`]).
    in_order: Vec<Vec<u32>>,
    out_order: Vec<Vec<u32>>,
    /// Zeros for an input the host gives nothing (room for Float64).
    silence: Vec<f64>,
    midi: Vec<MidiOutput>,
    /// The sample time of the last block: a unit with several output buses renders them
    /// all for the first bus asked at a time stamp, and serves the rest from its buffers.
    last_time: Option<f64>,
    /// That block went straight into the host's buffers, not the bus's own.
    rendered_into_host: bool,
    /// The plugin's gestures the host has heard begin. An end that never arrives leaves
    /// the host's automation lane touched.
    gestures: OpenGestures,
}

// SAFETY: the channel pointers point at the kernel's own buffers (which move with it) or,
// for the length of one render, the host's; the kernel moves between threads only inside
// the processor lock.
unsafe impl Send for Kernel {}

impl std::fmt::Debug for Kernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kernel")
            .field("sample_rate", &self.sample_rate)
            .field("max_frames", &self.max_frames)
            .field("sample_bytes", &self.sample_bytes)
            .field("inputs", &self.inputs.len())
            .field("outputs", &self.outputs.len())
            .field("midi_outputs", &self.midi.len())
            .field("last_time", &self.last_time)
            .finish_non_exhaustive()
    }
}

impl Kernel {
    /// Everything the render thread will use, for blocks of up to `max_frames` at
    /// `sample_rate` over `buses` as they stand. `[non-realtime]`
    pub fn new<R>(
        engine: &Engine<R>,
        buses: &Buses,
        max_frames: u32,
        sample_rate: f64,
        double: bool,
    ) -> Self {
        let frames = max_frames.max(1) as usize;
        let plugin_ports = |is_input: bool| {
            (Buses::port_count(&engine.sources, is_input) as usize).min(buses.list(is_input).len())
        };
        let (plugin_inputs, plugin_outputs) = (plugin_ports(true), plugin_ports(false));
        let channels = |is_input: bool, count: usize| -> Vec<u32> {
            buses.list(is_input)[..count]
                .iter()
                .map(|bus| bus.channels())
                .collect()
        };
        let in_channels = channels(true, plugin_inputs);
        let out_channels = channels(false, plugin_outputs);
        let pointers = |channels: &[u32]| -> Vec<Vec<*mut f32>> {
            channels
                .iter()
                .map(|&count| vec![ptr::null_mut(); count as usize])
                .collect()
        };
        let mut in_pointers = pointers(&in_channels);
        let mut out_pointers = pointers(&out_channels);
        let ports = |pointers: &mut [Vec<*mut f32>]| -> Vec<AudioPortBuffer> {
            pointers
                .iter_mut()
                .map(|pointers| {
                    let channels = pointers.as_mut_ptr();
                    AudioPortBuffer {
                        data32: if double { ptr::null_mut() } else { channels },
                        // A pointer to either sample type has one size and layout.
                        data64: if double {
                            channels.cast::<*mut f64>()
                        } else {
                            ptr::null_mut()
                        },
                        channel_count: pointers.len() as u32,
                        latency: 0,
                        constant_mask: 0,
                    }
                })
                .collect()
        };
        let in_ports = ports(&mut in_pointers);
        let out_ports = ports(&mut out_pointers);
        Self {
            dialect: engine.dialect,
            params: Held::new(engine.table()),
            sample_rate,
            max_frames,
            frames,
            sample_bytes: if double { 8 } else { 4 },
            taken: Taken::new(),
            queue: InputEventQueue::with_capacity(crate::pending::EVENTS * 2),
            output: EventBuffer::with_capacity(MAX_BLOCK_EVENTS, MAX_SYSEX_BYTES),
            transport: TransportEvent::default(),
            ns_per_host_tick: nanoseconds_per_host_tick(),
            inputs: buses
                .inputs
                .iter()
                .map(|bus| Bus::new(bus.channels(), frames, bus.allocate))
                .collect(),
            // Output buses always keep a buffer: a bus the host doesn't render into, or one
            // rendered while another is asked for, is served from it.
            outputs: buses
                .outputs
                .iter()
                .map(|bus| Bus::new(bus.channels(), frames, true))
                .collect(),
            plugin_inputs,
            plugin_outputs,
            in_pointers,
            out_pointers,
            in_ports,
            out_ports,
            validated: None,
            in_order: (0..plugin_inputs)
                .map(|index| channel_order(buses, true, index))
                .collect(),
            out_order: (0..plugin_outputs)
                .map(|index| channel_order(buses, false, index))
                .collect(),
            silence: vec![0.0; frames],
            midi: (0..engine.caps.midi_outputs())
                .map(|_| MidiOutput::new())
                .collect(),
            last_time: None,
            rendered_into_host: false,
            gestures: OpenGestures::with_capacity(MAX_OPEN_GESTURES),
        }
    }

    /// The channel orders again, after the host set a layout while the plugin is active.
    pub fn reorder(&mut self, buses: &Buses) {
        for (index, order) in self.in_order.iter_mut().enumerate() {
            *order = channel_order(buses, true, index);
        }
        for (index, order) in self.out_order.iter_mut().enumerate() {
            *order = channel_order(buses, false, index);
        }
    }

    /// Bytes per sample of the kernel's buses: 4 (Float32) or 8 (Float64).
    pub fn sample_bytes(&self) -> u32 {
        self.sample_bytes as u32
    }

    /// Takes out the gestures the host has heard begin and not end, for a deactivation
    /// to end them.
    pub(super) fn take_unfinished_gestures(&mut self) -> impl Iterator<Item = u32> + '_ {
        self.gestures.take_unfinished()
    }

    /// Checks a render of `frames` into the host's `buffers` for output bus `bus`, before
    /// anything is written or anyone notified. `[realtime-safe]`
    ///
    /// # Errors
    ///
    /// - [`RenderError::TooManyFrames`] when `frames` exceeds the activation's maximum.
    /// - [`RenderError::NoSuchBus`] when `bus` is out of range.
    /// - [`RenderError::ChannelCount`] when `buffers` isn't one per bus channel.
    /// - [`RenderError::BufferTooSmall`] when a supplied buffer is shorter than the block.
    pub fn check(
        &self,
        bus: usize,
        buffers: &mut [AudioBuffer],
        frames: u32,
    ) -> Result<Supplied, RenderError> {
        if frames > self.max_frames {
            return Err(RenderError::TooManyFrames);
        }
        let output = self.outputs.get(bus).ok_or(RenderError::NoSuchBus)?;
        if output.channels as usize != buffers.len() {
            return Err(RenderError::ChannelCount);
        }
        check_host_buffers(buffers, frames * self.sample_bytes as u32)
            .ok_or(RenderError::BufferTooSmall)
    }

    /// Renders output bus `call.bus` into the host's buffers, which [`check`](Self::check)
    /// passed: runs the plugin for a new block (pulling every input and rendering every
    /// output bus), then serves the bus asked for. `[realtime-safe]`
    ///
    /// # Errors
    ///
    /// [`RenderError::Panicked`] when the processor panicked running this block; the
    /// outputs are silent.
    pub fn render<R>(
        &mut self,
        engine: &Engine<R>,
        processor: &mut dyn ActiveProcessor,
        call: &mut RenderCall<'_>,
        host: &mut impl RenderHost,
        announce: &impl Announce,
    ) -> Result<(), RenderError> {
        // Straight into the host's buffers, unless it left some out or several output
        // buses render from their own.
        let into_host = call.supplied == Supplied::All && self.outputs.len() == 1;
        if engine.render_time_reset.load(Ordering::Relaxed)
            && engine.render_time_reset.swap(false, Ordering::AcqRel)
        {
            self.last_time = None;
        }
        let time = call.time.mSampleTime;
        // An empty slice renders nothing; what the host queued waits for the next one.
        let new_block =
            call.frames > 0 && !(call.stamp_identifies_block && self.last_time == Some(time));
        let mut faulted = false;
        if new_block {
            self.last_time = Some(time);
            self.rendered_into_host = into_host;
            faulted = self.render_block(engine, processor, call, into_host, host, announce);
        }
        // A block rendered straight into these buffers is already where the host reads it.
        if !(new_block && into_host) {
            self.serve(call);
        }
        if faulted {
            return Err(RenderError::Panicked);
        }
        Ok(())
    }

    /// Hands the host the block's samples for the bus it asked for, from wherever the
    /// render that ran the plugin left them. `[realtime-safe]`
    fn serve(&mut self, call: &mut RenderCall<'_>) {
        let bytes = call.frames * self.sample_bytes as u32;
        let (max, sample_bytes) = (self.frames, self.sample_bytes);
        let rendered_into_host = self.rendered_into_host;
        let output = &mut self.outputs[call.bus];
        for (channel, buffer) in call.buffers.iter_mut().enumerate() {
            // Where the block's samples are: the bus's own storage, or the buffers the
            // host gave the render that ran the plugin, when it asks for that block again.
            let own = output.own_channel(channel as u32, max, sample_bytes);
            let source = if rendered_into_host {
                output.list.data(channel as u32)
            } else {
                own
            };
            // A buffer the host left out is the bus's own.
            let target = if buffer.mData.is_null() {
                buffer.mData = own;
                buffer.mDataByteSize = bytes;
                own
            } else {
                buffer.mData
            };
            if source != target && !source.is_null() && !target.is_null() {
                // SAFETY: both hold `bytes`. A host buffer was checked for them
                // (`check`), by this render or, for one the block was rendered into, by
                // the render that ran the plugin for a block of this length (the host's
                // to keep alive while it asks for the block again); the bus's own channel
                // is `max × sample_bytes` with `frames <= max` (`check` refuses longer
                // renders). `copy` allows the two to overlap.
                unsafe { ptr::copy(source.cast::<u8>(), target.cast::<u8>(), bytes as usize) };
            }
        }
    }

    /// Renders every output bus for a new block: pulls the inputs and runs the plugin.
    /// Answers whether the processor panicked, in which case every output is silent.
    fn render_block<R, H: RenderHost>(
        &mut self,
        engine: &Engine<R>,
        processor: &mut dyn ActiveProcessor,
        call: &mut RenderCall<'_>,
        into_host: bool,
        host: &mut H,
        announce: &impl Announce,
    ) -> bool {
        let (max, sample_bytes, frames) = (self.frames, self.sample_bytes, call.frames);
        let bytes = frames * sample_bytes as u32;
        self.params.refresh(&engine.params_handoff);
        // Whether any channel pointer of any port moved since the last block.
        let mut moved = false;
        // Where each output bus's channels are written.
        for (index, output) in self.outputs.iter_mut().enumerate() {
            let rendered_into_host = index == call.bus && into_host;
            if index >= self.plugin_outputs {
                // A placeholder bus the plugin has no port for.
                if rendered_into_host {
                    output
                        .list
                        .point(|channel| call.buffers[channel as usize].mData, bytes);
                } else {
                    output.point_own(max, sample_bytes, bytes);
                }
                silence_list(&mut output.list, bytes);
            } else if rendered_into_host {
                moved |= bind_host(
                    &mut self.out_pointers[index],
                    &self.out_order[index],
                    output.list.buffers(),
                    call.buffers,
                    bytes,
                );
            } else {
                output.point_own(max, sample_bytes, bytes);
                bind(
                    &mut self.out_pointers[index],
                    &self.out_order[index],
                    output.list.buffers(),
                    bytes,
                    &mut moved,
                );
            }
        }
        self.transport.steady_time =
            (call.time.mFlags.0 & SAMPLE_TIME_VALID != 0).then_some(call.time.mSampleTime as i64);
        self.transport.system_time_ns = (call.time.mFlags.0 & HOST_TIME_VALID != 0)
            .then_some((call.time.mHostTime as f64 * self.ns_per_host_tick) as u64);
        host.transport(&mut self.transport, self.sample_rate);
        self.transport.time = 0;
        // The main thread's tick takes the flag down a few times a second: it is written
        // only when down, so the usual block leaves the line it shares alone. A block
        // that overlaps the tick's read may go unseen by it; the next one is not.
        if !engine.rendered.load(Ordering::Relaxed) {
            engine.rendered.store(true, Ordering::Release);
        }

        for (index, bus) in self.inputs.iter_mut().enumerate() {
            let input_flags = *call.flags & !OUTPUT_IS_SILENCE;
            let mut input = InputBus {
                bus,
                frames: max,
                sample_bytes,
                bytes,
            };
            let pulled = host.pull_input(index, &mut input, input_flags, call.time, frames);
            if index < self.plugin_inputs {
                let pointers = &mut self.in_pointers[index];
                let complete = pulled
                    && bind(
                        pointers,
                        &self.in_order[index],
                        input.bus.list.buffers(),
                        bytes,
                        &mut moved,
                    );
                if !complete {
                    let silence = self.silence.as_mut_ptr().cast::<f32>();
                    for pointer in pointers.iter_mut() {
                        moved |= *pointer != silence;
                        *pointer = silence;
                    }
                }
            }
        }

        match engine.pending.try_lock() {
            Some(mut pending) => {
                host.queue_events(&mut pending, &self.params, frames);
                pending.take_for_render(&mut self.taken);
                let dropped = pending.take_dropped();
                if dropped > 0 {
                    nova_log::rtwarn!(
                        "{}: {dropped} host events dropped: the queue was full",
                        engine.label()
                    );
                }
            }
            // Another thread is copying events in or out: what it queued waits for the
            // next block rather than the render for that thread.
            None => host.events_without_queue(&mut self.taken, &self.params, frames),
        }
        let mut faulted = false;
        // Whether the processor ran to its answer, so its MIDI goes out even when its
        // audio doesn't.
        let mut events_sent = false;
        if engine.reset_pending.load(Ordering::Relaxed)
            && engine.reset_pending.swap(false, Ordering::AcqRel)
        {
            faulted = engine
                .fault
                .run(engine.label(), || processor.reset())
                .ran()
                .is_none();
        }
        let rendered = if faulted {
            false
        } else if host.passes_through() && self.params.bypass.is_none() {
            self.pass_through(bytes as usize);
            true
        } else {
            match self.run(engine, processor, frames, moved, announce) {
                Ran::Whole => true,
                Ran::Failed => {
                    events_sent = true;
                    false
                }
                Ran::Refused => false,
                Ran::Faulted => {
                    faulted = true;
                    false
                }
            }
        };
        events_sent |= rendered;
        if rendered {
            *call.flags &= !OUTPUT_IS_SILENCE;
        } else {
            for output in &mut self.outputs {
                silence_list(&mut output.list, bytes);
            }
            *call.flags |= OUTPUT_IS_SILENCE;
        }
        let mut dropped = 0;
        for (cable, output) in self.midi.iter_mut().enumerate() {
            if events_sent && output.has_events() {
                host.deliver_midi(cable, output, call.time);
            }
            dropped += output.take_dropped();
            output.clear();
        }
        if dropped > 0 {
            nova_log::rtwarn!(
                "{}: {dropped} MIDI messages from the plugin didn't fit the block's output",
                engine.label()
            );
        }
        faulted
    }

    /// Runs the plugin over one block with the events taken. `moved` says a channel
    /// pointer changed since the last block, so the buffers are checked again.
    /// `[realtime-safe]`
    fn run<R>(
        &mut self,
        engine: &Engine<R>,
        processor: &mut dyn ActiveProcessor,
        frames: u32,
        moved: bool,
        announce: &impl Announce,
    ) -> Ran {
        let label = engine.label();
        if moved {
            self.validated = None;
        }
        let proof = match self
            .validated
            .filter(|proof| frames <= proof.frames_count())
        {
            Some(proof) => Ok(proof),
            None => {
                // SAFETY: each port's channel array is its pointer vector, which holds
                // the port's `channel_count` pointers (`new`).
                let checked = unsafe {
                    AudioProcessBuffer::validate(&self.in_ports, &self.out_ports, frames)
                };
                self.validated = checked.ok();
                checked
            }
        };
        let proof = match proof {
            Ok(proof) => proof,
            Err(error) => {
                nova_log::rtwarn!("{label}: the buffers were refused: {error}");
                return Ran::Refused;
            }
        };
        let outcome = {
            let mut events = self.queue.begin();
            for event in &self.taken.events {
                midi::translate(event, frames, self.dialect, &self.taken, |event| {
                    events.push(event);
                });
            }
            if events.dropped() > 0 {
                nova_log::rtwarn!("{label}: {} input events dropped", events.dropped());
            }
            self.output.clear();
            let lists = EventLists {
                input: InputEvents::from_slice(events.events()),
                output: OutputEvents::from_buffer(&mut self.output),
            };
            // SAFETY: `render_block` bound every channel pointer of every port to `frames`
            // samples (of the ports' sample type) that stay valid for this call: a bus's
            // own storage, the host's buffer for this render, or the kernel's silence.
            // `proof` is of these ports with these pointers (it is dropped when one
            // moves) for a block at least this long.
            let audio = unsafe {
                AudioProcessBuffer::from_validated(
                    &self.in_ports,
                    &mut self.out_ports,
                    frames,
                    proof,
                )
            };
            let transport = self.transport;
            engine.fault.run(label, || {
                processor.process(ProcessContext::new(frames, audio, lists, Some(transport)))
            })
        };
        match outcome {
            Outcome::Ran(result) => {
                self.handle_output(engine, announce);
                match engine.fault.block_result(label, result) {
                    Some(_) => Ran::Whole,
                    None => Ran::Failed,
                }
            }
            Outcome::Panicked | Outcome::Latched => Ran::Faulted,
        }
    }

    /// The plugin's output events: edits to the host's queue, MIDI to the ports.
    /// `[realtime-safe]`
    fn handle_output<R>(&mut self, engine: &Engine<R>, announce: &impl Announce) {
        // A rescan the plugin made from inside the call replaced the table: its edits go
        // to the one the host now reads.
        self.params.refresh(&engine.params_handoff);
        self.gestures
            .retry_owed_ends(|id| engine.push_edit(Edit::End(id)));
        for event in self.output.iter() {
            handle_edit(engine, &self.params, &mut self.gestures, &event, announce);
            if let Some(port) = midi::output_port(&event)
                && let Some(midi) = self.midi.get_mut(port)
            {
                midi.send(&event);
            }
        }
    }

    /// A parameter flush with no render. `[non-realtime]`
    pub(super) fn flush<R>(
        &mut self,
        engine: &Engine<R>,
        processor: &mut dyn ActiveProcessor,
        announce: &impl Announce,
    ) {
        let label = engine.label();
        self.params.refresh(&engine.params_handoff);
        engine.pending.lock().take_params(&mut self.taken);
        let flushed = {
            let mut events = self.queue.begin();
            for event in &self.taken.events {
                midi::translate(event, 1, self.dialect, &self.taken, |event| {
                    events.push(event);
                });
            }
            self.output.clear();
            let lists = EventLists {
                input: InputEvents::from_slice(events.events()),
                output: OutputEvents::from_buffer(&mut self.output),
            };
            match engine.fault.run(label, || {
                processor.flush_params(ParamFlushContext::new(lists))
            }) {
                Outcome::Ran(Ok(())) => true,
                Outcome::Ran(Err(error)) => {
                    log::warn!("{label}: the parameter flush failed: {error}");
                    true
                }
                Outcome::Panicked | Outcome::Latched => false,
            }
        };
        if flushed {
            self.handle_output(engine, announce);
        }
        for output in &mut self.midi {
            // A flush carries no MIDI out.
            output.clear();
            let _ = output.take_dropped();
        }
    }

    /// The main input on the main output, silence elsewhere. `[realtime-safe]`
    fn pass_through(&mut self, bytes: usize) {
        for (index, pointers) in self.out_pointers.iter().enumerate() {
            for (channel, &out) in pointers.iter().enumerate() {
                if out.is_null() {
                    continue;
                }
                let input = (index == 0)
                    .then(|| self.in_pointers.first())
                    .flatten()
                    .and_then(|inputs| inputs.get(channel).copied());
                // SAFETY: `render_block` bound each pointer to `bytes` of samples for this
                // render; an input and an output are the same buffer or separate ones.
                unsafe {
                    match input {
                        Some(input) if input != out => {
                            ptr::copy_nonoverlapping(input.cast::<u8>(), out.cast::<u8>(), bytes)
                        }
                        Some(_) => {}
                        None => ptr::write_bytes(out.cast::<u8>(), 0, bytes),
                    }
                }
            }
        }
    }
}

/// For each plugin channel of bus `index`, the bus channel that carries it. Always a
/// permutation of the bus's channels, which the binding relies on to reach every one: an
/// order that isn't falls back to the bus's own.
fn channel_order(buses: &Buses, is_input: bool, index: usize) -> Vec<u32> {
    let order = buses.channel_order(is_input, index);
    let mut seen = vec![false; order.len()];
    let is_permutation = order.iter().all(|&at| {
        seen.get_mut(at as usize)
            .is_some_and(|seen| !std::mem::replace(seen, true))
    });
    if is_permutation {
        order
    } else {
        (0..order.len() as u32).collect()
    }
}

/// Zeros every channel of `list` that points at samples.
fn silence_list(list: &mut BufferList, bytes: u32) {
    for buffer in list.buffers() {
        if !buffer.mData.is_null() {
            // SAFETY: the list points at a bus's own storage or the host's buffers for
            // this render, each checked or made to hold `bytes`.
            unsafe { ptr::write_bytes(buffer.mData.cast::<u8>(), 0, bytes as usize) };
        }
    }
}

/// Points a plugin port's channels at a bus's buffers, in the plugin's order, raising
/// `moved` when one points elsewhere than it did. False when a channel has no samples for
/// the block: no buffer, or one too small for `bytes` (an input's buffers come back from
/// the host's pull).
fn bind(
    pointers: &mut [*mut f32],
    order: &[u32],
    buffers: &[AudioBuffer],
    bytes: u32,
    moved: &mut bool,
) -> bool {
    debug_assert_eq!(pointers.len(), order.len());
    let mut complete = true;
    for (pointer, &at) in pointers.iter_mut().zip(order) {
        let data = match buffers.get(at as usize) {
            Some(buffer) if buffer.mDataByteSize >= bytes => buffer.mData.cast::<f32>(),
            _ => ptr::null_mut(),
        };
        complete &= !data.is_null();
        *moved |= *pointer != data;
        *pointer = data;
    }
    complete
}

/// Points a plugin port's channels straight at the buffers the host supplied for its bus
/// (each checked to hold `bytes`), in the plugin's order, and notes them in the bus's
/// `list` for a host that asks for the block again. Answers whether a pointer moved.
fn bind_host(
    pointers: &mut [*mut f32],
    order: &[u32],
    list: &mut [AudioBuffer],
    host: &[AudioBuffer],
    bytes: u32,
) -> bool {
    debug_assert_eq!(pointers.len(), order.len());
    let mut moved = false;
    for (pointer, &at) in pointers.iter_mut().zip(order) {
        let at = at as usize;
        let data = host[at].mData;
        list[at] = AudioBuffer {
            mNumberChannels: 1,
            mDataByteSize: bytes,
            mData: data,
        };
        moved |= *pointer != data.cast::<f32>();
        *pointer = data.cast();
    }
    moved
}

/// A plugin edit: the value the host reads, the bypass, and the host's queue. A value
/// needs no gesture around it (AU listeners take one on its own); `gestures` keeps the
/// begins and ends paired when the queue is full. `[realtime-safe]`
pub(super) fn handle_edit<R>(
    engine: &Engine<R>,
    params: &ParamTable,
    gestures: &mut OpenGestures,
    event: &OutputEvent<'_>,
    announce: &impl Announce,
) {
    match event {
        OutputEvent::ParamValue(value) => {
            let Some(param) = params.get(value.param_id) else {
                return;
            };
            param.set_value(value.value as f32);
            if params.bypass == Some(value.param_id) {
                engine.note_bypass(params.is_bypassing(value.value), announce);
            }
            engine.push_edit(Edit::Value(value.param_id));
        }
        OutputEvent::ParamGestureBegin(gesture) => {
            let id = gesture.param_id;
            if params.get(id).is_some() && gestures.begin(id, || engine.push_edit(Edit::Begin(id)))
            {
                engine.open_gestures.fetch_add(1, Ordering::AcqRel);
            }
        }
        OutputEvent::ParamGestureEnd(gesture) => {
            let id = gesture.param_id;
            if gestures.end(id, || engine.push_edit(Edit::End(id))) {
                engine.gesture_closed();
            }
        }
        _ => {}
    }
}

/// Makes the host's buffers silent for a render that can't run the plugin (it is being
/// restarted, another thread holds the processor, or it panicked): zeros what the host
/// supplied and points the rest at the engine's zeros. `[realtime-safe]`
pub fn render_silence<R>(
    engine: &Engine<R>,
    buffers: &mut [AudioBuffer],
    frames: u32,
    sample_bytes: u32,
    flags: &mut u32,
) {
    let bytes = frames * sample_bytes;
    for buffer in buffers.iter_mut() {
        if buffer.mData.is_null() {
            buffer.mData = engine.silence.samples(frames as usize);
            buffer.mDataByteSize = if buffer.mData.is_null() { 0 } else { bytes };
        } else {
            let bytes = bytes.min(buffer.mDataByteSize);
            // SAFETY: the host's buffer, which holds the `mDataByteSize` it states.
            unsafe { ptr::write_bytes(buffer.mData.cast::<u8>(), 0, bytes as usize) };
            buffer.mDataByteSize = bytes;
        }
    }
    *flags |= OUTPUT_IS_SILENCE;
}
