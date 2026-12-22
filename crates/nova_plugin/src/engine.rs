//! The segment engine: the DSP and everything one stretch of audio needs, shared by the
//! plugin's processor, the offline runner and the web build.
//!
//! A driver feeds the engine one chunk at a time: it calls [`Engine::begin_chunk`], fills
//! the input buffers, reports what happens inside the chunk in time order (parameter
//! changes through [`Engine::split_before`] and [`ParamState`], notes through
//! [`Engine::queue_notes`], SysEx through [`SysExStaging`]), then
//! [`Engine::run_remaining`] and [`Engine::apply_bypass`], and reads the output buffers.
//! The engine decides where the chunk splits ([`Dsp::MIN_SEGMENT`]), retargets the
//! smoothers, calls `Dsp::param_changed` and builds the [`Block`] for each segment, so
//! every driver runs the DSP under the same rules.
//!
//! Nothing here allocates after [`Engine::new`].

use crate::events::Event;
use crate::hot::DspSlot;
use crate::info::{BusDirection, PluginInfo};
use crate::plugin_dsp::{
    ActiveBuses, Block, BlockOutput, Dsp, Message, SYSEX_POOL_BYTES, SysExIn, SysExSpan, Transport,
    changed_params,
};
use crate::sample::Sample;

pub(crate) mod buffers;
mod bypass;

#[cfg(not(target_family = "wasm"))]
pub(crate) use buffers::all_finite;
pub(crate) use buffers::{all_finite_as, from_dsp, mix_to_mono, to_dsp};
use bypass::Bypass;

/// SysEx messages kept per host block.
pub(crate) const MAX_SYSEX_EVENTS: usize = 256;

/// What a [`Block`] reaches outside the engine: the queues the DSP answers through and
/// what the host said about this block. Borrowed from the driver for each call.
pub(crate) struct Links<'a> {
    pub(crate) to_editor: &'a nova_sync::SpscRing<Message>,
    pub(crate) to_editor_bytes: &'a crate::payload::ByteQueue,
    pub(crate) to_main: &'a nova_sync::SpscRing<Message>,
    pub(crate) tasks: &'a nova_sync::SpscRing<Message>,
    pub(crate) transport: Option<&'a Transport>,
    pub(crate) workgroup: Option<&'a nova_plugin_api::AudioWorkgroup>,
    pub(crate) aux_active: ActiveBuses,
    pub(crate) offline: bool,
}

/// The parameter values the DSP hears, and how they get there: each parameter's base
/// value (what the host and editor see) plus the host's mono modulation, the smoothers
/// behind `Block::smoothed`, and the values the DSP was last told of.
pub(crate) struct ParamState {
    specs: &'static [nova_params::ParamSpec],
    /// Base plus modulation: what `Block::param` returns.
    values: Vec<f32>,
    base: Vec<f32>,
    /// The host's mono modulation per parameter, in host units (0 when none).
    modulation: Vec<f64>,
    /// One smoother per parameter, retargeted at each segment that follows a change.
    smoothers: Vec<nova_params::ParamSmoother>,
    /// The values the DSP last saw, for `Dsp::param_changed`.
    seen: Vec<f32>,
    /// Whether `values` changed since the last segment.
    changed: bool,
}

impl ParamState {
    fn new(specs: &'static [nova_params::ParamSpec], values: Vec<f32>, sample_rate: f64) -> Self {
        Self {
            specs,
            smoothers: specs
                .iter()
                .zip(&values)
                .map(|(spec, value)| {
                    nova_params::ParamSmoother::for_param(spec, *value, sample_rate)
                })
                .collect(),
            base: values.clone(),
            modulation: vec![0.0; values.len()],
            seen: values.clone(),
            changed: false,
            values,
        }
    }

    /// Every parameter's plain value as the DSP hears it, by index.
    pub(crate) fn values(&self) -> &[f32] {
        &self.values
    }

    /// Sets parameter `index`'s unmodulated value, from the next segment on.
    #[inline]
    pub(crate) fn set_base(&mut self, index: usize, value: f32) {
        self.base[index] = value;
        self.refresh(index);
    }

