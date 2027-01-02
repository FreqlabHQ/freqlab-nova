//! Offline rendering: runs a [`Dsp`] without a host, for DSP tests, `nova render`, and
//! signal recordings that the browser mode replays.
//!
//! [`OfflineRunner`] runs the DSP on the engine the plugin's processor uses, so the same
//! rules hold: blocks split at parameter changes ([`Dsp::MIN_SEGMENT`]), smoothing, the
//! bypass crossfade and the silencing of non-finite output, messages, tasks and plugin
//! data. It does so synchronously on the calling thread, so a test can feed audio and
//! events and inspect what comes out. For a test through the real CLAP entry, use
//! [`testing::ClapTestHost`](crate::testing) (the `testing` feature).

use std::sync::Arc;

use base64::Engine as _;
use nova_signal::{OfflineAnalysis, SignalSources, SignalTap, encode_batch};

use crate::engine::{Engine, Links, SysExStaging, from_dsp, mix_to_mono, to_dsp};
use crate::events::Event;
use crate::info::BusDirection;
use crate::info::PluginInfo;
use crate::plugin_dsp::{Dsp, NoteEnd, Transport};
use crate::sample::Sample;

/// Something that happens at a sample position during a render.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum TimedEvent {
    /// Sets a parameter (plain value) by key.
    Param {
        /// Samples from the start of the render.
        sample: u64,
        /// The parameter's plugin.toml key.
        key: String,
        /// The plain value.
        value: f64,
    },
    /// A note event; its own `time` is ignored in favour of `sample`.
    Note {
        /// Samples from the start of the render.
        sample: u64,
        /// The event.
        event: Event,
    },
}

impl TimedEvent {
    fn sample(&self) -> u64 {
        match self {
            Self::Param { sample, .. } | Self::Note { sample, .. } => *sample,
        }
    }
}

/// What happens inside one block, at a sample offset from its start.
enum BlockEvent {
    /// Parameter `index` takes the plain `value` at `time`.
    Param { time: u32, index: usize, value: f32 },
    /// A note event, at its own time.
    Note(Event),
}

/// Runs a [`Dsp`] without a host. Built from the plugin's generated info
/// (`&nova_generated::PLUGIN`):
///
/// ```ignore
/// // In the plugin crate's tests: `nova_generated` comes from its build script.
/// let mut runner = OfflineRunner::<Gain>::new(&nova_generated::PLUGIN, 48_000.0, 512, 2);
/// runner.set_param("gain", -6.0);
/// let mut audio = vec![vec![1.0_f32; 512]; 2];
/// runner.process_block(&mut audio, &[]);
/// ```
pub struct OfflineRunner<D: Dsp> {
    info: &'static PluginInfo,
    /// The same engine the plugin's processor drives, in the DSP's sample type. The
    /// runner's own API is `f32`; samples are converted on the way in and out.
    engine: Engine<D>,
    /// The extra outputs of the last block as `f32`, for [`aux_output`](Self::aux_output).
    aux_out: Vec<Vec<Vec<f32>>>,
    /// SysEx queued for the next block.
    sysex_next: SysExStaging,
    offline: bool,
    to_editor: nova_sync::SpscRing<crate::plugin_dsp::Message>,
    to_editor_bytes: crate::payload::ByteQueue,
    to_main: nova_sync::SpscRing<crate::plugin_dsp::Message>,
    /// Scratch for binary messages' payloads and answers.
    bytes_in: Vec<u8>,
    bytes_answer: Vec<u8>,
    tasks: nova_sync::SpscRing<crate::plugin_dsp::Message>,
    mono: Vec<f32>,
    block_size: usize,
    sample_rate: f64,
    position: u64,
    sources: Arc<SignalSources>,
    input_tap: Arc<SignalTap>,
    output_tap: Arc<SignalTap>,
    transport: Option<Transport>,
}

