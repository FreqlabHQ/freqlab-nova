//! The web build: a plugin's DSP compiled to WebAssembly, run in a browser AudioWorklet
//! by `@freqlab/nova-core`'s web engine (`nova web` builds the page).
//!
//! [`WebRunner`] is the [`OfflineRunner`] driven one render quantum at a time, plus live
//! signal analysis in the same binary batch format the native editor receives.
//! `export_plugin!` exports it on `wasm32` as a C ABI (`nova_web_*`); the functions take
//! the handle `nova_web_create` returns. The ABI is internal to Nova: the worklet and this
//! module change together.
//!
//! Everything here runs on the browser's audio thread. Unlike a plugin's, it may allocate
//! (WebAssembly memory has no system allocator behind it to stall on), but it still
//! avoids allocating per block where that's easy.

use nova_signal::{OfflineAnalysis, encode_batch};

use crate::events::Event;
use crate::info::PluginInfo;
use crate::offline::OfflineRunner;
use crate::plugin_dsp::{Dsp, Message};

/// Version of the `nova_web_*` ABI, checked by the worklet.
pub const ABI_VERSION: u32 = 4;
/// The largest block the worklet asks for. Web Audio renders 128 frames at a time, though
/// some browsers allow other sizes; the worklet (`WORKLET_MAX_BLOCK` in
/// packages/nova-core/src/web-worklet.ts) splits longer render quanta to fit.
pub const MAX_BLOCK: usize = 1024;
/// Most note events queued between blocks.
const MAX_PENDING_NOTES: usize = 512;
/// Most bytes of undelivered events kept.
const MAX_EVENT_BYTES: usize = 64 * 1024;

/// One plugin instance in the web build: the DSP behind the AudioWorklet (or WAM)
/// processor, with the buffers the worklet reads and writes through WebAssembly memory.
/// `export_plugin!` exports the functions that drive it; plugin code doesn't use it
/// directly.
pub struct WebRunner<D: Dsp> {
    info: &'static PluginInfo,
    runner: OfflineRunner<D>,
    io: Vec<Vec<f32>>,
    pending: Vec<Event>,
    analysis: OfflineAnalysis,
    analysis_every: u64,
    since_analysis: u64,
    batch: Vec<u8>,
    batch_ready: bool,
    /// Read-only parameter values and editor messages from the last blocks, encoded for
    /// the worklet (see [`WebRunner::events`]).
    events: Vec<u8>,
    /// The plugin data's JSON, written by the worklet (see [`WebRunner::data_buffer`]).
    data_input: Vec<u8>,
    /// A binary message's payload, written by the worklet (see [`WebRunner::bytes_buffer`]).
    bytes_input: Vec<u8>,
}

impl<D: Dsp> std::fmt::Debug for WebRunner<D> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebRunner")
            .field("runner", &self.runner)
            .finish_non_exhaustive()
    }
}

impl<D: Dsp> WebRunner<D> {
    /// A runner with `channels` channels (1..=64) and every parameter at its default.
    pub fn new(info: &'static PluginInfo, sample_rate: f64, channels: usize) -> Self {
        let channels = channels.clamp(1, 64);
        let mut runner = OfflineRunner::<D>::with_plugin_format(
            info,
            sample_rate,
            MAX_BLOCK,
            channels,
            crate::PluginFormat::Web,
        );
        // A browser plays in real time.
        runner.set_offline(false);
        // As at a plugin's activation: prepare_data runs once, with no data yet.
        runner.set_data(&crate::DataMap::new());
        let sources = runner.signal_sources().clone();
        let analysis = OfflineAnalysis::new(
            sources.clone(),
            crate::info::signal_specs(info.signals, &sources),
        );
        Self {
            info,
            runner,
            io: vec![vec![0.0; MAX_BLOCK]; channels],
            pending: Vec::with_capacity(MAX_PENDING_NOTES),
            analysis,
            analysis_every: (sample_rate / 60.0).round().max(1.0) as u64,
            since_analysis: 0,
            batch: Vec::with_capacity(16 * 1024),
            batch_ready: false,
            events: Vec::with_capacity(4096),
            data_input: Vec::new(),
            bytes_input: Vec::new(),
        }
    }