    /// Sets every parameter's unmodulated value (a read of the plugin's parameter store).
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn set_all_base(&mut self, values: &[f32]) {
        self.base.copy_from_slice(values);
        for index in 0..self.values.len() {
            self.refresh(index);
        }
    }

    /// Sets the host's mono modulation of parameter `index` (host units), from the next
    /// segment on. Only hosts modulate.
    #[cfg(not(target_family = "wasm"))]
    #[inline]
    pub(crate) fn set_modulation(&mut self, index: usize, amount: f64) {
        self.modulation[index] = amount;
        self.refresh(index);
    }

    #[inline]
    fn refresh(&mut self, index: usize) {
        let offset = self.modulation[index];
        self.values[index] = if offset == 0.0 {
            self.base[index]
        } else {
            self.specs[index].offset_host(f64::from(self.base[index]), offset) as f32
        };
        self.changed = true;
    }

    /// Before a segment: retargets the smoothers and tells the DSP of each changed value.
    /// Retargeting a smoother to the value it already has and comparing an unchanged
    /// value are no-ops, so a segment after no change skips both walks.
    fn deliver_changes<D: Dsp>(&mut self, dsp: &mut DspSlot<D>) {
        if !std::mem::take(&mut self.changed) {
            return;
        }
        for (smoother, value) in self.smoothers.iter_mut().zip(&self.values) {
            smoother.set_target(*value);
        }
        changed_params(&mut self.seen, &self.values, |index, value| {
            dsp.param_changed(index, value)
        });
    }
}

/// Notes (and per-voice modulation) on their way to the DSP: queued for the chunk in
/// time order, handed over segment by segment, or carried to the next block when a call
/// has no audio.
pub(crate) struct NoteStaging {
    pending: Vec<Event>,
    segment: Vec<Event>,
    carried: Vec<Event>,
    capacity: usize,
    /// Notes that found their queue full, since the driver last looked.
    pub(crate) dropped: u32,
}

impl NoteStaging {
    fn new(capacity: usize) -> Self {
        Self {
            pending: Vec::with_capacity(capacity),
            segment: Vec::with_capacity(capacity),
            carried: Vec::with_capacity(capacity),
            capacity,
            dropped: 0,
        }
    }

    /// How many notes each queue holds.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    /// Queues `note` at `time` in the chunk, or with `None` (a call without audio, or
    /// input that arrives between blocks) for the start of the next block. A full queue
    /// drops it and counts the drop.
    pub(crate) fn stage(&mut self, note: Event, time: Option<usize>) {
        let (queue, time) = match time {
            Some(time) => (&mut self.pending, time as u32),
            None => (&mut self.carried, 0),
        };
        if queue.len() < self.capacity {
            queue.push(Event { time, ..note });
        } else {
            self.dropped += 1;
        }
    }

    fn begin_chunk(&mut self, first: bool) {
        self.pending.clear();
        if first {
            self.pending.append(&mut self.carried);
        }
    }

    /// Moves the notes before `end` into the segment's list, with times from `start`.
    fn take_segment(&mut self, start: usize, end: usize) {
        // Pending notes are in time order: the prefix before `end` belongs here.
        let count = self
            .pending
            .iter()
            .take_while(|note| (note.time as usize) < end)
            .count();
        self.segment.clear();
        for note in self.pending.drain(..count) {
            self.segment.push(Event {
                time: note.time.saturating_sub(start as u32),
                ..note
            });
        }
    }
}

/// SysEx for the current chunk: each message's place in the pool. The bytes are copied in
/// as events are walked, because the host's buffers only live for the call and the DSP sees
/// them per segment.
pub(crate) struct SysExStaging {
    pub(crate) events: Vec<SysExSpan>,
    pub(crate) pool: Vec<u8>,
}

impl SysExStaging {
    /// Room for a block's SysEx. With `enabled` false (a plugin without a note input) it
    /// has no room and refuses every message.
    pub(crate) fn new(enabled: bool) -> Self {
        let (events, bytes) = if enabled {
            (MAX_SYSEX_EVENTS, SYSEX_POOL_BYTES)
        } else {
            (0, 0)
        };
        Self {
            events: Vec::with_capacity(events),
            pool: Vec::with_capacity(bytes),
        }
    }

