//! `run`: the host's ports into one or more core blocks, and the plugin's answers back.
//!
//! - Control inputs become parameter changes at the block's start when the host moved
//!   them (`controls`).
//! - A block longer than the one the plugin was activated for is split, and so is one a
//!   `time:Position` arrives in the middle of, so each piece starts with the transport
//!   the host said.
//! - Any port may be unconnected: a control input keeps its shadow, a control output is
//!   skipped, an audio port reads silence or writes to scratch, an event port is read or
//!   written as empty.
//!
//! Everything here runs on the audio thread from buffers sized at activation: no
//! allocation, no lock beyond the processor's own `try_lock`.

use std::sync::atomic::Ordering;

use nova_format_runtime::{MAX_BLOCK_EVENTS, MAX_SYSEX_BYTES, Outcome};
use nova_lv2_sys::atom::events;
use nova_lv2_sys::ports::{CONTROL, LATENCY, NOTIFY};
use nova_lv2_sys::time::Position;
use nova_plugin_api::{
    ActiveProcessor, AudioPortBuffer, AudioProcessBuffer, EventBuffer, EventLists, InputEventQueue,
    InputEvents, OutputEvents, ParamFlushContext, ProcessContext, ValidatedBuffers,
};

use crate::controls::Controls;
use crate::editor::WriteBack;
use crate::events::{Notify, midi_event, sequence_bytes};
use crate::instance::Instance;
use crate::ports::{Connections, PortMap};
use crate::transport::Clock;

/// Most `time:Position`s one `run` splits at; later ones in the same run are merged into
/// the last.
const MAX_POSITIONS: usize = 8;

/// The processor's per-activation buffers and the transport between runs.
pub(crate) struct Block {
    input_events: InputEventQueue,
    output_events: EventBuffer,
    audio: Audio,
    clock: Clock,
    max_block: u32,
    /// The plugin's parameter edits on their way to the host's ports.
    write_back: WriteBack,
}

/// The audio ports' channel pointers and scratch memory.
struct Audio {
    input_pointers: Vec<Vec<*mut f32>>,
    output_pointers: Vec<Vec<*mut f32>>,
    /// One channel per input channel, in port order: silence for an unconnected port, and
    /// a copy of one that shares memory with an output.
    input_scratch: Vec<Vec<f32>>,
    /// One channel per output channel: where an unconnected output is written.
    output_scratch: Vec<Vec<f32>>,
    /// Each port's channel array is its pointer vector, set once: the vectors are never
    /// resized, so their storage stays where it is when the block moves.
    input_buffers: Vec<AudioPortBuffer>,
    output_buffers: Vec<AudioPortBuffer>,
    /// The last buffer check the ports passed, kept while no channel pointer has moved.
    validated: Option<ValidatedBuffers>,
}

// SAFETY: the raw channel pointers point into the block's own scratch or at the host's
// buffers for one call; the block moves between threads only with the processor lock.
unsafe impl Send for Block {}

fn port_buffers(pointers: &mut [Vec<*mut f32>]) -> Vec<AudioPortBuffer> {
    pointers
        .iter_mut()
        .map(|channels| AudioPortBuffer {
            data32: channels.as_mut_ptr(),
            data64: std::ptr::null_mut(),
            channel_count: channels.len() as u32,
            latency: 0,
            constant_mask: 0,
        })
        .collect()
}

impl Audio {
    fn new(inputs: &[(u32, u32)], outputs: &[(u32, u32)], max_block: usize) -> Self {
        let pointers = |ports: &[(u32, u32)]| -> Vec<Vec<*mut f32>> {
            ports
                .iter()
                .map(|&(_, count)| vec![std::ptr::null_mut(); count as usize])
                .collect()
        };
        let scratch = |ports: &[(u32, u32)]| -> Vec<Vec<f32>> {
            ports
                .iter()
                .flat_map(|&(_, count)| (0..count).map(|_| vec![0.0; max_block]))
                .collect()
        };
        let mut input_pointers = pointers(inputs);
        let mut output_pointers = pointers(outputs);
        Self {
            input_buffers: port_buffers(&mut input_pointers),
            output_buffers: port_buffers(&mut output_pointers),
            input_pointers,
            output_pointers,
            input_scratch: scratch(inputs),
            output_scratch: scratch(outputs),
            validated: None,
        }
    }

