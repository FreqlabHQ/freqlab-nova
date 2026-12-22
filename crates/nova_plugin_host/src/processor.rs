//! A hosted plugin's audio-thread half, which is also a graph node.

use std::ptr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::process::{
    CLAP_PROCESS_CONTINUE, CLAP_PROCESS_CONTINUE_IF_NOT_QUIET, CLAP_PROCESS_ERROR,
    CLAP_PROCESS_SLEEP, CLAP_PROCESS_TAIL, clap_process,
};
use nova_graph::{EventBuffer, Node, NodeLayout, ProcessContext, Transport, block_chunks};
use nova_sync::SpscRing;

use crate::events::{InputList, OutputSink, ParamOut, RawEvent, param_event, to_clap};
use crate::host::{IN_AUDIO, flag};
use crate::instance::PluginHandle;
use crate::io::{Block, Pointers, Precision, Scratch};
use crate::quirks::ParamCookies;

/// What the plugin said about its processing state after a block (CLAP's process status).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessStatus {
    /// Keep calling `process`.
    Continue,
    /// Keep calling while the output isn't silent.
    ContinueIfNotQuiet,
    /// Its tail is still ringing.
    Tail,
    /// Asleep: blocks are skipped (silent output) until an event or input arrives.
    Sleep,
    /// The plugin reported an error, or couldn't start processing; the output is silent.
    Error,
}

/// The audio-thread half of a [`ClapInstance`](crate::ClapInstance), from
/// [`activate`](crate::ClapInstance::activate).
///
/// Processing never allocates: buffers, pointer tables and the CLAP event list are made at
/// activation. Audio ports are flattened into one channel list (port 0's channels, then
/// port 1's...), the same layout the graph sees. Parameter changes the main thread makes
/// arrive at the start of each block; parameter changes the plugin makes (from its editor)
/// go to both the output events and back to the main thread
/// ([`HostRequest::ParamChanged`](crate::HostRequest::ParamChanged)).
///
/// Dropping it stops processing and deactivates the plugin. Dropped off the main thread,
/// it leaves deactivating (a main-thread call) to the instance's next use. The graph hands
/// removed nodes back to the main thread, so only an application's own code does that.
pub struct ClapProcessor {
    pub(crate) handle: Arc<PluginHandle>,
    params_in: Arc<SpscRing<(u32, f64)>>,
    params_out: Arc<SpscRing<ParamOut>>,
    input_channels: usize,
    output_channels: usize,
    scratch: Scratch,
    in_buffers: Vec<clap_audio_buffer>,
    out_buffers: Vec<clap_audio_buffer>,
    /// Pointer tables the buffers point into (never reallocated after `new`).
    _pointers: (Pointers, Pointers),
    raw_events: Vec<RawEvent>,
    chunk_events: EventBuffer,
    sample_rate: f64,
    max_block: usize,
    latency: u32,
    precision: Precision,
    steady_time: i64,
    status: ProcessStatus,
    sleeping: bool,
    /// The plugin's tail extension (`get` is callable on the audio thread), and how long
    /// the input has been quiet and event-free while the plugin answered
    /// `CLAP_PROCESS_TAIL`: once that reaches its tail, it sleeps.
    tail: Option<*const clap_sys::ext::tail::clap_plugin_tail>,
    /// Parameter cookies for the events the host sends (read at activation).
    pub(crate) cookies: ParamCookies,
    quiet_frames: u64,
    /// Prepared by a graph for another format than this activation's: silent.
    mismatched: bool,
    pub(crate) name: String,
}

// SAFETY: the raw pointers point into this processor's own heap buffers; the plugin is
// called from whichever single thread owns the processor, as CLAP's audio thread.
unsafe impl Send for ClapProcessor {}

fn clap_buffers(pointers: &mut Pointers) -> Vec<clap_audio_buffer> {
    let buffer = |data32: *mut *mut f32, data64: *mut *mut f64, count: usize| clap_audio_buffer {
        data32,
        data64,
        channel_count: count as u32,
        latency: 0,
        constant_mask: 0,
    };
    match pointers {
        Pointers::F32(ports) => ports
            .iter_mut()
            .map(|port| buffer(port.as_mut_ptr(), ptr::null_mut(), port.len()))
            .collect(),
        Pointers::F64(ports) => ports
            .iter_mut()
            .map(|port| buffer(ptr::null_mut(), port.as_mut_ptr(), port.len()))
            .collect(),
    }
}