    /// Queues one message at `time` in the chunk; false (queuing nothing) when the list
    /// or the pool is full.
    pub(crate) fn queue(&mut self, time: usize, data: &[u8]) -> bool {
        if self.events.len() >= self.events.capacity()
            || self.pool.len() + data.len() > self.pool.capacity()
        {
            return false;
        }
        self.events.push(SysExSpan {
            time: time as u32,
            start: self.pool.len() as u32,
            len: data.len() as u32,
        });
        self.pool.extend_from_slice(data);
        true
    }

    /// Queues the messages that waited for a block (`bytes`, split by `lengths`) at the
    /// start of the chunk, as far as there is room; returns how many didn't fit.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn queue_carried(&mut self, bytes: &[u8], lengths: &[u32]) -> u32 {
        let mut rest = bytes;
        let mut dropped = 0;
        for &length in lengths {
            let (message, after) = rest.split_at(length as usize);
            rest = after;
            dropped += u32::from(!self.queue(0, message));
        }
        dropped
    }

    pub(crate) fn clear(&mut self) {
        self.events.clear();
        self.pool.clear();
    }
}

/// The audio buffers in the DSP's sample type, each a block long.
pub(crate) struct Buses<S> {
    /// The main bus, processed in place: the output layout's channels.
    pub(crate) work: Vec<Vec<S>>,
    /// One sample per channel of the main bus, for `Block::for_each_frame`.
    frame: Vec<S>,
    /// The main input as the host gave it (the input layout's channels), for
    /// `Block::input` and the bypass path.
    pub(crate) main_in: Vec<Vec<S>>,
    /// Extra input and output buses: bus → channel → samples.
    pub(crate) aux_in: Vec<Vec<Vec<S>>>,
    pub(crate) aux_out: Vec<Vec<Vec<S>>>,
}

impl<S: Sample> Buses<S> {
    pub(crate) fn silence_main(&mut self, frames: usize) {
        for channel in &mut self.work {
            channel[..frames].fill(S::ZERO);
        }
    }

    pub(crate) fn silence_aux_out(&mut self, bus: usize, frames: usize) {
        for channel in &mut self.aux_out[bus] {
            channel[..frames].fill(S::ZERO);
        }
    }
}

/// What [`Engine::new`] sizes the engine from.
pub(crate) struct Setup {
    pub(crate) info: &'static PluginInfo,
    pub(crate) sample_rate: f64,
    pub(crate) max_block: usize,
    /// Channels of the main bus (the output layout's).
    pub(crate) channels: usize,
    /// Channels of the main input (0 without one).
    pub(crate) input_channels: usize,
    /// The parameters' plain values, as given to `Dsp::new`.
    pub(crate) values: Vec<f32>,
    /// Notes each note queue holds.
    pub(crate) note_capacity: usize,
    pub(crate) sysex: SysExStaging,
    pub(crate) output: BlockOutput,
}

/// One DSP and the state of its processing.
pub(crate) struct Engine<D: Dsp> {
    pub(crate) dsp: DspSlot<D>,
    pub(crate) params: ParamState,
    pub(crate) notes: NoteStaging,
    pub(crate) sysex: SysExStaging,
    pub(crate) buses: Buses<D::Sample>,
    pub(crate) output: BlockOutput,
    bypass: Bypass<D::Sample>,
    sample_rate: f64,
    /// Offset of the current chunk within the host's block (oversized blocks are split).
    chunk_offset: usize,
    /// Where the next segment starts within the chunk.
    segment_start: usize,
    /// Blocks whose output had a NaN or infinity (silenced), since the driver last looked.
    pub(crate) non_finite_blocks: u32,
}