impl<D: Dsp> std::fmt::Debug for OfflineRunner<D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OfflineRunner")
            .field("plugin", &self.info.id)
            .field("sample_rate", &self.sample_rate)
            .field("block_size", &self.block_size)
            .field("position", &self.position)
            .finish_non_exhaustive()
    }
}

impl<D: Dsp> OfflineRunner<D> {
    /// Creates the DSP with each parameter at its default.
    pub fn new(
        info: &'static PluginInfo,
        sample_rate: f64,
        block_size: usize,
        channels: usize,
    ) -> Self {
        Self::with_plugin_format(
            info,
            sample_rate,
            block_size,
            channels,
            crate::PluginFormat::Offline,
        )
    }

    /// As [`OfflineRunner::new`], telling the DSP it runs in `plugin_format`
    /// ([`DspContext::plugin_format`](crate::DspContext::plugin_format); the web build
    /// passes [`PluginFormat::Web`](crate::PluginFormat::Web)).
    pub fn with_plugin_format(
        info: &'static PluginInfo,
        sample_rate: f64,
        block_size: usize,
        channels: usize,
        plugin_format: crate::PluginFormat,
    ) -> Self {
        let input_tap = Arc::new(SignalTap::new());
        let output_tap = Arc::new(SignalTap::new());
        let sources = Arc::new(SignalSources::new(vec![
            ("input".into(), input_tap.clone()),
            ("output".into(), output_tap.clone()),
        ]));
        sources.set_sample_rate(sample_rate);
        Self {
            info,
            engine: Engine::hostless(info, sample_rate, block_size, channels, plugin_format),
            aux_out: info
                .aux_buses(BusDirection::Output)
                .map(|bus| vec![vec![0.0; block_size]; bus.channels as usize])
                .collect(),
            sysex_next: SysExStaging::new(true),
            offline: true,
            to_editor: nova_sync::SpscRing::new(1024),
            to_editor_bytes: crate::payload::ByteQueue::allocated(256 * 1024),
            to_main: nova_sync::SpscRing::new(256),
            bytes_in: Vec::new(),
            bytes_answer: Vec::new(),
            tasks: nova_sync::SpscRing::new(256),
            mono: vec![0.0; block_size],
            block_size,
            sample_rate,
            position: 0,
            sources,
            input_tap,
            output_tap,
            transport: None,
        }
    }

    /// The DSP, to inspect its state.
    pub fn dsp(&self) -> &D {
        self.engine.dsp.as_static()
    }

    /// The DSP, to change it between blocks (as a host reset or a message would).
    pub fn dsp_mut(&mut self) -> &mut D {
        self.engine.dsp.as_static_mut()
    }

    /// Resets the plugin as a host does (a transport jump, say): the DSP gets
    /// [`Dsp::reset`], and the bypass path's delayed input and any notes waiting for the
    /// next block are dropped.
    pub fn reset(&mut self) {
        self.engine.reset();
        self.sources.notes.all_off(self.position);
    }

    /// Sets a parameter (plain value, clamped) by key. Returns false for unknown keys.
    pub fn set_param(&mut self, key: &str, value: f64) -> bool {
        match self.info.params.iter().position(|spec| spec.key == key) {
            Some(index) => self.set_param_index(index, value),
            None => false,
        }
    }

    /// Sets a parameter by index (its position in `PARAMS`) to a plain value, clamped.
    pub fn set_param_index(&mut self, index: usize, value: f64) -> bool {
        match self.info.params.get(index) {
            Some(spec) => {
                self.engine.params.set_base(index, spec.clamp(value) as f32);
                true
            }
            None => false,
        }
    }