/// How a processor is set up at activation.
pub(crate) struct ProcessorSetup {
    pub(crate) inputs: Vec<u32>,
    pub(crate) outputs: Vec<u32>,
    pub(crate) sample_rate: f64,
    pub(crate) max_block: usize,
    pub(crate) latency: u32,
    pub(crate) precision: Precision,
}

impl ClapProcessor {
    pub(crate) fn new(
        handle: Arc<PluginHandle>,
        params_in: Arc<SpscRing<(u32, f64)>>,
        params_out: Arc<SpscRing<ParamOut>>,
        setup: ProcessorSetup,
    ) -> Self {
        let input_channels = setup.inputs.iter().map(|&c| c as usize).sum();
        let output_channels = setup.outputs.iter().map(|&c| c as usize).sum();
        let mut scratch = Scratch::new(
            setup.precision,
            input_channels,
            output_channels,
            setup.max_block,
        );
        let mut in_pointers = scratch.pointers(true, &setup.inputs);
        let mut out_pointers = scratch.pointers(false, &setup.outputs);
        let in_buffers = clap_buffers(&mut in_pointers);
        let out_buffers = clap_buffers(&mut out_pointers);
        Self {
            handle,
            params_in,
            params_out,
            input_channels,
            output_channels,
            scratch,
            in_buffers,
            out_buffers,
            _pointers: (in_pointers, out_pointers),
            raw_events: Vec::with_capacity(
                nova_graph::DEFAULT_EVENT_CAPACITY + crate::instance::PARAM_QUEUE,
            ),
            chunk_events: EventBuffer::default(),
            sample_rate: setup.sample_rate,
            max_block: setup.max_block,
            latency: setup.latency,
            precision: setup.precision,
            steady_time: 0,
            status: ProcessStatus::Continue,
            sleeping: false,
            tail: None,
            cookies: ParamCookies::default(),
            quiet_frames: 0,
            mismatched: false,
            name: String::new(),
        }
    }

    /// Takes the plugin's tail extension, for counting its tail down.
    pub(crate) fn set_tail_extension(
        &mut self,
        tail: Option<*const clap_sys::ext::tail::clap_plugin_tail>,
    ) {
        self.tail = tail;
    }

    /// The plugin's tail now (`tail.get`, an audio-thread call too); `None` for an
    /// infinite tail or a plugin without the extension.
    fn tail_samples(&self) -> Option<u64> {
        let tail = self.tail?;
        // SAFETY: the plugin's extension, valid while it lives; get is [audio-thread].
        let get = unsafe { (*tail).get }?;
        // SAFETY: the audio thread of an active plugin, which the handle keeps alive while this
        // processor exists.
        let samples = unsafe { get(self.handle.plugin) };
        (samples < i32::MAX as u32).then_some(u64::from(samples))
    }

    /// The sample rate it was activated at, in Hz.
    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    /// The largest block it was activated for, in frames.
    pub fn max_block(&self) -> usize {
        self.max_block
    }

    /// The precision the plugin processes in (chosen before activation with
    /// [`ClapInstance::set_precision`](crate::ClapInstance::set_precision)).
    pub fn precision(&self) -> Precision {
        self.precision
    }

    /// The status of the last block.
    pub fn status(&self) -> ProcessStatus {
        self.status
    }

    /// Has the next block reach the plugin even if it said it sleeps and the block is
    /// silent with no events: for offline tools that want what the plugin itself does
    /// with silence (its smoothers settling, its meters) rather than the host's shortcut.
    pub fn wake(&mut self) {
        self.sleeping = false;
    }

    /// Calls `stop_processing` (audio thread), as a host does before its audio stops.
    /// Processing restarts by itself at the next block.
    pub fn stop(&mut self) {
        let plugin = self.handle.plugin;
        if self.handle.processing.swap(false, Ordering::AcqRel)
            // SAFETY: the handle keeps the plugin alive while this processor exists.
            && let Some(stop) = unsafe { (*plugin).stop_processing }
        {
            let _audio = AudioScope::enter();
            // SAFETY: started on this (audio) thread.
            unsafe { stop(plugin) };
        }
    }

