//! [`Block`]: one stretch of audio with constant parameter values, the events in it, and
//! the methods the DSP sends through (note, MIDI, SysEx, transport and MIDI-CI output).

use super::output::{BlockOutput, NoteEnd, ParamOutput, is_full};
use super::{ChoiceParam, Message, Transport};
// Named by the docs below.
#[cfg(doc)]
use super::{Dsp, DspContext, message_tag};
use crate::events::Event;

/// One stretch of audio with constant parameter values, handed to [`Dsp::process`].
/// Audio is in the DSP's [`Dsp::Sample`]: `f32`, or `f64` (`Block<'_, f64>`).
///
/// What it holds:
///
/// - audio: the main bus in place ([`channel_mut`](Self::channel_mut),
///   [`for_each_channel`](Self::for_each_channel), [`for_each_frame`](Self::for_each_frame)),
///   the main input as the host sent it ([`input`](Self::input)) and the extra buses
///   ([`aux_input`](Self::aux_input), [`aux_output_mut`](Self::aux_output_mut));
/// - parameters: plain values ([`param`](Self::param), [`bool`](Self::bool),
///   [`int`](Self::int), [`choice`](Self::choice)), smoothed ones
///   ([`smoothed`](Self::smoothed), [`fill_smoothed`](Self::fill_smoothed),
///   [`is_smoothing`](Self::is_smoothing)) and crossfaded discrete ones
///   ([`declick_choice`](Self::declick_choice), [`declick_bool`](Self::declick_bool));
/// - events in: [`events`](Self::events), [`sysex`](Self::sysex) and the host
///   [`transport`](Self::transport);
/// - output: note and MIDI events ([`send_note`](Self::send_note), [`end_note`](Self::end_note),
///   [`send_sysex`](Self::send_sysex)), messages ([`send_to_editor`](Self::send_to_editor),
///   [`send_to_main`](Self::send_to_main)), background tasks
///   ([`spawn_task`](Self::spawn_task)) and requests to the host.
///
/// Nova splits the host's block at parameter changes (no closer together than
/// [`Dsp::MIN_SEGMENT`]), so a `Block` can be shorter than the host's. Every queue it writes
/// to has a fixed capacity and refuses (returns false) rather than allocates.
pub struct Block<'a, S: crate::Sample = f32> {
    pub(crate) buffers: &'a mut [Vec<S>],
    /// One sample per main-bus channel: scratch for [`Block::for_each_frame`].
    pub(crate) frame: &'a mut [S],
    pub(crate) aux_inputs: &'a [Vec<Vec<S>>],
    pub(crate) aux_outputs: &'a mut [Vec<Vec<S>>],
    pub(crate) aux_active: ActiveBuses,
    pub(crate) start: usize,
    pub(crate) len: usize,
    pub(crate) params: &'a [f32],
    /// One smoother per parameter, from plugin.toml `smoothing` and `smoothing_ms`; kept
    /// across blocks.
    pub(crate) smoothers: &'a mut [nova_params::ParamSmoother],
    /// The main input as the host gave it, before the DSP writes the output.
    pub(crate) main_input: &'a [Vec<S>],
    pub(crate) specs: &'a [nova_params::ParamSpec],
    pub(crate) notes: &'a [Event],
    pub(crate) sysex: SysExIn<'a>,
    pub(crate) sample_rate: f64,
    pub(crate) output: &'a mut BlockOutput,
    pub(crate) transport: Option<&'a Transport>,
    pub(crate) to_editor: &'a nova_sync::SpscRing<Message>,
    pub(crate) to_editor_bytes: &'a crate::payload::ByteQueue,
    pub(crate) to_main: &'a nova_sync::SpscRing<Message>,
    pub(crate) tasks: &'a nova_sync::SpscRing<Message>,
    pub(crate) offline: bool,
    pub(crate) workgroup: Option<&'a nova_plugin_api::AudioWorkgroup>,
}

impl<S: crate::Sample> std::fmt::Debug for Block<'_, S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Block")
            .field("len", &self.len)
            .field("channels", &self.buffers.len())
            .field("sample_rate", &self.sample_rate)
            .field("events", &self.notes.len())
            .field("offline", &self.offline)
            .finish_non_exhaustive()
    }
}

