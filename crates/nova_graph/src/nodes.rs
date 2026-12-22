//! Ready-made nodes.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::delay::DelayLine;
use crate::node::{Node, NodeLayout, ProcessContext};

/// Sets a [`Gain`] node's gain from any thread.
#[derive(Debug, Clone)]
pub struct GainHandle(Arc<AtomicU32>);

impl GainHandle {
    /// Linear gain; takes effect at the next block.
    pub fn set(&self, gain: f32) {
        self.0.store(gain.to_bits(), Ordering::Relaxed);
    }

    /// The current linear gain.
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

/// `channels` in, the same channels out, times a gain.
#[derive(Debug)]
pub struct Gain {
    channels: u32,
    gain: Arc<AtomicU32>,
}

impl Gain {
    /// A gain node over `channels` channels at linear gain `gain`.
    pub fn new(channels: u32, gain: f32) -> Self {
        Self {
            channels,
            gain: Arc::new(AtomicU32::new(gain.to_bits())),
        }
    }

    /// A handle that changes the gain while the node runs.
    pub fn handle(&self) -> GainHandle {
        GainHandle(self.gain.clone())
    }
}

impl Node for Gain {
    fn layout(&self) -> NodeLayout {
        NodeLayout::audio(self.channels, self.channels)
    }

    fn name(&self) -> &str {
        "gain"
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        let gain = f32::from_bits(self.gain.load(Ordering::Relaxed));
        for channel in 0..self.channels as usize {
            let (input, output) = context.io(channel, channel);
            for (y, x) in output.iter_mut().zip(input) {
                *y = x * gain;
            }
        }
    }
}

/// A pure delay of `samples` on every channel, reporting it as latency (as a lookahead
/// plugin would). Events pass through, delayed the same.
pub struct Delay {
    channels: u32,
    samples: u32,
    lines: Vec<DelayLine>,
    events: crate::EventBuffer,
}

impl fmt::Debug for Delay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Delay")
            .field("channels", &self.channels)
            .field("samples", &self.samples)
            .field("pending_events", &self.events.len())
            .finish_non_exhaustive()
    }
}

impl Delay {
    /// A delay of `samples` samples over `channels` channels. Its delay lines are
    /// allocated in [`Node::prepare`].
    pub fn new(channels: u32, samples: u32) -> Self {
        Self {
            channels,
            samples,
            lines: Vec::new(),
            events: crate::EventBuffer::default(),
        }
    }
}

impl Node for Delay {
    fn layout(&self) -> NodeLayout {
        NodeLayout::audio(self.channels, self.channels).with_events()
    }

    fn latency(&self) -> u32 {
        self.samples
    }

    fn name(&self) -> &str {
        "delay"
    }

    fn prepare(&mut self, _sample_rate: f64, _max_block: usize) {
        self.lines = (0..self.channels)
            .map(|_| DelayLine::new(self.samples))
            .collect();
        self.events.clear();
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        let frames = context.frames();
        if self.samples == 0 {
            for channel in 0..self.channels as usize {
                let (input, output) = context.io(channel, channel);
                output.copy_from_slice(input);
            }
        } else {
            for (channel, line) in self.lines.iter_mut().enumerate() {
                let (input, output) = context.io(channel, channel);
                line.copy_into(input, output);
            }
        }
        let (events_in, events_out) = context.events();
        for event in events_in {
            self.events
                .push_from(events_in, event, event.time.saturating_add(self.samples));
        }
        for event in self.events.iter() {
            if event.time as usize >= frames {
                break;
            }
            events_out.push_from(&self.events, event, event.time);
        }
        self.events.advance(frames as u32);
    }

    fn reset(&mut self) {
        for line in &mut self.lines {
            line.clear();
        }
        self.events.clear();
    }
}

/// A node made from a closure (which must not allocate or block).
pub struct FnNode<F> {
    layout: NodeLayout,
    latency: u32,
    process: F,
}

impl<F> fmt::Debug for FnNode<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FnNode")
            .field("layout", &self.layout)
            .field("latency", &self.latency)
            .finish_non_exhaustive()
    }
}

impl<F: FnMut(&mut ProcessContext<'_>) + Send + 'static> FnNode<F> {
    /// A node with `layout` that runs `process` for each block, reporting no latency.
    pub fn new(layout: NodeLayout, process: F) -> Self {
        Self {
            layout,
            latency: 0,
            process,
        }
    }

    /// Reports `samples` of latency.
    pub fn with_latency(mut self, samples: u32) -> Self {
        self.latency = samples;
        self
    }
}

impl<F: FnMut(&mut ProcessContext<'_>) + Send + 'static> Node for FnNode<F> {
    fn layout(&self) -> NodeLayout {
        self.layout
    }

    fn latency(&self) -> u32 {
        self.latency
    }

    fn name(&self) -> &str {
        "fn"
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        (self.process)(context)
    }
}

#[cfg(feature = "dsp")]
pub use dsp::Mono;

#[cfg(feature = "dsp")]
mod dsp {
    use super::*;
    use nova_dsp::chain::Processor;

    /// A `nova_dsp` mono processor (or chain of them) run on each of `channels` channels,
    /// one copy per channel.
    pub struct Mono<P> {
        processors: Vec<P>,
        latency: u32,
    }

    impl<P> fmt::Debug for Mono<P> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("Mono")
                .field("channels", &self.processors.len())
                .field("latency", &self.latency)
                .finish_non_exhaustive()
        }
    }

    impl<P: Processor + Clone + Send + 'static> Mono<P> {
        /// `channels` copies of `processor`, one per channel, reporting no latency.
        pub fn new(channels: u32, processor: P) -> Self {
            Self {
                processors: vec![processor; channels as usize],
                latency: 0,
            }
        }

        /// Reports `samples` of latency (a linear-phase filter's delay, say).
        pub fn with_latency(mut self, samples: u32) -> Self {
            self.latency = samples;
            self
        }
    }

    impl<P: Processor + Clone + Send + 'static> Node for Mono<P> {
        fn layout(&self) -> NodeLayout {
            let channels = self.processors.len() as u32;
            NodeLayout::audio(channels, channels)
        }

        fn latency(&self) -> u32 {
            self.latency
        }

        fn name(&self) -> &str {
            "mono"
        }

        fn process(&mut self, context: &mut ProcessContext<'_>) {
            for (channel, processor) in self.processors.iter_mut().enumerate() {
                let (input, output) = context.io(channel, channel);
                output.copy_from_slice(input);
                processor.process_block(output);
            }
        }

        fn reset(&mut self) {
            self.processors.iter_mut().for_each(Processor::reset);
        }
    }
}
