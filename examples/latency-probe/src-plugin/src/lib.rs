//! A delay of exactly `latency_frames` samples that reports the same latency. When the
//! parameter changes, the audio follows at once and Nova asks the host to restart so the
//! reported latency catches up (the behaviour the AU latency-restart host checks).
//!
//! Also a fixture for the runtime around the DSP: it reports the wrapper format it was
//! told it runs in, its main-thread side sends the DSP a message from every idle call, and
//! it asks the host to move and start its transport when `request_transport` turns on.

nova::include_generated!();

use nova::prelude::{Block, Dsp, DspContext, MainContext, MainThread, Message, message_tag};
use nova_generated::param_index as p;

const MAX_DELAY: usize = 4096;
/// The main-thread side's message to the DSP, once per idle call.
const IDLE: u32 = message_tag("idle");

/// The plugin.
#[derive(Debug)]
pub struct LatencyProbe {
    lines: Vec<Vec<f32>>,
    write: usize,
    delay: usize,
    plugin_format: nova::plugin::PluginFormat,
    idle_ticks: u32,
    cpu_load: f32,
    transport_requested: bool,
    restart_requested: bool,
    stops: u32,
    min_block: usize,
    track_red: f32,
}

/// Lives on the main thread for the instance's life: no locks, it only sends messages.
struct ProbeMain;

impl MainThread for ProbeMain {
    fn idle(&mut self, context: &mut MainContext<'_>) {
        // The bus set follows the `main_only` switch (1 "Main only", 0 "Main + Aux").
        let wanted = usize::from(context.param(p::MAIN_ONLY) >= 0.5);
        if wanted != context.bus_config() {
            context.request_bus_config(wanted);
        }
        // The processing load Nova measures around every process call, and the red of the
        // host's track colour (-1 without one).
        let red = context
            .track()
            .and_then(|track| track.color)
            .map_or(-1.0, |color| f32::from(color[0]));
        context.send_to_dsp(Message::new(IDLE, &[context.cpu_load() as f32, red]));
    }
}

impl Dsp for LatencyProbe {
    type Sample = f32;

    // Automation closer together than 8 samples doesn't split the block (tested).
    const MIN_SEGMENT: u32 = 8;
    // A fixture for the CLAP render flag: hosts are told it can't render offline.
    const HARD_REALTIME: bool = true;

    fn new(context: &DspContext, params: &[f32]) -> Self {
        Self {
            lines: vec![vec![0.0; MAX_DELAY + 1]; context.channels],
            write: 0,
            delay: params[p::LATENCY_FRAMES].round() as usize,
            plugin_format: context.plugin_format,
            idle_ticks: 0,
            cpu_load: 0.0,
            transport_requested: false,
            restart_requested: false,
            stops: 0,
            min_block: context.min_block,
            track_red: -1.0,
        }
    }

    fn main_thread() -> Option<Box<dyn MainThread>> {
        Some(Box::new(ProbeMain))
    }

    fn message(&mut self, message: Message) {
        if message.tag == IDLE {
            self.idle_ticks += 1;
            self.cpu_load = message.values[0];
            self.track_red = message.values[1];
        }
    }

    fn process(&mut self, block: &mut Block<'_>) {
        self.delay = (block.int(p::LATENCY_FRAMES).max(0) as usize).min(MAX_DELAY);
        let len = self.lines[0].len();
        let start = self.write;
        for (index, line) in self.lines.iter_mut().enumerate() {
            let Some(samples) = block.channel_mut(index) else {
                continue;
            };
            let mut write = start;
            for sample in samples.iter_mut() {
                line[write] = *sample;
                *sample = line[(write + len - self.delay) % len];
                write = (write + 1) % len;
            }
        }
        self.write = (start + block.len()) % len;
        if block.bool(p::TAG_CHANNELS) {
            block.for_each_channel(|index, samples| {
                let tag = (index + 1) as f32;
                samples.iter_mut().for_each(|sample| *sample += tag);
            });
        }
        if block.bool(p::REPORT_SEGMENTS) {
            block.set_output(p::SEGMENT, block.len() as f32);
            let format = match self.plugin_format {
                nova::plugin::PluginFormat::Clap => 0.0,
                nova::plugin::PluginFormat::Vst3 => 1.0,
                nova::plugin::PluginFormat::Au => 2.0,
                nova::plugin::PluginFormat::Aax => 3.0,
                nova::plugin::PluginFormat::Standalone => 4.0,
                nova::plugin::PluginFormat::Web => 5.0,
                _ => 6.0,
            };
            block.set_output(p::WRAPPER, format);
            block.set_output(p::IDLE_TICKS, self.idle_ticks as f32);
            block.set_output(p::CPU_LOAD, self.cpu_load);
            block.set_output(p::STOPS, self.stops as f32);
            block.set_output(p::MIN_BLOCK, self.min_block as f32);
            block.set_output(p::TRACK_RED, self.track_red);
        }
        block.set_output(p::OFFLINE, if block.is_offline() { 1.0 } else { 0.0 });
        // In the standalone (its smoke test reads it) or with the report switch on (the
        // nesting tests), never by default: validators compare outputs after `flush`,
        // which has no transport, with outputs after `process`.
        let report_tempo = self.plugin_format == nova::plugin::PluginFormat::Standalone
            || block.bool(p::REPORT_SEGMENTS);
        if report_tempo && let Some(tempo) = block.transport().and_then(|transport| transport.tempo)
        {
            block.set_output(p::HOST_TEMPO, tempo as f32);
        }
        // Switched on: ask the host to jump to beat 4 and play.
        let request = block.bool(p::REQUEST_TRANSPORT);
        if request && !self.transport_requested {
            block.request_transport(nova::plugin::TransportRequest::Jump(4.0));
            block.request_transport(nova::plugin::TransportRequest::Continue);
        }
        self.transport_requested = request;
        let restart = block.bool(p::REQUEST_RESTART);
        if restart && !self.restart_requested {
            block.request_restart();
        }
        self.restart_requested = restart;
        if block.bool(p::EMIT_NAN) {
            // In the state as well as the output, like a filter that blew up: it would
            // keep coming out of the delay line until something resets it.
            block.for_each_channel(|_, samples| samples.fill(f32::NAN));
            for line in &mut self.lines {
                line.fill(f32::NAN);
            }
        }
    }

    fn stop_processing(&mut self) {
        self.stops += 1;
    }

    fn latency(&self) -> u32 {
        self.delay as u32
    }

    fn reset(&mut self) {
        for line in &mut self.lines {
            line.fill(0.0);
        }
    }

    // state_loaded keeps its default (reset): a loaded state starts from a clear delay
    // line, so audio from before the load can't come out at the new delay.
}

nova::export_plugin!(LatencyProbe);
