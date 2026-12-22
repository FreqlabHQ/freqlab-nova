//! `AudioUnitRender`: the AU v2 front of the shared render kernel
//! (`nova_au_common::engine`). Inputs are pulled through the host's render callbacks or
//! upstream connections, the transport is read from its `HostCallbacks`, render notifies
//! run before and after, and the plugin's MIDI goes to the output callback or event list
//! block the host set.
//!
//! Everything on the render path uses storage made at `Initialize`: no allocation, and no
//! lock is waited for (the processor's and the spin locks are only tried).

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::Ordering;

use nova_au_common::buffers::host_buffers;
use nova_au_common::engine::{InputBus, RenderCall, RenderError, RenderHost, render_silence};
use nova_au_common::quirks::{AuApi, stamp_identifies_block};
use nova_au_common::transport::{fixed, fixed_truncated};
use nova_plugin_api::{TransportEvent, TransportFlags};

use crate::instance::Instance;
use crate::midi::MidiOutput;
use crate::render_config::{CachedRenderConfig, Notify, RenderConfig};
use crate::sys::*;

/// Where an input element gets its audio.
#[derive(Clone, Copy)]
pub(crate) enum InputSource {
    None,
    Callback {
        render: RenderCallback,
        context: *mut c_void,
    },
    Connection(AudioUnitConnection),
}

// SAFETY: the callback's context and the connection's source unit are the host's opaque
// handles, only ever passed back to it on its render thread.
unsafe impl Send for InputSource {}

/// What a render reads besides the kernel, under the processor lock.
#[derive(Default)]
pub(crate) struct RenderState {
    /// Per input element.
    pub(crate) sources: Vec<InputSource>,
    /// The host's callbacks and notifies as of the last render that found them changed.
    pub(crate) config: CachedRenderConfig,
}

/// The host's side of one render.
struct Host<'a> {
    config: &'a RenderConfig,
    sources: &'a [InputSource],
}

/// One render as the host's render notifies are told of it.
struct Notified<'a> {
    time: &'a AudioTimeStamp,
    bus: u32,
    frames: u32,
    data: *mut AudioBufferList,
}

impl Notified<'_> {
    /// The list's buffers, for a stretch between two notifies. A notify is handed the
    /// list itself and may read or write it, so no slice of it is held across one: each
    /// stretch takes its own.
    ///
    /// # Safety
    ///
    /// `data` must be the host's live list for this render with its `mNumberBuffers`
    /// buffers, and no slice an earlier call returned may be used again.
    unsafe fn buffers<'b>(&self) -> &'b mut [AudioBuffer] {
        // SAFETY: guaranteed by the caller.
        unsafe { host_buffers(self.data) }
    }

    /// Calls `notifies` with `flags` and the `action` bits (pre-render, post-render).
    fn notify(&self, notifies: &[Notify], action: u32, flags: u32) {
        let mut flags = flags | action;
        for &(notify, context) in notifies {
            if let Some(notify) = notify {
                // SAFETY: the notify and context are a pair the host added with
                // `AddRenderNotify`; the arguments are this render's own.
                unsafe {
                    notify(
                        context,
                        &mut flags,
                        self.time,
                        self.bus,
                        self.frames,
                        self.data,
                    )
                };
            }
        }
    }
}