    /// Room for a binary message of `len` bytes: the worklet writes it here, then calls
    /// [`send_bytes`](Self::send_bytes). `None` for more than
    /// [`MAX_PAYLOAD_BYTES`](crate::MAX_PAYLOAD_BYTES): the worklet writes `len` bytes at
    /// whatever it is given, so it is given nothing rather than a shorter buffer.
    pub fn bytes_buffer(&mut self, len: usize) -> Option<&mut [u8]> {
        if len > crate::MAX_PAYLOAD_BYTES {
            return None;
        }
        self.bytes_input.resize(len, 0);
        Some(&mut self.bytes_input)
    }

    /// Delivers the binary message in [`bytes_buffer`](Self::bytes_buffer) to
    /// `Dsp::message_bytes` now. `id` 0 is a plain message; any other is a request, whose
    /// answer comes back in [`events`](Self::events) under that `id`.
    pub fn send_bytes(&mut self, tag: u32, id: u32) -> bool {
        let data = std::mem::take(&mut self.bytes_input);
        let delivered = self.runner.deliver_bytes(tag, id, &data);
        self.bytes_input = data;
        self.collect_bytes();
        delivered
    }

    fn collect_bytes(&mut self) {
        for (tag, id, bytes) in self.runner.take_editor_payloads() {
            if self.events.len() + bytes.len() > MAX_EVENT_BYTES {
                continue;
            }
            self.events.push(2);
            push_u32(&mut self.events, tag);
            push_u32(&mut self.events, id);
            push_u32(&mut self.events, bytes.len() as u32);
            self.events.extend_from_slice(&bytes);
        }
    }

    /// Room for `len` bytes of plugin data JSON: the worklet writes it here, then calls
    /// [`set_data_json`](Self::set_data_json).
    pub fn data_buffer(&mut self, len: usize) -> &mut [u8] {
        self.data_input.resize(len, 0);
        &mut self.data_input
    }

    /// The plugin data (a JSON object) in [`data_buffer`](Self::data_buffer) replaces the
    /// current data: `Dsp::prepare_data` runs, here on the audio thread, and its result
    /// reaches `Dsp::receive_data` before the next block. False (and nothing changes) if
    /// it isn't a JSON object.
    pub fn set_data_json(&mut self) -> bool {
        match serde_json::from_slice::<crate::DataMap>(&self.data_input) {
            Ok(data) => {
                self.runner.set_data(&data);
                true
            }
            Err(_) => false,
        }
    }

    /// Channel `index`'s buffer: the worklet writes the input there and reads the output.
    pub fn channel(&mut self, index: usize) -> Option<&mut [f32]> {
        self.io.get_mut(index).map(Vec::as_mut_slice)
    }

    /// How many channels the runner was made with.
    pub fn channel_count(&self) -> usize {
        self.io.len()
    }

    /// Runs `frames` (at most [`MAX_BLOCK`]) through the DSP in place.
    pub fn process(&mut self, frames: usize) {
        let frames = frames.min(MAX_BLOCK);
        if frames == 0 {
            return;
        }
        // The runner takes the block length from the buffers it's given.
        for channel in &mut self.io {
            channel.truncate(frames);
        }
        self.runner.process_block(&mut self.io, &self.pending);
        for channel in &mut self.io {
            channel.resize(MAX_BLOCK, 0.0);
        }
        self.pending.clear();
        self.collect_events();
        self.since_analysis += frames as u64;
        if self.since_analysis >= self.analysis_every {
            // Carry the remainder so the rate averages 60 Hz with 128-frame blocks.
            self.since_analysis -= self.analysis_every;
            let frames = self.analysis.tick();
            if !frames.is_empty() {
                encode_batch(&frames, &mut self.batch);
                self.batch_ready = true;
            }
        }
    }