    /// Points every channel at the host's buffer from `offset`, or at scratch where the
    /// host connected none (silence for an input), then moves inputs off memory an output
    /// shares. `[realtime-safe]`
    ///
    /// # Safety
    ///
    /// Every connected audio port holds `offset + frames` samples for this `run`, and
    /// `frames` is at most the scratch's length.
    unsafe fn bind(&mut self, ports: &Connections, map: &PortMap, offset: usize, frames: usize) {
        let mut moved = false;
        for (is_input, layout) in [(true, &map.audio_inputs), (false, &map.audio_outputs)] {
            let (pointers, scratch) = if is_input {
                (&mut self.input_pointers, &mut self.input_scratch)
            } else {
                (&mut self.output_pointers, &mut self.output_scratch)
            };
            let mut scratch_at = 0;
            for (channels, &(first, _)) in pointers.iter_mut().zip(layout.iter()) {
                for (channel, pointer) in channels.iter_mut().enumerate() {
                    let host = ports.get(first + channel as u32).cast::<f32>();
                    let data = if host.is_null() {
                        let own = &mut scratch[scratch_at + channel];
                        if is_input {
                            own[..frames].fill(0.0);
                        }
                        own.as_mut_ptr()
                    } else {
                        // SAFETY: the host's buffer holds `offset + frames` samples.
                        unsafe { host.add(offset) }
                    };
                    moved |= *pointer != data;
                    *pointer = data;
                }
                scratch_at += channels.len();
            }
        }
        // SAFETY: every pointer was just bound to `frames` samples of the host's buffers
        // or of scratch.
        moved |= unsafe {
            nova_format_runtime::copy_aliased_inputs(
                &mut self.input_pointers,
                &mut self.input_scratch,
                &self.output_pointers,
                frames,
            )
        };
        if moved {
            self.validated = None;
        }
    }

    /// Zeros `frames` samples of every output channel, through the pointers. After a
    /// `bind` for at least `frames`.
    fn silence(&self, frames: usize) {
        for &channel in self.output_pointers.iter().flatten() {
            // SAFETY: `bind` pointed each channel at `frames` writable samples.
            unsafe { std::ptr::write_bytes(channel, 0, frames) };
        }
    }
}

/// What one `run` works from: the host's ports, read once.
struct Run<'a> {
    instance: &'a Instance,
    control: &'a [u8],
    /// The block's last frame: events the host put later are there.
    last: u32,
    /// The host's block length.
    frames: u32,
}

impl Block {
    /// `[non-realtime]`: allocates everything `run` will use.
    pub(crate) fn new(instance: &Instance) -> Self {
        let max_block = instance.max_block.max(1);
        Self {
            input_events: InputEventQueue::with_capacity(MAX_BLOCK_EVENTS),
            output_events: EventBuffer::with_capacity(MAX_BLOCK_EVENTS, MAX_SYSEX_BYTES),
            audio: Audio::new(
                &instance.map.audio_inputs,
                &instance.map.audio_outputs,
                max_block as usize,
            ),
            clock: Clock::new(instance.sample_rate),
            max_block,
            write_back: WriteBack::new(),
        }
    }