/// The extra buses the host has switched on, one bit per bus index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ActiveBuses {
    pub(crate) inputs: u64,
    pub(crate) outputs: u64,
}

impl ActiveBuses {
    /// Every bus on: what a driver without a host reports.
    pub(crate) const ALL: Self = Self {
        inputs: u64::MAX,
        outputs: u64::MAX,
    };

    /// From the host's port masks, one bit per port. A main port comes first, so the
    /// buses behind it sit one bit up. That leaves no bit for bus 63's port, which reads
    /// as off like every port past the mask.
    /// Only the plugin processor has a host with ports; the web build has none.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn from_ports(
        inputs: u64,
        main_input: bool,
        outputs: u64,
        main_output: bool,
    ) -> Self {
        Self {
            inputs: inputs >> u32::from(main_input),
            outputs: outputs >> u32::from(main_output),
        }
    }
}

/// One SysEx message in a byte pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SysExSpan {
    /// Sample offset: within the chunk for input, within the host's block for output.
    pub(crate) time: u32,
    /// Where its bytes start in the pool.
    pub(crate) start: u32,
    pub(crate) len: u32,
}

impl SysExSpan {
    /// The message's bytes in `pool`.
    pub(crate) fn bytes<'a>(&self, pool: &'a [u8]) -> &'a [u8] {
        &pool[self.start as usize..(self.start + self.len) as usize]
    }
}

/// SysEx messages of the current chunk, with their bytes in `pool`.
#[derive(Clone, Copy)]
pub(crate) struct SysExIn<'a> {
    pub(crate) events: &'a [SysExSpan],
    pub(crate) pool: &'a [u8],
}