    fn collect_events(&mut self) {
        // The worklet drains this every block; the cap only matters if it stops.
        if self.events.len() > MAX_EVENT_BYTES {
            drop(self.runner.take_editor_messages());
            drop(self.runner.take_editor_payloads());
            return;
        }
        for (index, value) in self.runner.param_outputs() {
            self.events.push(0);
            push_u32(&mut self.events, self.info.params[index].id);
            push_f32(&mut self.events, value as f32);
        }
        for message in self.runner.take_editor_messages() {
            self.events.push(1);
            push_u32(&mut self.events, message.tag);
            for value in message.values {
                push_f32(&mut self.events, value);
            }
        }
        self.collect_bytes();
    }

    /// Sets a parameter by ID (the FNV-1a hash of its key, as the editor knows it).
    pub fn set_param(&mut self, id: u32, plain: f64) -> bool {
        let Some(index) = self.info.params.iter().position(|spec| spec.id == id) else {
            return false;
        };
        self.runner.set_param_index(index, plain)
    }

    /// One MIDI 1.0 channel message, played at the start of the next block.
    pub fn send_midi(&mut self, status: u8, data1: u8, data2: u8) {
        let event = crate::events::from_midi(&nova_plugin_api::MidiEvent {
            time: 0,
            port_index: 0,
            data: [status, data1, data2],
        });
        if let Some(event) = event
            && self.pending.len() < MAX_PENDING_NOTES
        {
            self.pending.push(event);
        }
    }

    /// Delivers a message to `Dsp::message` now, as the editor's `client.sendMessage` would.
    pub fn send_message(&mut self, tag: u32, values: &[f32]) {
        self.runner.send_message(Message::new(tag, values));
    }

    /// The signal batch from the last analysis, once: `None` until a new one is ready.
    pub fn take_batch(&mut self) -> Option<&[u8]> {
        std::mem::take(&mut self.batch_ready).then_some(self.batch.as_slice())
    }

    /// The length of the batch [`WebRunner::take_batch`] last returned.
    pub fn batch_len(&self) -> usize {
        self.batch.len()
    }

    /// Read-only parameter values and editor messages since the last call, as records:
    /// `0, id: u32, value: f32`, `1, tag: u32, values: [f32; 8]` or `2, tag: u32, id: u32,
    /// len: u32, bytes` (a binary message; `id` is the request it answers, or 0),
    /// little-endian.
    /// Cleared by [`WebRunner::clear_events`].
    pub fn events(&self) -> &[u8] {
        &self.events
    }

    /// Empties [`events`](Self::events) once the worklet has read them.
    pub fn clear_events(&mut self) {
        self.events.clear();
    }
}

/// The runners the worklet holds, by handle. The C ABI looks handles up here instead of
/// trusting a pointer: a stale, zero or repeated handle does nothing rather than touching
/// freed memory. A handle is the slot (index + 1, so 0 is never one) in the low 16 bits
/// and the slot's generation in the next 15: a reused slot gets a new generation, so an
/// old handle to it stays dead.
pub struct Handles<T> {
    slots: Vec<(u16, Option<Box<T>>)>,
}

impl<T> std::fmt::Debug for Handles<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handles")
            .field("slots", &self.slots.len())
            .finish_non_exhaustive()
    }
}

impl<T> Default for Handles<T> {
    fn default() -> Self {
        Self { slots: Vec::new() }
    }
}

/// Generations wrap within 15 bits, keeping handles positive as JavaScript numbers.
const GENERATION_MASK: u16 = 0x7fff;