impl<D: Dsp> Engine<D> {
    /// `[main-thread]` Allocates everything `dsp` will be run with.
    pub(crate) fn new(dsp: DspSlot<D>, setup: Setup) -> Self {
        let Setup {
            info,
            sample_rate,
            max_block,
            channels,
            input_channels,
            values,
            note_capacity,
            sysex,
            output,
        } = setup;
        let silence = |channels: usize| vec![vec![D::Sample::ZERO; max_block]; channels];
        let aux = |direction| {
            info.aux_buses(direction)
                .map(|bus| silence(bus.channels as usize))
                .collect()
        };
        Self {
            bypass: Bypass::new(
                info,
                &values,
                silence(channels),
                dsp.latency() as usize,
                sample_rate,
            ),
            dsp,
            params: ParamState::new(info.params, values, sample_rate),
            notes: NoteStaging::new(note_capacity),
            sysex,
            buses: Buses {
                work: silence(channels),
                frame: vec![D::Sample::ZERO; channels],
                main_in: silence(input_channels),
                aux_in: aux(BusDirection::Input),
                aux_out: aux(BusDirection::Output),
            },
            output,
            sample_rate,
            chunk_offset: 0,
            segment_start: 0,
            non_finite_blocks: 0,
        }
    }

    /// An engine for a driver with no host to negotiate buses with (the offline runner, a
    /// graph node): the declared configuration with `channels` outputs, else mono or
    /// stereo, and every parameter at its default.
    pub(crate) fn hostless(
        info: &'static PluginInfo,
        sample_rate: f64,
        max_block: usize,
        channels: usize,
        plugin_format: crate::PluginFormat,
    ) -> Self {
        let values: Vec<f32> = info.params.iter().map(|spec| spec.default as f32).collect();
        let config = info
            .io_configs
            .iter()
            .find(|config| config.output.channels as usize == channels);
        let layout = config.map_or(
            if channels == 1 {
                &crate::ChannelLayout::MONO
            } else {
                &crate::ChannelLayout::STEREO
            },
            |config| config.output,
        );
        let input_layout = if info.is_instrument() {
            None
        } else {
            Some(config.and_then(|config| config.input).unwrap_or(layout))
        };
        let context = crate::DspContext {
            sample_rate,
            max_block,
            min_block: 1,
            channels,
            layout,
            input_layout,
            input_channels: input_layout.map_or(0, |layout| layout.channels as usize),
            is_instrument: info.is_instrument(),
            plugin_format,
        };
        Self::new(
            DspSlot::Static(D::new(&context, &values)),
            Setup {
                info,
                sample_rate,
                max_block,
                channels,
                input_channels: context.input_channels,
                values,
                note_capacity: D::EVENT_CAPACITY.max(64),
                sysex: SysExStaging::new(true),
                output: BlockOutput::with_capacity(D::EVENT_CAPACITY),
            },
        )
    }

    /// Starts a chunk of `frames` at `offset` in the host's block: the extra outputs
    /// start silent, the chunk's SysEx list is empty, and the first chunk of a block
    /// takes the notes carried from before it.
    pub(crate) fn begin_chunk(&mut self, offset: usize, frames: usize) {
        self.chunk_offset = offset;
        self.segment_start = 0;
        for bus in &mut self.buses.aux_out {
            for channel in bus.iter_mut() {
                channel[..frames].fill(D::Sample::ZERO);
            }
        }
        self.sysex.clear();
        self.notes.begin_chunk(offset == 0);
    }

    /// Call before applying a change (a parameter value, mono modulation) at `time` in
    /// the chunk: runs the DSP up to `time` when that is at least [`Dsp::MIN_SEGMENT`]
    /// after the last split. A closer change takes effect from that earlier split.
    #[inline]
    pub(crate) fn split_before(&mut self, time: usize, links: &Links<'_>) {
        // Saturating: `MIN_SEGMENT = u32::MAX` (never split) is usize::MAX on 32-bit
        // targets (the web build).
        let min_segment = D::MIN_SEGMENT.max(1) as usize;
        if time >= self.segment_start.saturating_add(min_segment) {
            self.split_at(time, links);
        }
    }

    fn split_at(&mut self, time: usize, links: &Links<'_>) {
        self.run_segment(self.segment_start, time, links);
        self.segment_start = time;
    }

    /// `time` in the current chunk as a time in the host's block.
    pub(crate) fn block_time(&self, time: usize) -> u32 {
        (self.chunk_offset + time) as u32
    }