impl<S: crate::Sample> Block<'_, S> {
    /// Frames in this block.
    pub fn len(&self) -> usize {
        self.len
    }

    /// True for a block without frames.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The sample rate in Hz (as in [`DspContext::sample_rate`]).
    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    /// Channels of the main bus ([`DspContext::channels`]).
    pub fn channel_count(&self) -> usize {
        self.buffers.len()
    }

    /// Plain value of a parameter, by `nova_generated::param_index`, including the host's
    /// (mono) modulation.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't a parameter (use `param_index::*`); release builds
    /// read 0.
    #[inline]
    pub fn param(&self, index: usize) -> f32 {
        debug_assert!(
            index < self.params.len(),
            "Block::param({index}): only {} parameters (use nova_generated::param_index)",
            self.params.len()
        );
        self.params.get(index).copied().unwrap_or(0.0)
    }

    /// Every parameter's plain value, by `nova_generated::param_index`.
    pub fn params(&self) -> &[f32] {
        self.params
    }

    /// A bool parameter (or any parameter read as on/off: on at 0.5 and above).
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't a parameter, as [`Block::param`].
    #[inline]
    pub fn bool(&self, index: usize) -> bool {
        self.param(index) >= 0.5
    }

    /// An int or choice parameter's value, rounded.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't a parameter, as [`Block::param`].
    #[inline]
    pub fn int(&self, index: usize) -> i32 {
        self.param(index).round() as i32
    }

    /// A choice parameter as its generated enum:
    /// `block.choice::<nova_generated::choice::Wave>(param_index::WAVE)`.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't a parameter, as [`Block::param`].
    #[inline]
    pub fn choice<C: ChoiceParam>(&self, index: usize) -> C {
        C::from_plain(self.param(index))
    }

    /// The next smoothed value of a parameter: call once per sample. Smoothing follows
    /// plugin.toml `smoothing_ms` (10 ms for floats unless set) and `smoothing`: a
    /// one-pole by default (log-domain for log tapers), or a ramp that lands in exactly
    /// `smoothing_ms` (`linear`, `multiplicative`), toward the value [`Block::param`]
    /// gives, and carries across blocks. Parameters with `smoothing_ms = 0` (and bools,
    /// choices) step; crossfade those with [`Block::declick_choice`].
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't a parameter, as [`Block::param`].
    #[inline]
    pub fn smoothed(&mut self, index: usize) -> f32 {
        match self.smoothers.get_mut(index) {
            Some(smoother) => smoother.next_value(),
            None => self.param(index),
        }
    }

    /// Fills `out` with the next `out.len()` smoothed values of a parameter (one per
    /// sample of this span).
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't a parameter, as [`Block::param`].
    pub fn fill_smoothed(&mut self, index: usize, out: &mut [f32]) {
        match self.smoothers.get_mut(index) {
            Some(smoother) => smoother.fill(out),
            None => out.fill(self.param(index)),
        }
    }

    /// Fills `out` with a parameter's smoothed values for DSP running `factor` times
    /// oversampled: `out` holds `factor` values per sample of this span, the smoother still
    /// moves at the host rate (its time stays `smoothing_ms`), and each host step is spread
    /// evenly over its `factor` oversampled samples. Fills `out.len() / factor` host
    /// samples' worth.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't a parameter, as [`Block::param`].
    pub fn fill_smoothed_oversampled(&mut self, index: usize, factor: usize, out: &mut [f32]) {
        let factor = factor.max(1);
        let Some(smoother) = self.smoothers.get_mut(index) else {
            out.fill(self.param(index));
            return;
        };
        let mut previous = smoother.current();
        for chunk in out.chunks_mut(factor) {
            let next = smoother.next_value();
            let step = (next - previous) / factor as f32;
            for (k, value) in chunk.iter_mut().enumerate() {
                *value = previous + step * (k + 1) as f32;
            }
            previous = next;
        }
    }

    /// True while a parameter's smoother is still moving toward [`Block::param`]: DSP that
    /// derives coefficients from [`Block::smoothed`] values can compute them once per block
    /// when it is false. False for parameters that step and for an index that isn't a
    /// parameter.
    #[inline]
    pub fn is_smoothing(&self, index: usize) -> bool {
        self.smoothers
            .get(index)
            .is_some_and(|smoother| !smoother.is_settled())
    }

    /// Points `declick` at a choice parameter's value in this block, so a change crossfades
    /// instead of stepping (see [`Declick`](crate::Declick)): call once per block, then
    /// render with [`Declick::next_value`](crate::Declick::next_value) or
    /// [`Declick::fill`](crate::Declick::fill).
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't a parameter, as [`Block::param`].
    #[inline]
    pub fn declick_choice<C: ChoiceParam + PartialEq>(
        &self,
        index: usize,
        declick: &mut nova_params::Declick<C>,
    ) {
        declick.set_target(self.choice(index));
    }

    /// [`Block::declick_choice`] for a bool parameter.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't a parameter, as [`Block::param`].
    #[inline]
    pub fn declick_bool(&self, index: usize, declick: &mut nova_params::Declick<bool>) {
        declick.set_target(self.bool(index));
    }

    /// A parameter's value with a modulation `amount` (host units, from
    /// [`EventKind::ParamMod`](crate::EventKind::ParamMod)) added, clamped to the range: what
    /// one voice should use. `param` already includes the host's mono modulation.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't a parameter, as [`Block::param`].
    pub fn modulated(&self, index: usize, amount: f64) -> f32 {
        let value = self.param(index);
        self.specs.get(index).map_or(value, |spec| {
            spec.offset_host(f64::from(value), amount) as f32
        })
    }

    /// The host transport at the start of the host's block, or `None` when the host
    /// doesn't send one (offline renders without a timeline, some standalone setups).
    pub fn transport(&self) -> Option<&Transport> {
        self.transport
    }

    /// The host's audio workgroup (AU on macOS 11 and later), for a plugin that renders on
    /// threads of its own: clone it to them and have each [join] it when it starts, so they
    /// run with the host's render thread and its deadline. `None` where the host gives none.
    ///
    /// [join]: nova_plugin_api::AudioWorkgroup::join
    pub fn audio_workgroup(&self) -> Option<&nova_plugin_api::AudioWorkgroup> {
        self.workgroup
    }

    /// Note and MIDI events in this block, with times relative to its start.
    pub fn events(&self) -> &[Event] {
        self.notes
    }

    /// A channel of the main bus, to read and write in place; `None` past the last
    /// channel. For an effect it starts as the input (with a symmetric layout).
    pub fn channel_mut(&mut self, index: usize) -> Option<&mut [S]> {
        let (start, len) = (self.start, self.len);
        self.buffers
            .get_mut(index)
            .map(|buffer| &mut buffer[start..start + len])
    }

    /// Both channels of a stereo block at once; `None` for mono.
    pub fn stereo_mut(&mut self) -> Option<(&mut [S], &mut [S])> {
        let (start, len) = (self.start, self.len);
        match self.buffers {
            [left, right, ..] => Some((
                &mut left[start..start + len],
                &mut right[start..start + len],
            )),
            _ => None,
        }
    }

    /// A main input channel as the host sent it, unaffected by what the DSP writes to the
    /// output. With a symmetric layout the output buffers start as a copy of it; with
    /// `[audio] configs` (mono → stereo, 5.1 → stereo...) read the input here and write
    /// every output channel.
    pub fn input(&self, index: usize) -> Option<&[S]> {
        let (start, len) = (self.start, self.len);
        self.main_input
            .get(index)
            .map(|buffer| &buffer[start..start + len])
    }

    /// Main input channels (0 for instruments and note effects).
    pub fn input_channel_count(&self) -> usize {
        self.main_input.len()
    }

    /// A channel of this block, read-only.
    pub fn channel(&self, index: usize) -> Option<&[S]> {
        let (start, len) = (self.start, self.len);
        self.buffers
            .get(index)
            .map(|buffer| &buffer[start..start + len])
    }

    /// Copies channel `source` to every other channel, for DSP that renders mono (most
    /// synths). Does nothing when `source` is out of range.
    pub fn duplicate_channel(&mut self, source: usize) {
        let (start, len) = (self.start, self.len);
        if source >= self.buffers.len() {
            return;
        }
        let (before, rest) = self.buffers.split_at_mut(source);
        let Some((from, after)) = rest.split_first_mut() else {
            return;
        };
        let from = &from[start..start + len];
        for buffer in before.iter_mut().chain(after.iter_mut()) {
            buffer[start..start + len].copy_from_slice(from);
        }
    }

    /// Calls `f` for every channel slice in turn.
    pub fn for_each_channel(&mut self, mut f: impl FnMut(usize, &mut [S])) {
        let (start, len) = (self.start, self.len);
        for (index, buffer) in self.buffers.iter_mut().enumerate() {
            f(index, &mut buffer[start..start + len]);
        }
    }

    /// Asks the host to deactivate and reactivate the plugin: after a change that needs a
    /// new `Dsp::new`, such as a new oversampling factor or channel setup. Latency changes
    /// ask for it themselves. Sent once until the next activation. Real-time safe: it sets
    /// an atomic flag, and CLAP makes the host call thread-safe.
    pub fn request_restart(&mut self) {
        self.output.restart = true;
    }

    /// Calls `f` once per frame with every channel's sample of that frame:
    /// `frame[channel]`, written back after the call. Works for any channel count and
    /// never allocates (the frame is scratch space from activation).
    pub fn for_each_frame(&mut self, mut f: impl FnMut(usize, &mut [S])) {
        let (start, len) = (self.start, self.len);
        let frame = &mut *self.frame;
        for index in 0..len {
            for (sample, buffer) in frame.iter_mut().zip(self.buffers.iter()) {
                *sample = buffer[start + index];
            }
            f(index, frame);
            for (sample, buffer) in frame.iter().zip(self.buffers.iter_mut()) {
                buffer[start + index] = *sample;
            }
        }
    }

    /// Splits the block into pieces of at most `max` frames and calls `f` with each as a
    /// block of its own: for DSP that works in fixed-size chunks (an FFT hop, a SIMD
    /// width). Audio, auxiliary buses, [`Block::sysex`] and sent events are the piece's
    /// (event times relative to it); [`Block::events`] is empty inside: handle note events
    /// in the whole block. `f` gets the piece's offset in the block.
    pub fn for_each_sub_block(&mut self, max: usize, mut f: impl FnMut(usize, &mut Self)) {
        let (start, len, offset) = (self.start, self.len, self.output.offset);
        let notes = self.notes;
        let max = max.max(1);
        self.notes = &[];
        let mut at = 0;
        while at < len {
            let piece = max.min(len - at);
            self.start = start + at;
            self.len = piece;
            self.output.offset = offset + at as u32;
            f(at, self);
            at += piece;
        }
        self.start = start;
        self.len = len;
        self.output.offset = offset;
        self.notes = notes;
    }

    /// Reports a finished voice to the host, with `time` relative to this block (clamped
    /// to it, as for [`Block::send_note`]). Returns false when this block's output queue is
    /// full.
    pub fn end_note(&mut self, mut note: NoteEnd) -> bool {
        let output = &mut *self.output;
        if is_full(&output.note_ends) {
            output.dropped += 1;
            return false;
        }
        note.time = note.time.min(self.len.saturating_sub(1) as u32) + output.offset;
        output.note_ends.push(note);
        true
    }

    /// Sends a note or MIDI event to the host (plugin.toml `[midi] output = true`), with
    /// `time` relative to this block. Note on/off/choke go out as CLAP note events, the
    /// rest as MIDI 1.0. Returns false when the output queue is full.
    pub fn send_note(&mut self, event: Event) -> bool {
        let output = &mut *self.output;
        if is_full(&output.notes) {
            output.dropped += 1;
            return false;
        }
        let time = event.time.min(self.len.saturating_sub(1) as u32) + output.offset;
        output.notes.push(Event { time, ..event });
        true
    }

    /// Sends a MIDI 2.0 Universal MIDI Packet at `time` (`[u32; 4]`; words a message
    /// doesn't use are 0). Hosts that take MIDI 2.0 from plugins get it as it is. For the
    /// rest, MIDI 1.0 channel messages (type 2) and MIDI 2.0 channel-voice messages with a
    /// MIDI 1.0 equivalent (type 4: notes, controllers, pressure, program, bend) go out as
    /// MIDI 1.0 ([`crate::midi::ump::midi2_to_midi1`]); anything else is dropped. Returns
    /// false when the queue is full.
    pub fn send_ump(&mut self, time: u32, packet: [u32; 4]) -> bool {
        let output = &mut *self.output;
        if is_full(&output.ump) {
            output.dropped += 1;
            return false;
        }
        let time = time.min(self.len.saturating_sub(1) as u32) + output.offset;
        output.ump.push((time, packet));
        true
    }

    /// Sends a SysEx message (including the F0 and F7 bytes). Returns false when the
    /// queue or the 64 KiB SysEx pool is full.
    pub fn send_sysex(&mut self, time: u32, data: &[u8]) -> bool {
        let output = &mut *self.output;
        if is_full(&output.sysex)
            || output.sysex_pool.len() + data.len() > output.sysex_pool.capacity()
        {
            output.dropped += 1;
            return false;
        }
        let start = output.sysex_pool.len() as u32;
        output.sysex_pool.extend_from_slice(data);
        let time = time.min(self.len.saturating_sub(1) as u32) + output.offset;
        output.sysex.push(SysExSpan {
            time,
            start,
            len: data.len() as u32,
        });
        true
    }

    /// Asks the host to start, stop, move or loop its transport (a drum machine's play
    /// button, a looper's "set loop"). Sent from the main thread after the block, through
    /// CLAP's draft transport-control extension; the host may ignore it, and the transport
    /// the DSP sees ([`Block::transport`]) changes only when the host acts. VST3, AU and
    /// AAX have no such request, so in those formats nothing happens. False when 8 requests
    /// are already waiting in this block.
    pub fn request_transport(&mut self, request: crate::TransportRequest) -> bool {
        match self.output.transport.iter_mut().find(|slot| slot.is_none()) {
            Some(slot) => {
                *slot = Some(request);
                true
            }
            None => false,
        }
    }

    /// Tells the subscribers of MIDI-CI property `resource` (an index into
    /// [`MidiCi::properties`](crate::midi::MidiCi::properties)) that its value changed:
    /// Nova asks [`MidiCiHandler::property`](crate::midi::MidiCiHandler::property) for it
    /// on the background worker and sends it to every device subscribed. Several calls
    /// before the worker runs send it once. False for an index beyond the 64th or when the
    /// plugin has no MIDI-CI. Real-time safe: it sets an atomic flag.
    pub fn notify_midi_ci_property(&mut self, resource: usize) -> bool {
        let output = &mut *self.output;
        if resource >= u64::BITS as usize {
            return false;
        }
        output.ci_notify |= 1 << resource;
        true
    }

    /// Queues a task for [`Dsp::run_task`] on the background worker (it starts within
    /// about 50 ms). Returns false when the queue is full.
    pub fn spawn_task(&mut self, task: Message) -> bool {
        self.tasks.push(task)
    }

    /// Sends a message to the editor (`useMessage(name, ...)` there), delivered with its
    /// next update (about 30 per second; several per update are fine). Returns false when
    /// the queue is full (the editor is closed or busy).
    pub fn send_to_editor(&mut self, message: Message) -> bool {
        self.to_editor.push(message)
    }

    /// Sends a binary message to the editor (`client.onBytes(name, ...)` there; `tag` is
    /// [`message_tag`] of the name), delivered with its next update. Up to
    /// [`MAX_PAYLOAD_BYTES`](crate::MAX_PAYLOAD_BYTES); copied into a preallocated queue
    /// (256 KiB, allocated when the editor first opens), so it never allocates. Returns
    /// false when it doesn't fit (the editor is closed or busy) or no editor has opened
    /// yet.
    pub fn send_bytes_to_editor(&mut self, tag: u32, data: &[u8]) -> bool {
        self.to_editor_bytes.push(tag, 0, data)
    }

    /// Sends a message to the plugin's main-thread side
    /// ([`MainThread::message`](crate::MainThread::message), see [`Dsp::main_thread`]),
    /// delivered before its next idle call. Returns false when the queue (256 messages) is
    /// full; without a main-thread side nothing reads it, so it fills.
    pub fn send_to_main(&mut self, message: Message) -> bool {
        self.to_main.push(message)
    }

    /// Sets a writable parameter from the DSP (a "meta" parameter that drives others, a
    /// learned value). The host records it as an edit, with a gesture, at the end of the
    /// block; the DSP sees the new value from the next block. Returns false for unknown or
    /// read-only parameters (use [`Block::set_output`]) or a full queue.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't a parameter; release builds return false.
    pub fn set_param(&mut self, index: usize, plain: f32) -> bool {
        debug_assert!(
            index < self.specs.len(),
            "Block::set_param({index}): not a parameter index (use nova_generated::param_index)"
        );
        let Some(spec) = self.specs.get(index) else {
            return false;
        };
        let output = &mut *self.output;
        if spec.readonly || spec.bypass {
            return false;
        }
        if is_full(&output.outputs) {
            output.dropped += 1;
            return false;
        }
        output.outputs.push(ParamOutput {
            time: output.offset,
            index,
            plain: spec.clamp(plain as f64),
        });
        true
    }

    /// Sets a read-only output parameter (plugin.toml `readonly = true`), e.g. gain
    /// reduction for the host's meter. The host and the editor see it at the end of the
    /// block. Returns false for writable parameters or a full queue.
    ///
    /// # Panics
    ///
    /// In debug builds, when `index` isn't a parameter or the parameter isn't
    /// `readonly = true`; release builds return false.
    pub fn set_output(&mut self, index: usize, plain: f32) -> bool {
        debug_assert!(
            index < self.specs.len(),
            "Block::set_output({index}): not a parameter index (use nova_generated::param_index)"
        );
        let Some(spec) = self.specs.get(index) else {
            return false;
        };
        debug_assert!(
            spec.readonly,
            "Block::set_output: {:?} isn't `readonly = true` in plugin.toml (use set_param to edit it)",
            spec.key
        );
        let output = &mut *self.output;
        if !spec.readonly {
            return false;
        }
        if is_full(&output.outputs) {
            output.dropped += 1;
            return false;
        }
        output.outputs.push(ParamOutput {
            time: output.offset,
            index,
            plain: spec.clamp(plain as f64),
        });
        true
    }

    /// True while the host renders offline (a bounce or freeze): no real-time deadline, so
    /// a plugin may switch to a higher-quality mode.
    pub fn is_offline(&self) -> bool {
        self.offline
    }

    /// Extra input buses (`[[bus]] direction = "input"`), by `nova_generated::bus` index.
    pub fn aux_input_count(&self) -> usize {
        self.aux_inputs.len()
    }

    /// One channel of an extra input bus. Silence when the host hasn't connected it.
    pub fn aux_input(&self, bus: usize, channel: usize) -> Option<&[S]> {
        if !self.is_aux_input_active(bus) {
            return None;
        }
        let (start, len) = (self.start, self.len);
        self.aux_inputs
            .get(bus)?
            .get(channel)
            .map(|buffer| &buffer[start..start + len])
    }

    /// Whether the host has extra input bus `bus` switched on (CLAP audio-ports-activation,
    /// VST3 `activateBus`): an unused sidechain is off, and [`aux_input`](Self::aux_input)
    /// returns `None` for it, so detection can skip the work. Buses start active.
    pub fn is_aux_input_active(&self, bus: usize) -> bool {
        bus < 64 && self.aux_active.inputs & (1 << bus) != 0
    }

    /// Whether extra output bus `bus` is on; [`aux_output_mut`](Self::aux_output_mut)
    /// returns `None` for one that's off (it outputs silence).
    pub fn is_aux_output_active(&self, bus: usize) -> bool {
        bus < 64 && self.aux_active.outputs & (1 << bus) != 0
    }

    /// Extra output buses (`[[bus]] direction = "output"`).
    pub fn aux_output_count(&self) -> usize {
        self.aux_outputs.len()
    }

    /// One channel of an extra output bus, cleared to silence before each block.
    pub fn aux_output_mut(&mut self, bus: usize, channel: usize) -> Option<&mut [S]> {
        if !self.is_aux_output_active(bus) {
            return None;
        }
        let (start, len) = (self.start, self.len);
        self.aux_outputs
            .get_mut(bus)?
            .get_mut(channel)
            .map(|buffer| &mut buffer[start..start + len])
    }
}