    /// One `run` of `frames`. `[realtime-safe]`
    ///
    /// # Safety
    ///
    /// Every connected port is valid for this `run` (`connect_port`'s contract).
    pub(crate) unsafe fn run(
        &mut self,
        instance: &Instance,
        processor: &mut dyn ActiveProcessor,
        controls: &mut Controls,
        frames: u32,
    ) {
        let urids = &instance.urids;
        // SAFETY: the caller's contract.
        let mut notify =
            unsafe { Notify::open(instance.ports.get(NOTIFY), urids.sequence, urids.midi) };
        let run = Run {
            instance,
            // SAFETY: the caller's contract.
            control: unsafe { sequence_bytes(instance.ports.get(CONTROL)) }.unwrap_or(&[]),
            last: frames.saturating_sub(1),
            frames,
        };
        self.write_back.retry(instance);
        instance
            .editor
            .read_requests(events(run.control, urids.sequence));
        if instance
            .requests
            .state_changed
            .swap(false, Ordering::AcqRel)
        {
            notify.state_changed(urids.object, urids.state_changed);
        }
        let mut positions = [(0u32, Position::default()); MAX_POSITIONS];
        let mut count = 0;
        for (time, kind, body) in events(run.control, urids.sequence) {
            let Some(position) = Position::read(&urids.time, kind, body) else {
                continue;
            };
            let time = time.clamp(0, i64::from(run.last)) as u32;
            if count < MAX_POSITIONS {
                positions[count] = (time, position);
                count += 1;
            } else {
                let merged = &mut positions[MAX_POSITIONS - 1];
                merged.1 = merged.1.updated(&position);
            }
        }
        let positions = &positions[..count];
        if frames == 0 {
            for (_, position) in positions {
                self.clock.apply(position);
            }
            self.flush(&run, processor, controls, &mut notify);
        }
        let mut start = 0u32;
        let mut next = 0;
        while start < frames {
            while let Some((time, position)) = positions.get(next)
                && *time <= start
            {
                self.clock.apply(position);
                next += 1;
            }
            let mut end = start.saturating_add(self.max_block).min(frames);
            if let Some((time, _)) = positions.get(next) {
                end = end.min(*time);
            }
            // SAFETY: the caller's contract, and `start..end` is inside the host's block.
            unsafe {
                self.render(&run, processor, controls, start..end, &mut notify);
            }
            self.clock.advance(end - start);
            start = end;
        }
        let params = instance.caps.params.as_ref();
        for &(port, id) in &instance.map.outputs {
            if let Ok(value) = params.get_value(id) {
                instance
                    .ports
                    .write_control(port, params.plain_value(id, value) as f32);
            }
        }
        instance.editor.write_notices(&mut notify, run.last);
        self.write_back.report_dropped();
        if notify.dropped > 0 {
            nova_log::rtwarn!(
                "lv2: {} output events didn't fit the notify port",
                notify.dropped
            );
        }
    }

    /// A `run` of no frames: the host's parameter changes, through a flush.
    fn flush(
        &mut self,
        run: &Run<'_>,
        processor: &mut dyn ActiveProcessor,
        controls: &mut Controls,
        notify: &mut Notify<'_>,
    ) {
        let mut block = self.input_events.begin();
        controls.read(run.instance, &mut block, run.frames);
        let input = block.events();
        self.output_events.clear();
        let lists = EventLists {
            input: InputEvents::from_slice(input),
            output: OutputEvents::from_buffer(&mut self.output_events),
        };
        let flushed = run.instance.fault.run("lv2 run", || {
            processor.flush_params(ParamFlushContext::new(lists))
        });
        if let Outcome::Ran(Err(error)) = flushed {
            nova_log::rterror!("lv2: the parameter flush failed: {error}");
        }
        for event in self.output_events.iter() {
            notify.event(0, &event);
            self.write_back.queue(run.instance, controls, &event);
        }
    }

