//! What the active processor reports for the host-facing extensions to read.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::load::ProcessLoad;

pub(crate) struct Activation {
    /// Latency reported to the host: the active processor's.
    pub(crate) latency: AtomicU32,
    /// The active DSP's tail in samples (`u32::MAX` = infinite), for the tail extension.
    pub(crate) tail: AtomicU32,
    /// Voices the DSP allows right now (`Dsp::voice_count`), for voice-info.
    pub(crate) voice_count: AtomicU32,
    /// The active sample rate as f64 bits, 0 while inactive.
    pub(crate) sample_rate: AtomicU64,
    /// Processing load and overruns of the active processor, measured while read.
    pub(crate) load: ProcessLoad,
}

impl Activation {
    pub(crate) fn new(voices: u32) -> Self {
        Self {
            latency: AtomicU32::new(0),
            tail: AtomicU32::new(0),
            voice_count: AtomicU32::new(voices),
            sample_rate: AtomicU64::new(0),
            load: ProcessLoad::default(),
        }
    }

    /// The active sample rate, 0 while inactive.
    pub(crate) fn sample_rate(&self) -> f64 {
        f64::from_bits(self.sample_rate.load(Ordering::Acquire))
    }
}