    /// Processes `frames` frames (blocks longer than the activation's maximum are split).
    /// If any buffer holds fewer than `frames` samples, only as many frames as the shortest
    /// buffer holds are processed, and the rest of the longer outputs is left as it was.
    /// Missing input channels are silent and extra output channels are left alone.
    pub fn process_block(
        &mut self,
        frames: usize,
        inputs: &[Vec<f32>],
        outputs: &mut [Vec<f32>],
        events: (&EventBuffer, &mut EventBuffer),
        transport: Option<&Transport>,
    ) -> ProcessStatus {
        self.run(&mut Block::f32(frames, inputs, outputs, events, transport));
        self.status
    }

    /// As [`process_block`](Self::process_block) with 64-bit buffers (handed to the plugin
    /// as they are when it processes in [`Precision::F64`], converted otherwise).
    pub fn process_block_f64(
        &mut self,
        frames: usize,
        inputs: &[Vec<f64>],
        outputs: &mut [Vec<f64>],
        events: (&EventBuffer, &mut EventBuffer),
        transport: Option<&Transport>,
    ) -> ProcessStatus {
        self.run(&mut Block::f64(frames, inputs, outputs, events, transport));
        self.status
    }

    fn run(&mut self, block: &mut Block<'_>) {
        let _audio = AudioScope::enter();
        let frames = block.frames;
        if self.mismatched || self.handle.shared.faults.overran() || !self.start() {
            self.status = ProcessStatus::Error;
            block.silence(0, frames);
            return;
        }
        let chunked = frames > self.max_block;
        for chunk in block_chunks(frames, self.max_block) {
            if chunked {
                self.chunk_events
                    .assign_window(block.events_in, chunk.clone());
            }
            self.process_chunk(block, chunk.start, chunk.len(), chunked);
        }
    }

    fn start(&mut self) -> bool {
        if self.handle.processing.load(Ordering::Acquire) {
            return true;
        }
        if !self.handle.active.load(Ordering::Acquire) {
            return false;
        }
        let plugin = self.handle.plugin;
        // SAFETY: active, on the audio thread.
        let started =
            unsafe { (*plugin).start_processing }.is_some_and(|start| unsafe { start(plugin) });
        self.handle.processing.store(started, Ordering::Release);
        started
    }