    /// Renders `frames` of the host's block, with the control changes first when it is the
    /// block's first piece.
    ///
    /// # Safety
    ///
    /// As [`run`](Self::run), with `frames` inside the host's block.
    unsafe fn render(
        &mut self,
        run: &Run<'_>,
        processor: &mut dyn ActiveProcessor,
        controls: &mut Controls,
        frames: std::ops::Range<u32>,
        notify: &mut Notify<'_>,
    ) {
        let (start, len) = (frames.start, frames.end - frames.start);
        let instance = run.instance;
        let urids = &instance.urids;
        let mut block = self.input_events.begin();
        if start == 0 {
            controls.read(instance, &mut block, run.frames);
        }
        for (time, kind, body) in events(run.control, urids.sequence) {
            let time = time.clamp(0, i64::from(run.last)) as u32;
            if kind != urids.midi || !frames.contains(&time) {
                continue;
            }
            if let Some(event) = midi_event(time - start, body) {
                block.push(event);
            }
        }
        if block.dropped() > 0 {
            nova_log::rtwarn!("lv2: {} input events dropped", block.dropped());
        }
        let input = block.events();
        let audio = &mut self.audio;
        // SAFETY: the caller's contract: the connected ports hold the host's block.
        unsafe {
            audio.bind(&instance.ports, &instance.map, start as usize, len as usize);
        }
        self.output_events.clear();
        let proof = match audio.validated.filter(|proof| len <= proof.frames_count()) {
            Some(proof) => Ok(proof),
            None => {
                // SAFETY: each port's channel array is its pointer vector, which holds the
                // port's `channel_count` pointers.
                let checked = unsafe {
                    AudioProcessBuffer::validate(&audio.input_buffers, &audio.output_buffers, len)
                };
                audio.validated = checked.ok();
                checked
            }
        };
        let rendered = match proof {
            Ok(proof) => {
                // SAFETY: `bind` pointed every channel at `len` samples of the host's
                // buffers or of scratch; `proof` is of these pointers for a block at least
                // this long.
                let buffers = unsafe {
                    AudioProcessBuffer::from_validated(
                        &audio.input_buffers,
                        &mut audio.output_buffers,
                        len,
                        proof,
                    )
                };
                let lists = EventLists {
                    input: InputEvents::from_slice(input),
                    output: OutputEvents::from_buffer(&mut self.output_events),
                };
                let context = ProcessContext::new(len, buffers, lists, Some(self.clock.event()));
                match instance.fault.run("lv2 run", || processor.process(context)) {
                    Outcome::Ran(result) => instance.fault.block_result("lv2", result).is_some(),
                    Outcome::Panicked | Outcome::Latched => false,
                }
            }
            Err(error) => {
                nova_log::rtwarn!("lv2: the host's buffers were refused: {error}");
                false
            }
        };
        if !rendered {
            audio.silence(len as usize);
        }
        for event in self.output_events.iter() {
            notify.event(start + event.time().min(len.saturating_sub(1)), &event);
            self.write_back.queue(instance, controls, &event);
        }
    }
}

impl Instance {
    /// LV2 `run`. `[realtime-safe]`
    ///
    /// # Safety
    ///
    /// Every connected port is valid for this `run` (`connect_port`'s contract).
    pub(crate) unsafe fn run(&self, frames: u32) {
        self.ports
            .write_control(LATENCY, self.latency.load(Ordering::Acquire) as f32);
        self.midnam_changed();
        let Some(mut proc) = self.proc.try_lock() else {
            // SAFETY: the caller's contract.
            unsafe { self.silence(frames) };
            return;
        };
        let state = &mut *proc;
        match (state.active.as_mut(), state.block.as_mut()) {
            // SAFETY: the caller's contract.
            (Some(active), Some(block)) => unsafe {
                block.run(self, active.as_mut(), &mut state.controls, frames);
            },
            // SAFETY: the caller's contract.
            _ => unsafe { self.silence(frames) },
        }
    }

    /// A `run` the plugin can't take (inactive, or the processor is being exchanged):
    /// silent outputs and an empty event output.
    ///
    /// # Safety
    ///
    /// As [`run`](Self::run).
    unsafe fn silence(&self, frames: u32) {
        for &(first, count) in &self.map.audio_outputs {
            for port in first..first + count {
                let data = self.ports.get(port).cast::<f32>();
                if !data.is_null() {
                    // SAFETY: a connected audio port holds `frames` samples.
                    unsafe { std::ptr::write_bytes(data, 0, frames as usize) };
                }
            }
        }
        // SAFETY: the caller's contract.
        unsafe { Notify::open(self.ports.get(NOTIFY), self.urids.sequence, self.urids.midi) };
    }
}
