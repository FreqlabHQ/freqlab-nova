//! The internal render block: the AUv3 front of the shared render kernel
//! (`nova_au_common::engine`). The host's render events (parameters, ramps, MIDI 1.0,
//! SysEx, MIDI 2.0 event lists) are queued as each render arrives, inputs are pulled through
//! its pull block, the transport is read from the host's musical context and transport
//! state blocks, and the plugin's MIDI goes to its output blocks.
//!
//! Everything on the render path uses storage made at allocation: no allocation, and no
//! lock is waited for (the processor's and the event queues' are only tried).

use std::ptr::NonNull;
use std::sync::atomic::Ordering;

use block2::RcBlock;
use nova_au_common::buffers::host_buffers;
use nova_au_common::engine::{InputBus, RenderCall, RenderError, RenderHost, render_silence};
use nova_au_common::midi::{self, Dialect, MidiOutput};
use nova_au_common::params::ParamTable;
use nova_au_common::pending::{HostEvent, Pending, Taken};
use nova_au_common::quirks::{AuApi, stamp_identifies_block};
use nova_au_common::spin::SpinGuard;
use nova_au_common::transport::{fixed, fixed_truncated};
use nova_plugin_api::{TransportEvent, TransportFlags};
use objc2_audio_toolbox::{
    AUHostMusicalContextBlock, AUHostTransportStateBlock, AUHostTransportStateFlags,
};

use crate::sys::*;
use crate::unit::Unit;

type MusicalContext =
    dyn Fn(*mut f64, *mut f64, *mut isize, *mut f64, *mut isize, *mut f64) -> objc2::runtime::Bool;
type TransportState =
    dyn Fn(*mut AUHostTransportStateFlags, *mut f64, *mut f64, *mut f64) -> objc2::runtime::Bool;

/// The host's blocks the render calls, copied (retained) when render resources are
/// allocated, as Apple asks: the properties may be read only outside the render. Render
/// state under the processor lock.
#[derive(Default)]
pub(crate) struct HostBlocks {
    musical_context: Option<RcBlock<MusicalContext>>,
    transport_state: Option<RcBlock<TransportState>>,
    midi_out_list: Option<RcBlock<MidiEventListOut>>,
    midi_out_bytes: Option<RcBlock<MidiBytesOut>>,
}

// SAFETY: the blocks are the host's, made to be called from its render thread, whichever
// that is; they are retained and released off the render thread, and blocks' retain counts
// are atomic.
unsafe impl Send for HostBlocks {}

impl HostBlocks {
    /// Copies the host's blocks.
    ///
    /// # Safety
    ///
    /// Each pointer must be null or a live block of its type.
    pub(crate) unsafe fn copy(
        musical_context: AUHostMusicalContextBlock,
        transport_state: AUHostTransportStateBlock,
        midi_out_list: BlockPtr<MidiEventListOut>,
        midi_out_bytes: BlockPtr<MidiBytesOut>,
    ) -> Self {
        // SAFETY: guaranteed by the caller; `RcBlock::copy` answers `None` for null.
        unsafe {
            Self {
                musical_context: RcBlock::copy(musical_context),
                transport_state: RcBlock::copy(transport_state),
                midi_out_list: RcBlock::copy(midi_out_list),
                midi_out_bytes: RcBlock::copy(midi_out_bytes),
            }
        }
    }
}

/// The host's side of one render.
struct Host<'a> {
    blocks: &'a HostBlocks,
    events: *const RenderEventHeader,
    pull: AURenderPullInputBlock,
    start: f64,
    dialect: Dialect,
    bypassed: bool,
    /// The unit's queue for the events hosts pass with a render ([`Unit::render_events`]);
    /// `None` when another render holds it, which only a host rendering one unit on two
    /// threads at once brings about.
    own_events: Option<SpinGuard<'a, Pending>>,
}

impl Host<'_> {
    /// Queues the events the base class passed this render.
    fn queue_render_events(&self, pending: &mut Pending, params: &ParamTable, frames: u32) {
        // SAFETY: `events` is the event list the base class passed this render, null or
        // the first of a chain of live events that outlives the call.
        unsafe {
            queue_render_events(
                pending,
                self.events,
                self.start,
                frames,
                self.dialect,
                params,
            )
        };
    }
}