    /// Read-only parameter values (`Block::set_output`) the DSP set in the last block:
    /// `(index, plain)`.
    pub fn param_outputs(&self) -> impl Iterator<Item = (usize, f64)> + '_ {
        self.engine
            .output
            .outputs
            .iter()
            .map(|output| (output.index, output.plain))
    }

    /// The signal sources the runner's taps feed (for live analysis, as the web build does).
    pub(crate) fn signal_sources(&self) -> &Arc<SignalSources> {
        &self.sources
    }

    /// The transport every following block sees (`None`: no host transport).
    pub fn set_transport(&mut self, transport: Option<Transport>) {
        self.transport = transport;
    }

    /// Simulates a host loading a saved state with these plain values while active: the
    /// DSP gets [`Dsp::state_loaded`] before the next block, as in a plugin.
    pub fn load_state(&mut self, params: &[(&str, f64)]) {
        for (key, value) in params {
            self.set_param(key, *value);
        }
        self.engine.state_loaded();
        // As the plugin does: notes from before the load are gone.
        self.sources.notes.all_off(self.position);
    }

    /// Simulates the editor (or a loaded state) setting the plugin data: runs
    /// [`Dsp::prepare_data`] and hands the result to the DSP, as a plugin does.
    pub fn set_data(&mut self, data: &crate::DataMap) {
        if let Some(prepared) = D::prepare_data(data, Some(self.sample_rate)) {
            drop(self.engine.dsp.receive_data(prepared));
        }
    }

    /// Note-end events reported by the DSP in the last `process` call.
    pub fn sent_note_ends(&self) -> &[NoteEnd] {
        &self.engine.output.note_ends
    }

    /// MIDI 2.0 packets the DSP sent in the last block (`Block::send_ump`): `(time, words)`.
    pub fn sent_ump(&self) -> &[(u32, [u32; 4])] {
        &self.engine.output.ump
    }

    /// Note and MIDI events the DSP sent in the last `process` call.
    pub fn sent_notes(&self) -> &[Event] {
        &self.engine.output.notes
    }

    /// How many blocks so far the DSP filled with NaN or infinity. Each came back silent,
    /// so a test that only looks at the audio can't see them: assert this is 0.
    pub fn silenced_blocks(&self) -> u32 {
        self.engine.non_finite_blocks
    }

    /// Whether blocks report `Block::is_offline` (true by default: this is an offline render).
    pub fn set_offline(&mut self, offline: bool) {
        self.offline = offline;
    }

    /// Extra input bus `bus` for the following blocks: one Vec per channel, at least a
    /// block long (the first `block_size` samples of each block are used; set it per block).
    pub fn set_aux_input(&mut self, bus: usize, channels: &[Vec<f32>]) {
        if let Some(target) = self.engine.buses.aux_in.get_mut(bus) {
            for (target, source) in target.iter_mut().zip(channels) {
                let len = target.len().min(source.len());
                for (to, from) in target[..len].iter_mut().zip(source) {
                    *to = D::Sample::from_f32(*from);
                }
                target[len..].fill(D::Sample::ZERO);
            }
        }
    }

    /// Extra output bus `bus` from the last `process` call (one Vec per channel).
    pub fn aux_output(&self, bus: usize) -> Option<&[Vec<f32>]> {
        self.aux_out.get(bus).map(Vec::as_slice)
    }

    /// Processes one block (at most `block_size` frames) in place, as the plugin's
    /// processor would: the bypass parameter crossfades to the dry signal, and a block
    /// the DSP fills with NaN or infinity comes back silent. `notes` are in time order,
    /// with times relative to the block.
    ///
    /// # Panics
    ///
    /// When a channel is shorter than the first: the block is as long as the first channel
    /// (at most `block_size`), and every channel is read and written that far.
    pub fn process_block(&mut self, channels: &mut [Vec<f32>], notes: &[Event]) {
        self.run_block(channels, notes.iter().map(|note| BlockEvent::Note(*note)));
    }

    /// One block with what happens inside it, in time order.
    fn run_block(&mut self, channels: &mut [Vec<f32>], events: impl Iterator<Item = BlockEvent>) {
        let frames = channels.first().map_or(0, Vec::len).min(self.block_size);
        let is_instrument = self.info.is_instrument();
        let engine = &mut self.engine;
        engine.begin_chunk(0, frames);
        // The chunk's (now empty) SysEx list for what was queued since the last block.
        std::mem::swap(&mut engine.sysex, &mut self.sysex_next);
        for (index, buffer) in engine.buses.main_in.iter_mut().enumerate() {
            match channels.get(index) {
                Some(input) => to_dsp(&input[..frames], &mut buffer[..frames]),
                None => buffer[..frames].fill(D::Sample::ZERO),
            }
        }
        for (index, buffer) in engine.buses.work.iter_mut().enumerate() {
            // As the plugin maps its input onto the output's channels: one input channel
            // reaches every output channel (a mono track into a stereo effect).
            let input = if channels.len() == 1 {
                channels.first()
            } else {
                channels.get(index)
            };
            match input.filter(|_| !is_instrument) {
                Some(input) => to_dsp(&input[..frames], &mut buffer[..frames]),
                None => buffer[..frames].fill(D::Sample::ZERO),
            }
        }
        if !is_instrument {
            mix_to_mono(&engine.buses.work, &mut self.mono[..frames]);
            self.input_tap.write(&self.mono[..frames]);
        }
        engine.output.clear();
        let links = Links {
            to_editor: &self.to_editor,
            to_editor_bytes: &self.to_editor_bytes,
            to_main: &self.to_main,
            tasks: &self.tasks,
            transport: self.transport.as_ref(),
            workgroup: None,
            aux_active: crate::plugin_dsp::ActiveBuses::ALL,
            offline: self.offline,
        };
        // As in the plugin: an event past the block's end lands on its last sample, and
        // in a block without audio values apply now and notes wait for the next block.
        let place = |time: u32| frames.checked_sub(1).map(|last| (time as usize).min(last));
        let (sources, position) = (&self.sources, self.position);
        let _ftz = crate::denormals::ScopedFlushToZero::enter();
        // Debug builds abort on an allocation here, as the plugin's processor does, so
        // DSP unit tests catch it (with the plugin's checking allocator installed).
        nova_alloc_check::assert_no_alloc(|| {
            for event in events {
                match event {
                    BlockEvent::Param { time, index, value } => {
                        if let Some(time) = place(time) {
                            engine.split_before(time, &links);
                        }
                        engine.params.set_base(index, value);
                    }
                    BlockEvent::Note(note) => {
                        let time = place(note.time);
                        crate::events::record_note_state(
                            &sources.notes,
                            &note,
                            position + time.unwrap_or(0) as u64,
                        );
                        engine.queue_notes(std::iter::once(note), time, &links);
                    }
                }
            }
            engine.run_remaining(frames, &links);
            engine.apply_bypass(frames);
            engine.silence_non_finite(frames);
        });
        // Tasks run right away offline (a plugin runs them on its worker), and their
        // results reach the DSP before the next block.
        while let Some(task) = self.tasks.pop() {
            if let Some(result) = D::run_task(task, self.sample_rate) {
                drop(engine.dsp.receive_data(result));
            }
        }
        mix_to_mono(&engine.buses.work, &mut self.mono[..frames]);
        self.output_tap.write(&self.mono[..frames]);
        for (buffer, work) in channels.iter_mut().zip(&engine.buses.work) {
            from_dsp(&work[..frames], &mut buffer[..frames]);
        }
        for (to, from) in self.aux_out.iter_mut().zip(&engine.buses.aux_out) {
            for (to, from) in to.iter_mut().zip(from) {
                from_dsp(&from[..frames], &mut to[..frames]);
            }
        }
        self.position += frames as u64;
        self.advance_transport(frames);
    }

    /// A playing transport moves on with the audio, as a host's does: the next block sees
    /// the song position (and the bar) after this one.
    fn advance_transport(&mut self, frames: usize) {
        let sample_rate = self.sample_rate;
        let Some(transport) = self
            .transport
            .as_mut()
            .filter(|transport| transport.playing)
        else {
            return;
        };
        let seconds = frames as f64 / sample_rate;
        if let Some(position) = transport.position_seconds.as_mut() {
            *position += seconds;
        }
        if let (Some(tempo), Some(beats)) = (transport.tempo, transport.position_beats.as_mut()) {
            *beats += seconds * tempo / 60.0;
            // Bar start follows the beat position in whole bars of the time signature.
            if let Some((numerator, denominator)) = transport.time_signature {
                let bar = numerator as f64 * 4.0 / denominator.max(1) as f64;
                if bar > 0.0 {
                    let bars = (*beats / bar).floor();
                    transport.bar_start_beats = Some(bars * bar);
                    transport.bar_number = Some(bars as i32);
                }
            }
        }
    }

    /// Renders `input` (one Vec per channel; for instruments, pass silence of the wanted
    /// length) with timed events, in blocks. A parameter event lands where it would in a
    /// host that sends the same blocks: at its sample when that is at least
    /// [`Dsp::MIN_SEGMENT`] after the last split, else at that split. With `record`, also
    /// returns a recording of every declared signal, analysed at 60 Hz of audio time.
    ///
    /// # Panics
    ///
    /// When a channel of `input` is shorter than the first, which sets the render's length.
    pub fn render(
        &mut self,
        input: &[Vec<f32>],
        events: &[TimedEvent],
        record: bool,
    ) -> (Vec<Vec<f32>>, Option<Recording>) {
        let total = input.first().map_or(0, Vec::len);
        let mut output: Vec<Vec<f32>> = (0..self.engine.buses.work.len())
            .map(|index| {
                input
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| vec![0.0; total])
            })
            .collect();
        let mut events: Vec<&TimedEvent> = events.iter().collect();
        events.sort_by_key(|event| event.sample());
        let mut analysis = record.then(|| {
            OfflineAnalysis::new(
                self.sources.clone(),
                crate::info::signal_specs(self.info.signals, &self.sources),
            )
        });
        let analysis_every = (self.sample_rate / 60.0).round().max(1.0) as u64;
        let mut next_analysis = analysis_every;
        let mut frames = Vec::new();
        // Starting values first, so a replay begins with the rendered settings.
        let mut params: Vec<RecordedParam> = self
            .info
            .params
            .iter()
            .zip(self.engine.params.values())
            .map(|(spec, value)| RecordedParam {
                t: 0.0,
                key: spec.key.to_string(),
                value: *value as f64,
            })
            .collect();
        let mut batch = Vec::new();
        let mut block_events = Vec::new();
        let mut event_index = 0;
        let mut start = 0usize;
        let sample_rate = self.sample_rate;
        let ms = move |sample: u64| sample as f64 * 1000.0 / sample_rate;
        while start < total {
            // Blocks end at the block size or the next analysis tick.
            let mut end = (start + self.block_size).min(total);
            if analysis.is_some()
                && (next_analysis as usize) > start
                && (next_analysis as usize) < end
            {
                end = next_analysis as usize;
            }
            while let Some(event) = events.get(event_index) {
                if event.sample() as usize >= end {
                    break;
                }
                let time = (event.sample() as usize).saturating_sub(start) as u32;
                match event {
                    TimedEvent::Param { key, value, sample } => {
                        let index = self.info.params.iter().position(|spec| spec.key == key);
                        if let Some(index) = index {
                            block_events.push(BlockEvent::Param {
                                time,
                                index,
                                value: self.info.params[index].clamp(*value) as f32,
                            });
                        }
                        params.push(RecordedParam {
                            t: ms(*sample),
                            key: key.clone(),
                            value: *value,
                        });
                    }
                    TimedEvent::Note { event, .. } => {
                        block_events.push(BlockEvent::Note(Event { time, ..*event }));
                    }
                }
                event_index += 1;
            }
            let mut block: Vec<Vec<f32>> = output
                .iter()
                .map(|channel| channel[start..end].to_vec())
                .collect();
            self.run_block(&mut block, block_events.drain(..));
            for (channel, rendered) in output.iter_mut().zip(&block) {
                channel[start..end].copy_from_slice(rendered);
            }
            start = end;
            if let Some(analysis) = analysis.as_mut()
                && start as u64 >= next_analysis
            {
                let ready = analysis.tick();
                if !ready.is_empty() {
                    encode_batch(&ready, &mut batch);
                    frames.push(RecordedFrame {
                        t: ms(start as u64),
                        b: base64::engine::general_purpose::STANDARD.encode(&batch),
                    });
                }
                next_analysis += analysis_every;
            }
        }
        let recording = analysis.map(|analysis| Recording {
            format: "nova-recording",
            version: 1,
            plugin: self.info.id.to_string(),
            sample_rate: self.sample_rate,
            signals: analysis
                .specs()
                .iter()
                .map(|spec| RecordedSignal {
                    key: spec.key.clone(),
                    id: spec.id,
                    kind: spec.kind,
                    size: spec.size,
                })
                .collect(),
            frames,
            params,
            duration_ms: ms(total as u64),
        });
        (output, recording)
    }
}