impl RenderHost for Host<'_> {
    /// The host's transport from its `HostCallbacks`, rounded as the clap-wrapper builds
    /// rounded it (sessions automate against these positions).
    fn transport(&mut self, transport: &mut TransportEvent, sample_rate: f64) {
        let callbacks = &self.config.host_callbacks;
        let user = callbacks.hostUserData;
        let mut flags = TransportFlags::empty();
        let (mut playing, mut recording, mut changed, mut looping) = (0u8, 0u8, 0u8, 0u8);
        let (mut position, mut cycle_start, mut cycle_end) = (0.0f64, 0.0f64, 0.0f64);
        // SAFETY: the callback and `hostUserData` are the pair the host set as
        // `HostCallbacks`, called on its render thread with out-pointers to locals.
        let valid = unsafe {
            if let Some(state) = callbacks.transportStateProc2 {
                state(
                    user,
                    &mut playing,
                    &mut recording,
                    &mut changed,
                    &mut position,
                    &mut looping,
                    &mut cycle_start,
                    &mut cycle_end,
                ) == 0
            } else if let Some(state) = callbacks.transportStateProc {
                state(
                    user,
                    &mut playing,
                    &mut changed,
                    &mut position,
                    &mut looping,
                    &mut cycle_start,
                    &mut cycle_end,
                ) == 0
            } else {
                false
            }
        };
        // The host reports the position in samples.
        position /= sample_rate.max(1.0);
        if valid {
            if playing != 0 {
                flags |= TransportFlags::IS_PLAYING;
            }
            if recording != 0 {
                flags |= TransportFlags::IS_RECORDING;
            }
            if looping != 0 {
                flags |= TransportFlags::IS_LOOP_ACTIVE;
            }
            transport.loop_start_beats = fixed(cycle_start);
            transport.loop_end_beats = fixed(cycle_end);
            transport.song_position_seconds = fixed(position);
            flags |= TransportFlags::HAS_SECONDS_TIMELINE;
        }
        let (mut beat, mut tempo) = (0.0f64, 0.0f64);
        let beat_valid = callbacks.beatAndTempoProc.is_some_and(|proc| {
            // SAFETY: as above.
            unsafe { proc(user, &mut beat, &mut tempo) == 0 }
        });
        if beat_valid {
            if tempo != 0.0 {
                transport.tempo = tempo;
                flags |= TransportFlags::HAS_TEMPO;
            }
            transport.song_position_beats = fixed(beat);
            flags |= TransportFlags::HAS_BEATS_TIMELINE;
        }
        let (mut to_next_beat, mut numerator, mut denominator, mut downbeat) =
            (0u32, 0.0f32, 0u32, 0.0f64);
        let musical_valid = callbacks.musicalTimeLocationProc.is_some_and(|proc| {
            // SAFETY: as above.
            let status = unsafe {
                proc(
                    user,
                    &mut to_next_beat,
                    &mut numerator,
                    &mut denominator,
                    &mut downbeat,
                )
            };
            status == 0
        });
        if musical_valid {
            flags |= TransportFlags::HAS_TIME_SIGNATURE;
            transport.tsig_denom = denominator as u16;
            transport.tsig_num = numerator as u16;
            // Truncated, not rounded: the bar start the clap-wrapper builds reported.
            transport.bar_start_beats = fixed_truncated(downbeat);
            transport.bar_number =
                TransportEvent::bar_number_at(downbeat, transport.tsig_num, transport.tsig_denom);
        }
        transport.flags = flags;
    }

    fn pull_input(
        &mut self,
        index: usize,
        input: &mut InputBus<'_>,
        mut flags: u32,
        time: &AudioTimeStamp,
        frames: u32,
    ) -> bool {
        match self
            .sources
            .get(index)
            .copied()
            .unwrap_or(InputSource::None)
        {
            InputSource::None => false,
            InputSource::Callback { render, context } => {
                input.point_own();
                // SAFETY: the callback and context are the pair the host set for this
                // element; the list is the element's own, with a buffer per channel
                // pointing at `frames` samples of its storage or at nothing.
                unsafe {
                    render(
                        context,
                        &mut flags,
                        time,
                        index as u32,
                        frames,
                        input.list(),
                    ) == 0
                }
            }
            InputSource::Connection(connection) => {
                input.point_nothing();
                // SAFETY: the host connected `sourceAudioUnit` and keeps it alive while
                // connected; the flags, time stamp and list are live for the call, and the
                // list is non-null (a `BufferList` the kernel made with its buses).
                unsafe {
                    AudioUnitRender(
                        connection.sourceAudioUnit,
                        (&mut flags as *mut u32).cast(),
                        NonNull::from(time),
                        connection.sourceOutputNumber,
                        frames,
                        NonNull::new_unchecked(input.list()),
                    ) == 0
                }
            }
        }
    }

    /// Each port's MIDI on the block or callback the host set.
    fn deliver_midi(&mut self, cable: usize, output: &MidiOutput, time: &AudioTimeStamp) {
        let config = self.config;
        if !config.midi_block.is_null() {
            // SAFETY: the block is the host's `AUMIDIEventListBlock`, retained by
            // `copy_block` when it was set and released only once no render can be
            // running; the list is the output's own, built by CoreMIDI.
            unsafe {
                call_event_list_block(
                    config.midi_block,
                    time.mSampleTime as i64,
                    cable as u8,
                    output.event_list(),
                )
            };
        } else if let Some(callback) = config.midi_callback.midiOutputCallback
            && let Some(packets) = NonNull::new(output.packet_list().cast_mut())
        {
            // SAFETY: the callback and its user data are the pair the host set as
            // `MIDIOutputCallback`; the time stamp and the output's packet list are live
            // for the call.
            unsafe {
                callback(
                    config.midi_callback.userData,
                    NonNull::from(time),
                    cable as u32,
                    packets,
                )
            };
        }
    }
}