impl RenderHost for Host<'_> {
    /// The events of renders that couldn't run the plugin first, then this render's.
    fn queue_events(&mut self, pending: &mut Pending, params: &ParamTable, frames: u32) {
        if let Some(own) = self.own_events.as_mut()
            && !own.is_empty()
        {
            pending.append(own);
        }
        self.queue_render_events(pending, params, frames);
    }

    /// This render's events reach the plugin in this block through the unit's own queue.
    fn events_without_queue(&mut self, taken: &mut Taken, params: &ParamTable, frames: u32) {
        let Some(mut own) = self.own_events.take() else {
            taken.clear();
            nova_log::rtwarn!("auv3: a render overlapping another lost its events");
            return;
        };
        self.queue_render_events(&mut own, params, frames);
        own.take_for_render(taken);
    }

    /// The host's transport from its musical context and transport state blocks, rounded
    /// as the AU v2 build rounds what its host callbacks report.
    fn transport(&mut self, transport: &mut TransportEvent, sample_rate: f64) {
        let mut flags = TransportFlags::empty();
        if let Some(state) = &self.blocks.transport_state {
            let mut state_flags = AUHostTransportStateFlags(0);
            let (mut position, mut cycle_start, mut cycle_end) = (0.0f64, 0.0f64, 0.0f64);
            if state
                .call((
                    &mut state_flags,
                    &mut position,
                    &mut cycle_start,
                    &mut cycle_end,
                ))
                .as_bool()
            {
                if state_flags.contains(AUHostTransportStateFlags::Moving) {
                    flags |= TransportFlags::IS_PLAYING;
                }
                if state_flags.contains(AUHostTransportStateFlags::Recording) {
                    flags |= TransportFlags::IS_RECORDING;
                }
                if state_flags.contains(AUHostTransportStateFlags::Cycling) {
                    flags |= TransportFlags::IS_LOOP_ACTIVE;
                }
                transport.loop_start_beats = fixed(cycle_start);
                transport.loop_end_beats = fixed(cycle_end);
                // The host reports the position in samples.
                transport.song_position_seconds = fixed(position / sample_rate.max(1.0));
                flags |= TransportFlags::HAS_SECONDS_TIMELINE;
            }
        }
        if let Some(context) = &self.blocks.musical_context {
            let (mut tempo, mut numerator, mut beat, mut downbeat) =
                (0.0f64, 0.0f64, 0.0f64, 0.0f64);
            let (mut denominator, mut to_next_beat) = (0isize, 0isize);
            if context
                .call((
                    &mut tempo,
                    &mut numerator,
                    &mut denominator,
                    &mut beat,
                    &mut to_next_beat,
                    &mut downbeat,
                ))
                .as_bool()
            {
                if tempo != 0.0 {
                    transport.tempo = tempo;
                    flags |= TransportFlags::HAS_TEMPO;
                }
                transport.song_position_beats = fixed(beat);
                flags |= TransportFlags::HAS_BEATS_TIMELINE;
                if numerator > 0.0 && denominator > 0 {
                    flags |= TransportFlags::HAS_TIME_SIGNATURE;
                    transport.tsig_num = numerator as u16;
                    transport.tsig_denom = denominator as u16;
                    transport.bar_start_beats = fixed_truncated(downbeat);
                    transport.bar_number = TransportEvent::bar_number_at(
                        downbeat,
                        transport.tsig_num,
                        transport.tsig_denom,
                    );
                }
            }
        }
        transport.flags = flags;
    }

    /// Pulls into the bus's own buffers (an upstream unit may point the list at buffers of
    /// its own instead).
    fn pull_input(
        &mut self,
        index: usize,
        input: &mut InputBus<'_>,
        mut flags: u32,
        time: &AudioTimeStamp,
        frames: u32,
    ) -> bool {
        // SAFETY: the pull block the base class passed this render, live for the call,
        // or null.
        let Some(pull) = (unsafe { self.pull.as_ref() }) else {
            return false;
        };
        input.point_own();
        let Some(list) = NonNull::new(input.list()) else {
            return false;
        };
        pull.call((
            NonNull::from(&mut flags).cast(),
            NonNull::from(time),
            frames,
            index as isize,
            list,
        )) == NO_ERR
    }

    fn passes_through(&self) -> bool {
        self.bypassed
    }

    /// A UMP event list when the host set `MIDIOutputEventListBlock` (MIDI 2.0 when it
    /// asked for that, else MIDI 1.0, which AudioToolbox converts to its protocol), else
    /// each message's bytes.
    fn deliver_midi(&mut self, cable: usize, output: &MidiOutput, time: &AudioTimeStamp) {
        let start = time.mSampleTime as i64;
        if let Some(block) = &self.blocks.midi_out_list {
            block.call((start, cable as u8, output.event_list()));
        } else if let Some(block) = &self.blocks.midi_out_bytes {
            // SAFETY: the output's own packet list, built by `MIDIPacketListAdd`.
            unsafe {
                for_each_midi_packet(output.packet_list(), |offset, bytes| {
                    block.call((
                        start + offset as i64,
                        cable as u8,
                        bytes.len() as isize,
                        bytes.as_ptr(),
                    ));
                })
            };
        }
    }
}

