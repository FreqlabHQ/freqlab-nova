//! Tails the host estimates: a default for a plugin that can't report one (LV2 has no way
//! to), and output-silence detection that ends such a tail early.
//!
//! The same arithmetic on every platform: a block counts as silent when no output sample
//! reaches [`SILENT_LEVEL`], with no platform or plugin code involved.

use crate::instance::Tail;

/// How long a plugin that can't report its tail is taken to sound after its input stops.
pub const DEFAULT_TAIL_SECONDS: f64 = 2.0;

/// Output below this level (about -120 dBFS) counts as silent.
pub const SILENT_LEVEL: f32 = 1.0e-6;

/// How long an estimated tail's output must stay silent, once the input is quiet, for the
/// tail to end before the estimate runs out.
pub const SILENCE_WINDOW_SECONDS: f64 = 0.5;

/// [`DEFAULT_TAIL_SECONDS`] at `sample_rate`.
pub fn default_tail(sample_rate: f64) -> Tail {
    Tail::Samples(seconds_to_frames(DEFAULT_TAIL_SECONDS, sample_rate))
}

fn seconds_to_frames(seconds: f64, sample_rate: f64) -> u32 {
    let frames = (seconds * sample_rate).round();
    if frames.is_finite() && frames > 0.0 {
        frames.min(f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

/// Whether every sample of every buffer is below [`SILENT_LEVEL`]. Real-time safe.
pub fn is_silent<'a>(buffers: impl IntoIterator<Item = &'a [f32]>) -> bool {
    buffers
        .into_iter()
        .all(|buffer| buffer.iter().all(|sample| sample.abs() < SILENT_LEVEL))
}

/// Follows a plugin's tail block by block on the audio thread: whether it still sounds
/// after its input stopped. A reported tail runs its length; an estimated one (or none
/// reported) also ends once the output has stayed silent for [`SILENCE_WINDOW_SECONDS`].
/// Real-time safe: no allocation, no locks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TailWatch {
    /// The tail in frames; `None` for an infinite one.
    tail: Option<u64>,
    /// Silence may end it early.
    estimate: bool,
    window: u64,
    /// Frames since the input went quiet.
    quiet_input: u64,
    /// Silent output frames in a row since then.
    silent_output: u64,
}

impl TailWatch {
    /// A watch for `tail` at `sample_rate`; `estimate` when the host made the tail up
    /// ([`HostedPlugin::tail_is_estimate`](crate::HostedPlugin::tail_is_estimate)). A
    /// plugin that reports no tail gets [`default_tail`], as an estimate.
    pub fn new(tail: Option<Tail>, estimate: bool, sample_rate: f64) -> Self {
        let (tail, estimate) = match tail {
            Some(tail) => (tail, estimate),
            None => (default_tail(sample_rate), true),
        };
        Self {
            tail: match tail {
                Tail::None => Some(0),
                Tail::Samples(frames) => Some(u64::from(frames)),
                Tail::Infinite => None,
            },
            estimate,
            window: u64::from(seconds_to_frames(SILENCE_WINDOW_SECONDS, sample_rate)),
            quiet_input: 0,
            silent_output: 0,
        }
    }

    /// Takes a block of `frames`: whether its input was quiet (no sound, no events) and
    /// its output silent ([`is_silent`]).
    pub fn observe(&mut self, frames: usize, input_quiet: bool, output_silent: bool) {
        let frames = frames as u64;
        if !input_quiet {
            self.quiet_input = 0;
            self.silent_output = 0;
            return;
        }
        self.quiet_input = self.quiet_input.saturating_add(frames);
        self.silent_output = if output_silent {
            self.silent_output.saturating_add(frames)
        } else {
            0
        };
    }

    /// Whether the plugin still sounds: its input isn't quiet, or its tail hasn't ended.
    pub fn ringing(&self) -> bool {
        if self.estimate && self.quiet_input > 0 && self.silent_output >= self.window {
            return false;
        }
        self.tail.is_none_or(|tail| self.quiet_input < tail.max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;

    #[test]
    fn the_default_tail_is_two_seconds_at_the_rate() {
        assert_eq!(default_tail(RATE), Tail::Samples(96_000));
        assert_eq!(default_tail(0.0), Tail::Samples(0));
        assert!(is_silent([&[0.0, 1.0e-7, -1.0e-7][..], &[][..]]));
        assert!(!is_silent([&[0.0, 0.001][..]]));
    }

    #[test]
    fn a_reported_tail_runs_its_length_whatever_the_output() {
        let mut watch = TailWatch::new(Some(Tail::Samples(1000)), false, RATE);
        watch.observe(512, false, false);
        assert!(watch.ringing(), "the input sounds");
        watch.observe(512, true, true);
        assert!(watch.ringing(), "512 of 1000");
        for _ in 0..100 {
            watch.observe(8, true, true);
        }
        assert!(!watch.ringing(), "1312 of 1000");
        watch.observe(64, false, true);
        assert!(watch.ringing(), "input again starts over");
        let mut none = TailWatch::new(Some(Tail::None), false, RATE);
        none.observe(1, true, false);
        assert!(!none.ringing());
        let mut infinite = TailWatch::new(Some(Tail::Infinite), true, RATE);
        infinite.observe(usize::MAX, true, false);
        assert!(infinite.ringing());
    }

    #[test]
    fn an_estimated_tail_ends_once_the_output_stays_silent() {
        let window = seconds_to_frames(SILENCE_WINDOW_SECONDS, RATE) as usize;
        let mut watch = TailWatch::new(None, false, RATE);
        watch.observe(window - 1, true, true);
        assert!(watch.ringing(), "not silent for the whole window yet");
        watch.observe(10, true, false);
        watch.observe(window - 1, true, true);
        assert!(watch.ringing(), "sound restarts the window (an echo)");
        watch.observe(1, true, true);
        assert!(!watch.ringing(), "silent for the window");
        let mut sounding = TailWatch::new(None, false, RATE);
        for _ in 0..200 {
            sounding.observe(1000, true, false);
        }
        assert!(!sounding.ringing(), "the estimate still ends it");
    }
}