impl<T> Handles<T> {
    /// A handle for `value`, or 0 when 65 535 are already live.
    pub fn insert(&mut self, value: T) -> u32 {
        let index = match self.slots.iter().position(|(_, slot)| slot.is_none()) {
            Some(index) => index,
            None if self.slots.len() < usize::from(u16::MAX) => {
                self.slots.push((0, None));
                self.slots.len() - 1
            }
            None => return 0,
        };
        let (generation, slot) = &mut self.slots[index];
        *slot = Some(Box::new(value));
        (u32::from(*generation) << 16) | (index as u32 + 1)
    }

    fn slot(&mut self, handle: u32) -> Option<&mut (u16, Option<Box<T>>)> {
        let index = ((handle & 0xffff) as usize).checked_sub(1)?;
        let entry = self.slots.get_mut(index)?;
        (u32::from(entry.0) == handle >> 16).then_some(entry)
    }

    /// The value behind `handle`; `None` for a stale or unknown handle.
    pub fn get_mut(&mut self, handle: u32) -> Option<&mut T> {
        self.slot(handle)?.1.as_deref_mut()
    }

    /// Takes the value out; the handle (and any copy of it) is stale from then on.
    pub fn remove(&mut self, handle: u32) -> Option<Box<T>> {
        let (generation, slot) = self.slot(handle)?;
        let value = slot.take()?;
        *generation = generation.wrapping_add(1) & GENERATION_MASK;
        Some(value)
    }
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_f32(out: &mut Vec<u8>, value: f32) {
    out.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Gain;
    impl Dsp for Gain {
        type Sample = f32;

        fn new(_: &crate::DspContext, _: &[f32]) -> Self {
            Gain
        }
        fn process(&mut self, block: &mut crate::Block<'_>) {
            let gain = block.param(0);
            block.for_each_channel(|_, samples| samples.iter_mut().for_each(|s| *s *= gain));
            if block
                .events()
                .iter()
                .any(|note| matches!(note.kind, crate::EventKind::NoteOn { .. }))
            {
                block.send_to_editor(Message::new(9, &[1.0]));
            }
        }
    }

    #[test]
    fn handles_refuse_zero_stale_and_repeated_ids() {
        let mut handles = Handles::default();
        let a = handles.insert(1_u32);
        let b = handles.insert(2_u32);
        assert_eq!((a, b), (1, 2));
        assert!(handles.get_mut(0).is_none());
        assert!(handles.get_mut(99).is_none());
        assert_eq!(handles.remove(a).as_deref(), Some(&1));
        assert!(handles.remove(a).is_none(), "destroying twice does nothing");
        assert!(handles.get_mut(a).is_none(), "a destroyed handle is stale");
        assert_eq!(handles.get_mut(b).copied(), Some(2));
        let c = handles.insert(3);
        assert_eq!(c & 0xffff, a & 0xffff, "freed slots are reused");
        assert_ne!(c, a, "with a new generation");
        assert!(handles.get_mut(a).is_none(), "so the old handle stays dead");
        assert!(handles.remove(a).is_none());
        assert_eq!(handles.get_mut(c).copied(), Some(3));
    }

    #[test]
    fn the_bypass_parameter_fades_to_the_input_as_in_a_plugin() {
        use nova_params::{ParamKind, ParamSpec};
        let params: &'static [ParamSpec] = Box::leak(Box::new([
            crate::offline::tests::INFO.params[0],
            ParamSpec {
                bypass: true,
                ..ParamSpec::new("bypass", ParamKind::Bool, 0.0, 1.0, 0.0)
            },
        ]));
        let info: &'static PluginInfo = Box::leak(Box::new(PluginInfo {
            params,
            ..crate::offline::tests::INFO
        }));
        let mut runner = WebRunner::<Gain>::new(info, 48_000.0, 1);
        runner.set_param(params[0].id, 0.5);
        runner.set_param(params[1].id, 1.0);
        let block = |runner: &mut WebRunner<Gain>| {
            runner.channel(0).unwrap()[..128].fill(1.0);
            runner.process(128);
            runner.channel(0).unwrap()[127]
        };
        // 10 ms at 48 kHz is 480 samples: part of the way after one block, the input
        // alone after four.
        let first = block(&mut runner);
        assert!(first > 0.5 && first < 1.0, "{first}");
        for _ in 0..3 {
            block(&mut runner);
        }
        assert_eq!(block(&mut runner), 1.0);
    }

    #[test]
    fn processes_in_place_and_streams_signals_and_events() {
        let mut runner = WebRunner::<Gain>::new(&crate::offline::tests::INFO, 48_000.0, 2);
        assert_eq!(runner.channel_count(), 2);
        let gain = crate::offline::tests::INFO.params[0].id;
        assert!(runner.set_param(gain, 0.5));
        assert!(!runner.set_param(0xdead_beef, 0.5));
        let mut batches = 0;
        for _ in 0..400 {
            runner.channel(0).unwrap()[..128].fill(1.0);
            runner.channel(1).unwrap()[..128].fill(-1.0);
            runner.process(128);
            assert!(
                runner.channel(0).unwrap()[..128]
                    .iter()
                    .all(|s| (*s - 0.5).abs() < 1e-6)
            );
            if runner.take_batch().is_some() {
                batches += 1;
                assert!(runner.batch_len() > 0);
            }
        }
        // 400 × 128 frames ≈ 1.07 s at 48 kHz: about 64 analyses at 60 Hz.
        assert!((60..=66).contains(&batches), "{batches} batches");
        runner.send_midi(0x90, 60, 100);
        runner.process(128);
        let events = runner.events();
        assert_eq!(events[0], 1);
        assert_eq!(u32::from_le_bytes(events[1..5].try_into().unwrap()), 9);
        runner.clear_events();
        assert!(runner.events().is_empty());
    }
}