    fn process_chunk(
        &mut self,
        block: &mut Block<'_>,
        offset: usize,
        frames: usize,
        chunked: bool,
    ) {
        // Inputs into the scratch the plugin reads (the caller's are never handed out).
        let quiet_input = self.scratch.load(&block.audio, offset, frames);
        self.raw_events.clear();
        while self.raw_events.len() < self.raw_events.capacity() {
            let Some((id, value)) = self.params_in.pop() else {
                break;
            };
            let mut event = param_event(0, id, value);
            self.cookies.fill(&mut event);
            self.raw_events.push(event);
        }
        {
            let source = if chunked {
                &self.chunk_events
            } else {
                block.events_in
            };
            for event in source {
                if self.raw_events.len() == self.raw_events.capacity() {
                    break;
                }
                if let Some(mut raw) = to_clap(source, event) {
                    self.cookies.fill(&mut raw);
                    self.raw_events.push(raw);
                }
            }
        }
        let woken = self.handle.shared.take(flag::PROCESS) != 0;
        if self.sleeping && quiet_input && self.raw_events.is_empty() && !woken {
            self.status = ProcessStatus::Sleep;
            block.silence(offset, frames);
            self.steady_time += frames as i64;
            return;
        }
        self.sleeping = false;
        let transport = block.transport.map(crate::events::transport);
        // The source buffer must outlive the call (SysEx bytes are borrowed from it).
        let status = {
            let input_list = InputList::new(&self.raw_events);
            let input_raw = input_list.raw();
            let mut sink = OutputSink {
                events: block.events_out,
                params: &self.params_out,
                offset: offset as u32,
                frames: frames as u32,
            };
            let output_raw = sink.raw();
            let process = clap_process {
                steady_time: self.steady_time,
                frames_count: frames as u32,
                transport: transport.as_ref().map_or(ptr::null(), |t| t as *const _),
                audio_inputs: if self.in_buffers.is_empty() {
                    ptr::null()
                } else {
                    self.in_buffers.as_ptr()
                },
                audio_outputs: if self.out_buffers.is_empty() {
                    ptr::null_mut()
                } else {
                    self.out_buffers.as_mut_ptr()
                },
                audio_inputs_count: self.in_buffers.len() as u32,
                audio_outputs_count: self.out_buffers.len() as u32,
                in_events: &input_raw,
                out_events: &output_raw,
            };
            let plugin = self.handle.plugin;
            self.handle.shared.faults.during_process(|| {
                // SAFETY: the plugin is live and started on this thread; `process` and all it
                // points at outlive the call, and the buffers hold `frames` samples.
                unsafe { (*plugin).process }.map_or(CLAP_PROCESS_ERROR, |process_fn| unsafe {
                    process_fn(plugin, &process)
                })
            })
        };
        self.steady_time += frames as i64;
        if !self
            .scratch
            .verify_output(frames, &self.handle.shared.faults)
        {
            self.status = ProcessStatus::Error;
            block.silence(offset, frames);
            return;
        }
        let quiet_output = self.scratch.store(&mut block.audio, offset, frames);
        self.status = match status {
            CLAP_PROCESS_CONTINUE => ProcessStatus::Continue,
            CLAP_PROCESS_CONTINUE_IF_NOT_QUIET => ProcessStatus::ContinueIfNotQuiet,
            CLAP_PROCESS_TAIL => ProcessStatus::Tail,
            CLAP_PROCESS_SLEEP => ProcessStatus::Sleep,
            _ => ProcessStatus::Error,
        };
        let quiet_block = quiet_input && self.raw_events.is_empty();
        self.quiet_frames = match (self.status, quiet_block) {
            (ProcessStatus::Tail, true) => self.quiet_frames + frames as u64,
            _ => 0,
        };
        self.sleeping = match self.status {
            ProcessStatus::Sleep => true,
            // With no audio outputs there is no quiet flag to go by: a note effect that
            // answers this would otherwise sleep between the notes it generates.
            ProcessStatus::ContinueIfNotQuiet => quiet_output && self.output_channels > 0,
            // CLAP_PROCESS_TAIL: keep processing until the input has been quiet for as
            // long as the plugin's tail, then sleep until input or events come.
            ProcessStatus::Tail => self
                .tail_samples()
                .is_some_and(|tail| self.quiet_frames >= tail),
            _ => false,
        };
        if self.status == ProcessStatus::Error {
            block.silence(offset, frames);
        }
    }
}

/// Marks this thread as the audio thread for the plugin's thread checks while it lives.
pub(crate) struct AudioScope(bool);

impl AudioScope {
    pub(crate) fn enter() -> Self {
        Self(IN_AUDIO.with(|flag| flag.replace(true)))
    }
}

impl Drop for AudioScope {
    fn drop(&mut self) {
        let previous = self.0;
        IN_AUDIO.with(|flag| flag.set(previous));
    }
}

impl std::fmt::Debug for ClapProcessor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClapProcessor")
            .field("name", &self.name)
            .field("sample_rate", &self.sample_rate)
            .field("max_block", &self.max_block)
            .field("input_channels", &self.input_channels)
            .field("output_channels", &self.output_channels)
            .field("latency", &self.latency)
            .field("precision", &self.precision)
            .field("status", &self.status)
            .field("sleeping", &self.sleeping)
            .finish_non_exhaustive()
    }
}

impl Drop for ClapProcessor {
    fn drop(&mut self) {
        self.handle.release_processor();
    }
}

impl Node for ClapProcessor {
    fn layout(&self) -> NodeLayout {
        NodeLayout {
            audio_inputs: self.input_channels as u32,
            audio_outputs: self.output_channels as u32,
            event_input: true,
            event_output: true,
        }
    }

    fn latency(&self) -> u32 {
        self.latency
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn prepare(&mut self, sample_rate: f64, _max_block: usize) {
        // The plugin was activated for one format; the graph splits longer blocks, but a
        // different sample rate needs a new activation.
        self.mismatched = sample_rate != self.sample_rate;
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        self.run(&mut Block::from_context(context));
    }

    fn reset(&mut self) {
        let plugin = self.handle.plugin;
        if self.handle.active.load(Ordering::Acquire)
            // SAFETY: the handle keeps the plugin alive while this processor exists.
            && let Some(reset) = unsafe { (*plugin).reset }
        {
            let _audio = AudioScope::enter();
            // SAFETY: active; reset is an audio-thread call.
            unsafe { reset(plugin) };
        }
    }
}