unsafe extern "C" {
    fn _Block_copy(block: *const c_void) -> *mut c_void;
    fn _Block_release(block: *const c_void);
}

/// Retains the host's block (`Block_copy`), or null.
///
/// # Safety
///
/// `block` must be null or a live Objective-C block.
pub(crate) unsafe fn copy_block(block: *const c_void) -> *const c_void {
    if block.is_null() {
        return block;
    }
    // SAFETY: a live block (guaranteed by the caller).
    unsafe { _Block_copy(block) }.cast_const()
}

/// Releases a block [`copy_block`] retained; null is ignored.
pub(crate) fn release_block(block: *const c_void) {
    if !block.is_null() {
        // SAFETY: every non-null block that reaches here came from `copy_block`, and each
        // is released once: it is taken out of the place that held it first.
        unsafe { _Block_release(block) };
    }
}

/// The Block ABI's layout up to its invoke function.
#[repr(C)]
struct BlockLiteral {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const c_void, i64, u8, *const MIDIEventList) -> OSStatus,
}

/// Calls an `AUMIDIEventListBlock`.
///
/// # Safety
///
/// `block` must be a live block of that type, and `list` a live event list.
unsafe fn call_event_list_block(
    block: *const c_void,
    time: i64,
    cable: u8,
    list: *const MIDIEventList,
) {
    // SAFETY: every block starts with the Block ABI's literal, whose `invoke` takes the
    // block itself and then the block type's arguments (guaranteed by the caller).
    unsafe {
        let literal = block.cast::<BlockLiteral>();
        ((*literal).invoke)(block, time, cable, list);
    }
}