    /// Queues notes that belong together (a note and what follows it) at `time` in the
    /// chunk; with `None` they are carried to the start of the next block. When the
    /// chunk's queue is full the DSP is run up to `time` first, so the queue empties
    /// instead of dropping a note-off and leaving a note stuck.
    pub(crate) fn queue_notes(
        &mut self,
        notes: impl IntoIterator<Item = Event>,
        time: Option<usize>,
        links: &Links<'_>,
    ) {
        if let Some(time) = time
            && self.notes.pending.len() == self.notes.capacity
            && time > self.segment_start
        {
            self.split_at(time, links);
        }
        for note in notes {
            self.notes.stage(note, time);
        }
    }

    /// Runs the DSP on what is left of the chunk of `frames`.
    pub(crate) fn run_remaining(&mut self, frames: usize, links: &Links<'_>) {
        self.run_segment(self.segment_start, frames, links);
        self.segment_start = frames;
    }

    /// Runs the DSP on `[start, end)` of the chunk with the notes that fall inside it.
    fn run_segment(&mut self, start: usize, end: usize, links: &Links<'_>) {
        if end <= start {
            return;
        }
        self.notes.take_segment(start, end);
        self.output.offset = self.block_time(start);
        self.params.deliver_changes(&mut self.dsp);
        let mut block = Block {
            buffers: &mut self.buses.work,
            frame: &mut self.buses.frame,
            aux_inputs: &self.buses.aux_in,
            aux_outputs: &mut self.buses.aux_out,
            aux_active: links.aux_active,
            start,
            len: end - start,
            params: &self.params.values,
            smoothers: &mut self.params.smoothers,
            main_input: &self.buses.main_in,
            specs: self.params.specs,
            notes: &self.notes.segment,
            sysex: SysExIn {
                events: &self.sysex.events,
                pool: &self.sysex.pool,
            },
            sample_rate: self.sample_rate,
            output: &mut self.output,
            transport: links.transport,
            to_editor: links.to_editor,
            to_editor_bytes: links.to_editor_bytes,
            to_main: links.to_main,
            tasks: links.tasks,
            offline: links.offline,
            workgroup: links.workgroup,
        };
        self.dsp.process(&mut block);
    }

    /// After the chunk's last segment: crossfades the main bus to the dry input (delayed
    /// by the latency the DSP reported at activation, so bypass doesn't shift timing) or,
    /// for instruments, to silence, following the bypass parameter. Extra outputs fade
    /// to silence.
    pub(crate) fn apply_bypass(&mut self, frames: usize) {
        self.bypass
            .apply(&mut self.buses, &self.params.values, frames);
    }

    /// The DSP put a NaN or infinity in a block the driver has silenced: resets it, so a
    /// value stuck in a filter's state doesn't keep the plugin muted, and counts the
    /// block.
    pub(crate) fn recover_from_non_finite(&mut self) {
        self.dsp.reset();
        self.non_finite_blocks += 1;
    }

    /// For drivers that hand the output on as `f32` without testing it on the way (the
    /// offline runner, a graph node): silences every bus of the chunk that would hold a
    /// NaN or infinity as `f32`, and resets the DSP if one did. Returns whether the chunk
    /// was finite.
    pub(crate) fn silence_non_finite(&mut self, frames: usize) -> bool {
        let finite = |channels: &[Vec<D::Sample>]| all_finite_as(channels, frames, Sample::to_f32);
        let mut all = true;
        if !finite(&self.buses.work) {
            self.buses.silence_main(frames);
            all = false;
        }
        for bus in 0..self.buses.aux_out.len() {
            if !finite(&self.buses.aux_out[bus]) {
                self.buses.silence_aux_out(bus, frames);
                all = false;
            }
        }
        if !all {
            self.recover_from_non_finite();
        }
        all
    }

    /// A whole state was loaded into the parameters: they start at their values instead
    /// of gliding there, the DSP hears of it (`Dsp::state_loaded`), and the dry path
    /// forgets the audio from before.
    pub(crate) fn state_loaded(&mut self) {
        for (smoother, value) in self.params.smoothers.iter_mut().zip(&self.params.values) {
            smoother.reset(*value);
        }
        self.dsp.state_loaded(&self.params.values);
        self.bypass.clear();
    }

    /// The host reset the plugin: the DSP's state, the dry path and the notes waiting
    /// for the next block are cleared.
    pub(crate) fn reset(&mut self) {
        self.dsp.reset();
        self.bypass.clear();
        self.notes.carried.clear();
    }
}