/// Copies the main input onto output-shaped buffers: channel `n` from input `n`, every
/// channel from a mono input, silence where the input has fewer channels.
pub(crate) fn fill_from_input<S: crate::Sample>(
    target: &mut [Vec<S>],
    input: &[Vec<S>],
    frames: usize,
) {
    for (index, buffer) in target.iter_mut().enumerate() {
        let source = if input.len() == 1 {
            input.first()
        } else {
            input.get(index)
        };
        match source {
            Some(source) => buffer[..frames].copy_from_slice(&source[..frames]),
            None => buffer[..frames].fill(S::ZERO),
        }
    }
}

impl<'a, S: crate::Sample> Block<'a, S> {
    /// SysEx messages received in this block, `(time, bytes)`, times relative to it. The
    /// bytes are borrowed from the host's block, not from this `Block`, so a message can be
    /// sent on while iterating, whole and without a copy of the DSP's own:
    /// `for (time, data) in block.sysex() { block.send_sysex(time, data); }`.
    pub fn sysex(&self) -> impl Iterator<Item = (u32, &'a [u8])> + use<'a, S> {
        let (start, end) = (self.start as u32, (self.start + self.len) as u32);
        let SysExIn { events, pool } = self.sysex;
        events
            .iter()
            .filter(move |span| span.time >= start && span.time < end)
            .map(move |span| (span.time - start, span.bytes(pool)))
    }
}

impl Block<'_, f32> {
    /// Every main output channel of this stretch as one [`nova_dsp::AudioBlockMut`], for
    /// whole-block arithmetic (`apply_gain_ramp`, `clip`), sub-blocks and channel
    /// subsets. Never allocates.
    pub fn audio_block(&mut self) -> nova_dsp::AudioBlockMut<'_, Vec<f32>> {
        nova_dsp::AudioBlockMut::with_range(self.buffers, self.start, self.len)
    }

    /// The main input of this stretch as the host sent it, as one
    /// [`nova_dsp::AudioBlock`] (see [`Block::input`]).
    pub fn input_block(&self) -> nova_dsp::AudioBlock<'_, Vec<f32>> {
        nova_dsp::AudioBlock::with_range(self.main_input, self.start, self.len)
    }
}

#[cfg(test)]
mod tests;