#[cfg(test)]
mod data_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Outputs the "level" from its plugin data (0 before any), as prepared by
    /// prepare_data, which also counts the calls.
    struct Leveled {
        level: Option<crate::Data>,
    }
    static PREPARES: AtomicUsize = AtomicUsize::new(0);
    impl Dsp for Leveled {
        type Sample = f32;

        fn new(_: &crate::DspContext, _: &[f32]) -> Self {
            Self { level: None }
        }
        fn process(&mut self, block: &mut crate::Block<'_>) {
            let level = self
                .level
                .as_ref()
                .and_then(|data| data.get::<f32>())
                .copied()
                .unwrap_or(0.0);
            block.for_each_channel(|_, samples| samples.fill(level));
        }
        fn prepare_data(data: &crate::DataMap, sample_rate: Option<f64>) -> Option<crate::Data> {
            PREPARES.fetch_add(1, Ordering::Relaxed);
            assert_eq!(sample_rate, Some(48_000.0));
            let level = data.get("level").and_then(|value| value.as_f64())?;
            Some(crate::Data::new(level as f32))
        }
        fn receive_data(&mut self, data: crate::Data) -> Option<crate::Data> {
            self.level.replace(data)
        }
    }

    #[test]
    fn plugin_data_reaches_prepare_data_in_the_browser() {
        let mut runner = WebRunner::<Leveled>::new(&crate::offline::tests::INFO, 48_000.0, 1);
        assert_eq!(
            PREPARES.load(Ordering::Relaxed),
            1,
            "prepared once at creation, as at activation"
        );
        let json = br#"{"level": 0.5}"#;
        runner.data_buffer(json.len()).copy_from_slice(json);
        assert!(runner.set_data_json());
        runner.process(128);
        assert_eq!(runner.channel(0).unwrap()[0], 0.5);
        // Not an object: refused, the old data stays.
        let bad = b"[1, 2]";
        runner.data_buffer(bad.len()).copy_from_slice(bad);
        assert!(!runner.set_data_json());
        runner.process(128);
        assert_eq!(runner.channel(0).unwrap()[0], 0.5);
    }
}