impl Instance {
    /// `AudioUnitRender`. `[realtime-safe]`
    ///
    /// # Safety
    ///
    /// `data` must be the host's live buffer list for the call, with its `mNumberBuffers`
    /// buffers.
    pub(crate) unsafe fn render(
        &self,
        flags: &mut u32,
        time: &AudioTimeStamp,
        bus: u32,
        frames: u32,
        data: *mut AudioBufferList,
    ) -> OSStatus {
        if !self.initialized.load(Ordering::Acquire) {
            return self.render_error(kAudioUnitErr_Uninitialized);
        }
        let render = Notified {
            time,
            bus,
            frames,
            data,
        };
        let Some(mut proc) = self.engine.proc.try_lock() else {
            // Another thread holds the processor (a flush, a restore), and the render's
            // copy of the host's callbacks with it. Should a setter be inside the shared
            // one too, this silent block goes without its notifies.
            let config = self.render_config.try_get();
            let notifies = config.as_ref().map_or(&[][..], RenderConfig::notifies);
            // SAFETY: the host's list (the caller's guarantee).
            return unsafe { self.render_silent(&render, notifies, flags) };
        };
        self.render_config.refresh(&mut proc.render.config);
        // A copy for the render that can't run the plugin, which has no other use for
        // the processor's state.
        let config = *proc.render.config.config();
        let Some((processor, kernel, state)) = proc.for_render(&self.engine.fault) else {
            // The plugin is restarting or it panicked.
            // SAFETY: the host's list (the caller's guarantee).
            return unsafe { self.render_silent(&render, config.notifies(), flags) };
        };
        let config = state.config.config();
        let notifies = config.notifies();
        // SAFETY: the host's list (the caller's guarantee); the slice ends with the check.
        let checked = kernel.check(bus as usize, unsafe { render.buffers() }, frames);
        let supplied = match checked {
            Ok(supplied) => supplied,
            Err(RenderError::TooManyFrames) => {
                return self.render_error(kAudioUnitErr_TooManyFramesToProcess);
            }
            Err(RenderError::NoSuchBus) => {
                return self.render_error(kAudioUnitErr_InvalidElement);
            }
            Err(_) => return self.render_error(PARAM_ERR),
        };
        render.notify(notifies, RENDER_PRE, *flags);
        self.note_render_time(time, frames);
        let mut host = Host {
            config,
            sources: &state.sources,
        };
        let mut call = RenderCall {
            flags,
            time,
            bus: bus as usize,
            frames,
            // SAFETY: as above; taken after the pre-render notifies and last used by the
            // kernel's render, before the post-render ones.
            buffers: unsafe { render.buffers() },
            supplied,
            stamp_identifies_block: stamp_identifies_block(AuApi::V2, time.mFlags.0),
        };
        let rendered = kernel.render(&self.engine, processor, &mut call, &mut host, self);
        match rendered {
            Ok(()) => {
                render.notify(notifies, RENDER_POST, *flags);
                NO_ERR
            }
            Err(_) => {
                // The processor panicked in this block, which is silent.
                render.notify(notifies, RENDER_POST | RENDER_POST_ERROR, *flags);
                self.render_error(nova_au_common::PANICKED)
            }
        }
    }

    /// A render that can't run the plugin: silence, between the host's notifies. No kernel
    /// checks the render here, so the element and the slice length are checked against
    /// what the unit was initialized with. `[realtime-safe]`
    ///
    /// # Safety
    ///
    /// `render.data` must be the host's live buffer list for the call.
    unsafe fn render_silent(
        &self,
        render: &Notified<'_>,
        notifies: &[Notify],
        flags: &mut u32,
    ) -> OSStatus {
        if render.frames > self.max_frames.load(Ordering::Acquire) {
            return self.render_error(kAudioUnitErr_TooManyFramesToProcess);
        }
        if render.bus >= self.output_count.load(Ordering::Acquire) {
            return self.render_error(kAudioUnitErr_InvalidElement);
        }
        render.notify(notifies, RENDER_PRE, *flags);
        self.note_render_time(render.time, render.frames);
        let sample_bytes = self.sample_bytes.load(Ordering::Acquire);
        // SAFETY: the host's list (the caller's guarantee), between the notifies.
        let buffers = unsafe { render.buffers() };
        render_silence(&self.engine, buffers, render.frames, sample_bytes, flags);
        render.notify(notifies, RENDER_POST, *flags);
        NO_ERR
    }

    /// `LastRenderSampleTime`; an empty slice renders nothing.
    fn note_render_time(&self, time: &AudioTimeStamp, frames: u32) {
        if frames > 0 {
            self.last_render_time
                .store(time.mSampleTime.to_bits(), Ordering::Release);
        }
    }

    fn render_error(&self, error: OSStatus) -> OSStatus {
        let _ =
            self.last_render_error
                .compare_exchange(0, error, Ordering::AcqRel, Ordering::Acquire);
        error
    }
}