mod messages;
mod recording;
pub use recording::{RecordedFrame, RecordedParam, RecordedSignal, Recording};

#[cfg(test)]
mod host_rules;
#[cfg(test)]
mod param_hooks;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::info::{PluginKind, SignalDecl, SignalKind, UiInfo};
    use crate::{Block, DspContext};
    use nova_params::{ParamKind, ParamSpec};

    static PARAMS: &[ParamSpec] = &[ParamSpec {
        name: "Gain",
        ..ParamSpec::new("gain", ParamKind::Float, 0.0, 2.0, 1.0)
    }];
    static SIGNALS: &[SignalDecl] = &[
        SignalDecl {
            key: "output.peak",
            kind: SignalKind::Peak,
            source: "output",
            size: 1,
        },
        SignalDecl {
            key: "input.peak",
            kind: SignalKind::Peak,
            source: "input",
            size: 1,
        },
    ];
    pub(crate) static INFO: PluginInfo = PluginInfo {
        id: "com.test.offline",
        name: "Offline",
        vendor: "Test",
        version: "0.0.0",
        kind: PluginKind::Effect,
        state_version: 1,
        params: PARAMS,
        param_order: &[],
        signals: SIGNALS,
        buses: &[],
        presets: &[],
        remote_pages: &[],
        note_names: &[],
        preset_descriptors: &[],
        midi_input: false,
        midi_output: false,
        voices: 0,
        mpe: false,
        midi_channels: 1,
        midi_learn: false,
        midi_map: &[],
        keyswitches: &[],
        io_configs: &[crate::IoConfig::STEREO],
        bus_configs: &[],
        main_port_names: ("", ""),
        groups: &[],
        ui: UiInfo {
            option: crate::UiOption::Dom,
            size: (400, 300),
            min_size: (400, 300),
            max_size: (400, 300),
            resizable: false,
            keep_aspect_ratio: false,
            keyboard: crate::UiKeyboard::Host,
            allowed_origins: &[],
            image_origins: &[],
            background: None,
            keep_alive: false,
        },
        non_portable: false,
    };

    /// An instrument: no main input, notes in, stereo out.
    pub(crate) static INSTRUMENT_INFO: PluginInfo = PluginInfo {
        kind: PluginKind::Instrument,
        midi_input: true,
        io_configs: &[crate::IoConfig {
            input: None,
            output: &crate::ChannelLayout::STEREO,
        }],
        ..INFO
    };

    /// The same plugin with 10 ms smoothing on the gain.
    static SMOOTH_PARAMS: &[ParamSpec] = &[ParamSpec {
        smoothing_ms: 10.0,
        ..PARAMS[0]
    }];
    static SMOOTH_INFO: PluginInfo = PluginInfo {
        params: SMOOTH_PARAMS,
        ..INFO
    };

    /// Applies the gain through `Block::fill_smoothed` (`FILL`) or `Block::smoothed`.
    struct Smoothed<const FILL: bool> {
        ramp: Vec<f32>,
    }
    impl<const FILL: bool> Dsp for Smoothed<FILL> {
        type Sample = f32;

        fn new(context: &DspContext, _: &[f32]) -> Self {
            Smoothed {
                ramp: vec![0.0; context.max_block],
            }
        }
        fn process(&mut self, block: &mut Block<'_>) {
            let frames = block.len();
            if FILL {
                block.fill_smoothed(0, &mut self.ramp[..frames]);
            } else {
                for gain in &mut self.ramp[..frames] {
                    *gain = block.smoothed(0);
                }
            }
            let ramp = &self.ramp;
            block.for_each_channel(|_, samples| {
                for (sample, gain) in samples.iter_mut().zip(ramp) {
                    *sample *= gain;
                }
            });
        }
    }

    fn smoothed_gain<const FILL: bool>() -> Vec<f32> {
        let mut runner = OfflineRunner::<Smoothed<FILL>>::new(&SMOOTH_INFO, 48_000.0, 64, 1);
        runner.set_param("gain", 2.0);
        let mut out = Vec::new();
        for _ in 0..80 {
            let mut block = vec![vec![1.0; 64]];
            runner.process_block(&mut block, &[]);
            out.extend_from_slice(&block[0]);
        }
        out
    }

    #[test]
    fn smoothed_parameters_ramp_over_smoothing_ms_and_carry_across_blocks() {
        let per_sample = smoothed_gain::<false>();
        // Starts at the old value and moves toward 2 without a jump, across block
        // boundaries too (a step at each block start would be a click).
        assert!((per_sample[0] - 1.0).abs() < 0.01, "{}", per_sample[0]);
        assert!(
            per_sample
                .windows(2)
                .all(|pair| pair[1] >= pair[0] && pair[1] - pair[0] < 0.01)
        );
        // A 10 ms time constant: ~63% of the way after 480 samples, ~99.4% after 5×,
        // within 0.1% after 7× (and then it snaps to the target).
        assert!((per_sample[480] - 1.63).abs() < 0.05, "{}", per_sample[480]);
        assert!(
            (per_sample[2_400] - 1.994).abs() < 0.002,
            "{}",
            per_sample[2_400]
        );
        assert!((per_sample[3_360] - 2.0).abs() < 1e-3);
        assert_eq!(*per_sample.last().unwrap(), 2.0);
        // fill_smoothed gives the same values as calling smoothed once per sample.
        let filled = smoothed_gain::<true>();
        for (a, b) in per_sample.iter().zip(&filled) {
            assert!((a - b).abs() < 1e-6, "{a} vs {b}");
        }
    }

    /// Writes channel 1 into channel 0 and remembers where the transport was.
    struct Probe {
        beats: Vec<f64>,
    }
    impl Dsp for Probe {
        type Sample = f32;

        fn new(_: &DspContext, _: &[f32]) -> Self {
            Probe {
                beats: Vec::with_capacity(16),
            }
        }
        fn process(&mut self, block: &mut Block<'_>) {
            if let Some(beats) = block
                .transport()
                .and_then(|transport| transport.position_beats)
                && self.beats.len() < self.beats.capacity()
            {
                self.beats.push(beats);
            }
            if let Some((left, right)) = block.stereo_mut() {
                left.copy_from_slice(right);
            }
        }
    }

    #[test]
    fn behaves_like_the_plugin_for_mono_input_transport_and_sysex() {
        let mut runner = OfflineRunner::<Probe>::new(&INFO, 48_000.0, 480, 2);
        // One input channel reaches both channels of a stereo effect, as in the plugin.
        let mut mono = vec![vec![0.5; 480]];
        runner.process_block(&mut mono, &[]);
        assert!(
            mono[0].iter().all(|sample| *sample == 0.5),
            "channel 1 got the mono input"
        );
        // A playing transport moves on: 480 samples at 120 BPM is 0.02 beats.
        runner.set_transport(Some(Transport {
            playing: true,
            tempo: Some(120.0),
            position_beats: Some(4.0),
            time_signature: Some((4, 4)),
            ..Transport::default()
        }));
        for _ in 0..3 {
            runner.process_block(&mut vec![vec![0.0; 480]; 2], &[]);
        }
        let beats = &runner.dsp().beats;
        assert_eq!(beats.len(), 3);
        assert!((beats[1] - beats[0] - 0.02).abs() < 1e-9, "{beats:?}");
        // SysEx past the plugin's limits is refused, as the plugin drops it.
        assert!(runner.queue_sysex(0, &[0xf0, 0x01, 0xf7]));
        assert!(!runner.queue_sysex(0, &vec![0_u8; crate::plugin_dsp::SYSEX_POOL_BYTES]));
    }

    struct Scale;
    impl Dsp for Scale {
        type Sample = f32;

        fn new(_: &DspContext, _: &[f32]) -> Self {
            Scale
        }
        fn process(&mut self, block: &mut Block<'_>) {
            let gain = block.param(0);
            block.for_each_channel(|_, samples| samples.iter_mut().for_each(|s| *s *= gain));
        }
    }

    #[test]
    fn renders_with_timed_params_and_records_signals() {
        let mut runner = OfflineRunner::<Scale>::new(&INFO, 48_000.0, 256, 2);
        let input = vec![vec![0.5; 48_000]; 2];
        let events = [TimedEvent::Param {
            sample: 24_000,
            key: "gain".into(),
            value: 2.0,
        }];
        let (output, recording) = runner.render(&input, &events, true);
        assert_eq!(output[0][23_999], 0.5);
        assert_eq!(
            output[0][24_000], 1.0,
            "param applies exactly at its sample"
        );
        let recording = recording.unwrap();
        assert_eq!(recording.format, "nova-recording");
        assert_eq!(recording.signals.len(), 2);
        // One frame per 800 samples (60 Hz at 48 kHz), first one at 800.
        assert!(
            (recording.frames.len() as i64 - 60).abs() <= 1,
            "{}",
            recording.frames.len()
        );
        assert!((recording.duration_ms - 1000.0).abs() < 1e-6);
        // Starting values for every param, then the timed change.
        assert_eq!(recording.params.len(), 2);
        assert_eq!(recording.params[0].t, 0.0);
        let first = nova_signal::decode_batch(
            &base64::engine::general_purpose::STANDARD
                .decode(&recording.frames[0].b)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(first.len(), 2);
    }

    /// Asks for a task each block and keeps the latest result.
    struct Tasker {
        result: Option<crate::Data>,
    }
    impl Dsp for Tasker {
        type Sample = f32;

        fn new(_: &DspContext, _: &[f32]) -> Self {
            Self { result: None }
        }
        fn process(&mut self, block: &mut Block<'_>) {
            let value = self
                .result
                .as_ref()
                .and_then(|data| data.get::<f32>())
                .copied()
                .unwrap_or(0.0);
            block.for_each_channel(|_, samples| samples.fill(value));
            block.spawn_task(crate::Message::new(7, &[0.25]));
        }
        fn run_task(task: crate::Message, sample_rate: f64) -> Option<crate::Data> {
            (task.tag == 7)
                .then(|| crate::Data::new(task.values[0] * 2.0 + (sample_rate as f32 - 48_000.0)))
        }
        fn receive_data(&mut self, data: crate::Data) -> Option<crate::Data> {
            self.result.replace(data)
        }
    }

    #[test]
    fn tasks_run_and_their_results_reach_the_dsp() {
        let mut runner = OfflineRunner::<Tasker>::new(&INFO, 48_000.0, 64, 1);
        let mut block = vec![vec![0.0; 64]];
        runner.process_block(&mut block, &[]);
        assert_eq!(block[0][0], 0.0, "no result yet");
        runner.process_block(&mut block, &[]);
        assert_eq!(block[0][0], 0.5, "the task's result arrived");
    }
}