/// Queues the host's render events with offsets into the block that starts at `start`.
/// `[realtime-safe]`
///
/// # Safety
///
/// `event` must be null or the first of a list of live render events.
unsafe fn queue_render_events(
    pending: &mut Pending,
    mut event: *const RenderEventHeader,
    start: f64,
    frames: u32,
    dialect: Dialect,
    params: &ParamTable,
) {
    let last = frames.saturating_sub(1);
    let offset = |time: i64| -> u32 {
        // Immediate events carry their offset from the start of the next render.
        let relative = if (EVENT_SAMPLE_TIME_IMMEDIATE..0).contains(&time) {
            time - EVENT_SAMPLE_TIME_IMMEDIATE
        } else {
            time - start as i64
        };
        relative.clamp(0, i64::from(last)) as u32
    };
    // SAFETY: guaranteed by the caller: each `next` is null or a live event, and every
    // event starts with the header.
    while let Some(header) = unsafe { event.as_ref() } {
        let at = offset(header.event_sample_time);
        match header.event_type {
            AURenderEventType::Parameter | AURenderEventType::ParameterRamp => {
                // SAFETY: an event of these types is an `AUParameterEvent`.
                let parameter = unsafe { &*event.cast::<ParameterEvent>() };
                let id = parameter.parameter_address as u32;
                if parameter.value.is_finite()
                    && let Some(param) = params.get(id)
                    && !param.is_retired()
                {
                    let ramp = parameter.ramp_duration_sample_frames;
                    // The value the tree's observers read (the AU v2 build's
                    // `GetParameter`) is where the host left it, as the plugin holds it.
                    let from = param.value();
                    let value = param.quantize(parameter.value);
                    param.set_value(value);
                    if header.event_type == AURenderEventType::ParameterRamp && ramp > 0 {
                        // An AUv3 ramp runs from the value the parameter has to the
                        // event's.
                        pending.push(HostEvent::Ramp {
                            id,
                            start_offset: at as i32,
                            duration: ramp,
                            start: from,
                            end: value,
                        });
                    } else {
                        pending.push(HostEvent::Param {
                            id,
                            value,
                            offset: at,
                        });
                    }
                }
            }
            AURenderEventType::MIDI => {
                // SAFETY: an event of this type is an `AUMIDIEvent`.
                let midi = unsafe { &*event.cast::<MidiEvent>() };
                if midi.length > 0 && midi.length <= 3 {
                    let mut data = [0u8; 3];
                    data[..usize::from(midi.length)]
                        .copy_from_slice(&midi.data[..usize::from(midi.length)]);
                    pending.push(HostEvent::Midi { data, offset: at });
                }
            }
            AURenderEventType::MIDISysEx => {
                // SAFETY: an event of this type is an `AUMIDIEvent` whose `length` bytes
                // run on from `data`, past the three the struct declares.
                let bytes = unsafe {
                    let midi = event.cast::<MidiEvent>();
                    std::slice::from_raw_parts(
                        std::ptr::addr_of!((*midi).data).cast::<u8>(),
                        usize::from((*midi).length),
                    )
                };
                // The length is 16 bits, so no message is larger than the queue's SysEx
                // pool. The pool drops (and counts) a message it has no room left for.
                pending.push_sysex(bytes, at);
            }
            AURenderEventType::MIDIEventList => {
                // SAFETY: an event of this type is an `AUMIDIEventList`, whose list's
                // packets follow its header.
                unsafe {
                    let list = std::ptr::addr_of!((*event.cast::<MidiEventListEvent>()).event_list);
                    midi::queue_event_list(pending, list, at, dialect);
                }
            }
            _ => {}
        }
        event = header.next;
    }
}