#[cfg(test)]
mod bytes_tests {
    use super::*;

    /// Answers requests with the payload's length; sends its own bytes every block.
    struct Talker {
        plugin_format: crate::PluginFormat,
    }
    impl Dsp for Talker {
        type Sample = f32;

        fn new(context: &crate::DspContext, _: &[f32]) -> Self {
            Self {
                plugin_format: context.plugin_format,
            }
        }
        fn process(&mut self, block: &mut crate::Block<'_>) {
            block.send_bytes_to_editor(5, &[self.plugin_format as u8]);
        }
        fn message_bytes(&mut self, _: u32, data: &[u8], reply: &mut crate::Reply<'_>) {
            reply.write(&(data.len() as u32).to_le_bytes());
        }
    }

    fn records(events: &[u8]) -> Vec<(u8, u32, u32, Vec<u8>)> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < events.len() {
            let kind = events[at];
            let word = |offset: usize| {
                u32::from_le_bytes(events[at + offset..at + offset + 4].try_into().unwrap())
            };
            match kind {
                2 => {
                    let len = word(9) as usize;
                    out.push((2, word(1), word(5), events[at + 13..at + 13 + len].to_vec()));
                    at += 13 + len;
                }
                0 => at += 9,
                _ => at += 37,
            }
        }
        out
    }

    #[test]
    fn requests_are_answered_through_the_events_and_the_dsp_knows_it_runs_on_the_web() {
        let mut runner = WebRunner::<Talker>::new(&crate::offline::tests::INFO, 48_000.0, 2);
        runner.bytes_buffer(300).unwrap().fill(1);
        assert!(runner.send_bytes(9, 41));
        // A plain message: no answer.
        runner.bytes_buffer(3).unwrap().fill(1);
        assert!(runner.send_bytes(9, 0));
        runner.process(128);
        let records = records(runner.events());
        assert_eq!(
            records,
            [
                (2, 9, 41, 300_u32.to_le_bytes().to_vec()),
                (2, 5, 0, vec![crate::PluginFormat::Web as u8]),
            ]
        );
    }

    #[test]
    fn a_message_over_the_limit_gets_no_buffer_and_the_largest_one_gets_all_of_it() {
        let mut runner = WebRunner::<Talker>::new(&crate::offline::tests::INFO, 48_000.0, 2);
        let largest = runner.bytes_buffer(crate::MAX_PAYLOAD_BYTES).unwrap();
        assert_eq!(largest.len(), crate::MAX_PAYLOAD_BYTES);
        assert!(runner.send_bytes(9, 7));
        assert!(runner.bytes_buffer(crate::MAX_PAYLOAD_BYTES + 1).is_none());
        assert!(runner.bytes_buffer(usize::MAX).is_none());
        runner.process(128);
        let answered: Vec<_> = records(runner.events())
            .into_iter()
            .filter(|record| record.2 == 7)
            .collect();
        assert_eq!(
            answered,
            [(
                2,
                9,
                7,
                (crate::MAX_PAYLOAD_BYTES as u32).to_le_bytes().to_vec()
            )]
        );
    }

    #[test]
    fn the_offline_runner_answers_requests_and_collects_the_dsps_bytes() {
        let mut runner = crate::offline::OfflineRunner::<Talker>::new(
            &crate::offline::tests::INFO,
            48_000.0,
            64,
            2,
        );
        assert_eq!(
            runner.request(1, &[0; 10]),
            Some(10_u32.to_le_bytes().to_vec())
        );
        assert_eq!(
            runner.request(1, &vec![0; crate::MAX_PAYLOAD_BYTES + 1]),
            None
        );
        assert!(runner.send_bytes(1, &[1]));
        let mut block = vec![vec![0.0; 64]; 2];
        runner.process_block(&mut block, &[]);
        assert_eq!(
            runner.take_editor_bytes(),
            [(5, vec![crate::PluginFormat::Offline as u8])]
        );
    }
}