impl Unit {
    /// The internal render block's work. `[realtime-safe]`
    ///
    /// # Safety
    ///
    /// `output` must be the host's live buffer list for the call with its `mNumberBuffers`
    /// buffers, `events` null or the first of this render's live events, and `pull` null
    /// or the live pull block.
    #[expect(
        clippy::too_many_arguments,
        reason = "the arguments of AUInternalRenderBlock, one for one"
    )]
    pub(crate) unsafe fn render(
        &self,
        flags: &mut u32,
        time: &AudioTimeStamp,
        frames: u32,
        bus: isize,
        output: *mut AudioBufferList,
        events: *const RenderEventHeader,
        pull: AURenderPullInputBlock,
    ) -> OSStatus {
        if !self.allocated.load(Ordering::Acquire) {
            return kAudioUnitErr_Uninitialized;
        }
        let Ok(bus) = usize::try_from(bus) else {
            return kAudioUnitErr_InvalidElement;
        };
        // SAFETY: guaranteed by the caller.
        let buffers = unsafe { host_buffers(output) };
        let engine = &self.engine;
        let mut proc = engine.proc.try_lock();
        let parts = proc
            .as_mut()
            .and_then(|proc| proc.for_render(&engine.fault));
        let Some((processor, kernel, blocks)) = parts else {
            // The plugin is restarting, busy with a flush on another thread, or it
            // panicked: silence. No kernel checks the render here.
            if frames > self.max_frames.load(Ordering::Acquire) {
                return kAudioUnitErr_TooManyFramesToProcess;
            }
            render_silence(engine, buffers, frames, crate::unit::SAMPLE_BYTES, flags);
            // What the host scheduled waits for a render that can take it.
            if let Some(mut own) = self.render_events.try_lock() {
                // SAFETY: the caller's event list.
                unsafe {
                    queue_render_events(
                        &mut own,
                        events,
                        time.mSampleTime,
                        frames,
                        engine.dialect,
                        &engine.params(),
                    )
                };
            }
            return NO_ERR;
        };
        let supplied = match kernel.check(bus, buffers, frames) {
            Ok(supplied) => supplied,
            Err(RenderError::TooManyFrames) => return kAudioUnitErr_TooManyFramesToProcess,
            Err(RenderError::NoSuchBus) => return kAudioUnitErr_InvalidElement,
            Err(RenderError::ChannelCount) => return kAudioUnitErr_InvalidPropertyValue,
            Err(_) => return PARAM_ERR,
        };
        let mut host = Host {
            blocks,
            events,
            pull,
            start: time.mSampleTime,
            dialect: engine.dialect,
            bypassed: engine.bypass.load(Ordering::Acquire),
            own_events: self.render_events.try_lock(),
        };
        let mut call = RenderCall {
            flags,
            time,
            bus,
            frames,
            buffers,
            supplied,
            stamp_identifies_block: stamp_identifies_block(AuApi::V3, time.mFlags.0),
        };
        match kernel.render(engine, processor, &mut call, &mut host, self) {
            Ok(()) => NO_ERR,
            // The processor panicked in this block, which is silent.
            Err(_) => nova_au_common::PANICKED,
        }
    }
}
