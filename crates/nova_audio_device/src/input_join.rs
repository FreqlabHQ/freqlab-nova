//! A FIFO between an input that arrives in packets and the blocks the callback takes, with
//! drift correction for two devices on separate clocks.
//!
//! Two devices opened at the same nominal rate still run apart by their crystals' error
//! (tens to a few hundred ppm), so a plain FIFO between them slowly empties or overflows.
//! [`InputJoin`] reads the FIFO at a ratio that a PI controller steers to hold the input's
//! lead over the output at a target. The lead is the FIFO's fill plus what the input
//! device has captured since its last packet (from the packet's timestamp): without that
//! second part the measurement is a sawtooth of a packet's size, aliased by the block size
//! into a slow wander no filter removes. The ratio is applied with 4-point Hermite
//! interpolation, which is plenty for a ratio within a fraction of a percent of 1.
//!
//! With correction off (input and output on one clock) the ratio stays 1 and samples pass
//! through untouched. Either way a FIFO that runs dry or overflows restarts from the
//! target and counts a glitch.
//!
//! Runs on the audio thread: every buffer is allocated in [`InputJoin::new`].

/// The largest correction either way: far beyond any real crystal (100 ppm is typical),
/// small enough that a confused controller is not heard as a pitch change.
const MAX_CORRECTION: f64 = 0.002;

/// The controller's natural frequency, in radians a second (critically damped): it settles
/// in about ten seconds and averages out scheduling jitter.
const LOOP_FREQUENCY: f64 = 0.3;

/// How long the measured lead is averaged over, in seconds.
const LEAD_SMOOTHING: f64 = 0.5;

/// Frames kept before the read position, and needed after it, for interpolation.
const HISTORY: usize = 1;
const LOOKAHEAD: usize = 2;

pub(crate) struct InputJoin {
    channels: Vec<Vec<f32>>,
    /// Frames in each channel buffer, from index 0. Those before the read position (less
    /// [`HISTORY`]) are done with, and stay until [`push`](Self::push) needs their room.
    len: usize,
    /// The read position in `channels`, at least [`HISTORY`] once primed.
    position: f64,
    primed: bool,
    /// The lead held, in input frames: one packet, one block and a block of margin for the
    /// two devices' events to wander.
    target: usize,
    correct: bool,
    rate: f64,
    smoothed_lead: f64,
    integral: f64,
    ratio: f64,
    glitches: u64,
}

impl InputJoin {
    /// A join for `channels` channels at `rate`, for an input delivering packets of up to
    /// `packet` frames and blocks of up to `block`. `correct` turns drift correction on.
    pub(crate) fn new(
        channels: usize,
        rate: u32,
        packet: usize,
        block: usize,
        correct: bool,
    ) -> Self {
        let target = packet + 2 * block.max(32);
        let capacity = 8 * target + HISTORY + LOOKAHEAD;
        Self {
            channels: vec![vec![0.0; capacity]; channels],
            len: 0,
            position: HISTORY as f64,
            primed: false,
            target,
            correct,
            rate: f64::from(rate.max(1)),
            smoothed_lead: target as f64,
            integral: 0.0,
            ratio: 1.0,
            glitches: 0,
        }
    }

    /// The input's average delay through the join, in frames.
    #[cfg_attr(not(windows), allow(dead_code, reason = "WASAPI's alone so far"))]
    pub(crate) fn latency(&self) -> u32 {
        self.target as u32
    }

    /// Whether the join corrects drift (input and output on separate clocks).
    #[cfg_attr(not(windows), allow(dead_code, reason = "WASAPI's alone so far"))]
    pub(crate) fn corrects(&self) -> bool {
        self.correct
    }

    /// Frames buffered past the read position.
    pub(crate) fn fill(&self) -> f64 {
        (self.len as f64 - self.position).max(0.0)
    }

    /// Times the FIFO ran dry or overflowed.
    pub(crate) fn glitches(&self) -> u64 {
        self.glitches
    }

    fn capacity(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    /// Appends `frames` frames, which `write` puts in each channel's slice (by channel
    /// index). Frames that don't fit restart the FIFO, a glitch.
    pub(crate) fn push(&mut self, frames: usize, mut write: impl FnMut(usize, &mut [f32])) {
        if self.channels.is_empty() {
            return;
        }
        if frames > self.capacity() - self.len {
            self.reclaim();
        }
        if frames > self.capacity() - self.len {
            self.glitches += 1;
            self.restart();
        }
        let frames = frames.min(self.capacity() - self.len);
        for (index, channel) in self.channels.iter_mut().enumerate() {
            write(index, &mut channel[self.len..self.len + frames]);
        }
        self.len += frames;
    }

    /// Fills `frames` frames of each of `output`'s channels from the FIFO. `pending` is
    /// what the input device has captured since its last packet, in frames (0 when
    /// unknown). Silence until the FIFO first holds the target, and after it runs dry (a
    /// glitch) until it does again.
    pub(crate) fn pull(&mut self, output: &mut [Vec<f32>], frames: usize, pending: f64) {
        if !self.primed && !self.prime() {
            silence(output, frames);
            return;
        }
        if self.correct {
            self.steer(frames, pending);
        }
        let needed = self.position + self.ratio * frames as f64 + LOOKAHEAD as f64;
        if needed > self.len as f64 {
            self.glitches += 1;
            self.primed = false;
            // What was read is gone for good: priming counts from what is left.
            self.reclaim();
            silence(output, frames);
            return;
        }
        let start = self.position;
        for (source, target) in self.channels.iter().zip(output.iter_mut()) {
            let mut position = start;
            for sample in &mut target[..frames] {
                *sample = interpolate(source, position);
                position += self.ratio;
            }
        }
        for target in output.iter_mut().skip(self.channels.len()) {
            target[..frames].fill(0.0);
        }
        self.position = start + self.ratio * frames as f64;
    }

    /// Starts reading once the FIFO holds the target, the target's length before its end:
    /// anything older is skipped.
    fn prime(&mut self) -> bool {
        let needed = self.target + HISTORY + LOOKAHEAD;
        if self.len < needed {
            return false;
        }
        self.position = (self.len - needed + HISTORY) as f64;
        self.smoothed_lead = self.target as f64;
        self.primed = true;
        true
    }

    /// One controller step before a block of `frames`.
    fn steer(&mut self, frames: usize, pending: f64) {
        let lead = self.fill() - LOOKAHEAD as f64 + pending;
        let smoothing = (frames as f64 / self.rate / LEAD_SMOOTHING).min(1.0);
        self.smoothed_lead += (lead - self.smoothed_lead) * smoothing;
        let error = self.smoothed_lead - self.target as f64;
        // The lead integrates the ratio's error, so with the integral advanced per frame
        // the loop is e'' + rate·kp·e' + rate²·ki·e = 0: critically damped at
        // LOOP_FREQUENCY with these gains.
        let ki = (LOOP_FREQUENCY / self.rate).powi(2);
        let kp = 2.0 * LOOP_FREQUENCY / self.rate;
        self.integral =
            (self.integral + ki * frames as f64 * error).clamp(-MAX_CORRECTION, MAX_CORRECTION);
        self.ratio = 1.0 + (kp * error + self.integral).clamp(-MAX_CORRECTION, MAX_CORRECTION);
    }

    /// Moves what is still to be read to the front of the buffers, making room at their
    /// end. Once per several blocks: only when a packet finds no room.
    fn reclaim(&mut self) {
        let read = (self.position as usize)
            .saturating_sub(HISTORY)
            .min(self.len);
        if read == 0 {
            return;
        }
        for channel in &mut self.channels {
            channel.copy_within(read..self.len, 0);
        }
        self.len -= read;
        self.position -= read as f64;
    }

    fn restart(&mut self) {
        self.len = 0;
        self.position = HISTORY as f64;
        self.primed = false;
    }
}

fn silence(output: &mut [Vec<f32>], frames: usize) {
    for channel in output {
        channel[..frames].fill(0.0);
    }
}

/// 4-point, 3rd-order Hermite at `position`; exact at whole positions.
fn interpolate(source: &[f32], position: f64) -> f32 {
    let index = position as usize;
    let t = (position - index as f64) as f32;
    let x1 = source[index];
    if t == 0.0 {
        return x1;
    }
    let x0 = source[index - 1];
    let x2 = source[index + 1];
    let x3 = source[index + 2];
    let c1 = 0.5 * (x2 - x0);
    let c2 = x0 - 2.5 * x1 + 2.0 * x2 - 0.5 * x3;
    let c3 = 0.5 * (x3 - x0) + 1.5 * (x1 - x2);
    ((c3 * t + c2) * t + c1) * t + x1
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    struct Run {
        join: InputJoin,
        /// The ratio averaged over the last quarter of the run.
        ratio: f64,
        last_block: Vec<f32>,
    }

    /// An input clocked `ppm` apart from the output, delivering `packet` frames at a time
    /// (a 1 kHz sine), read in blocks of `block` frames for `seconds`.
    fn run(ppm: f64, packet: usize, block: usize, seconds: f64, correct: bool) -> Run {
        let mut join = InputJoin::new(1, RATE, packet, block, correct);
        let input_rate = f64::from(RATE) * (1.0 + ppm * 1e-6);
        let total = seconds * f64::from(RATE);
        let (mut produced, mut consumed) = (0usize, 0usize);
        let mut output = vec![vec![0.0f32; block]];
        let mut phase = 0.0f64;
        let (mut ratio_sum, mut ratio_blocks) = (0.0, 0u32);
        while (consumed as f64) < total {
            consumed += block;
            let captured = consumed as f64 / f64::from(RATE) * input_rate;
            while (produced + packet) as f64 <= captured {
                join.push(packet, |_, slice| {
                    for sample in slice {
                        *sample = (phase * std::f64::consts::TAU).sin() as f32;
                        phase += 1_000.0 / input_rate;
                    }
                });
                produced += packet;
            }
            join.pull(&mut output, block, captured - produced as f64);
            if consumed as f64 > 0.75 * total {
                ratio_sum += join.ratio;
                ratio_blocks += 1;
            }
        }
        Run {
            join,
            ratio: ratio_sum / f64::from(ratio_blocks),
            last_block: output.swap_remove(0),
        }
    }

    #[test]
    fn a_fast_or_slow_input_is_followed_without_glitches() {
        for ppm in [-300.0, -50.0, 80.0, 400.0] {
            let run = run(ppm, 480, 128, 90.0, true);
            let expected = 1.0 + ppm * 1e-6;
            assert!(
                (run.ratio - expected).abs() < 2e-6,
                "{ppm} ppm: ratio {} (expected {expected})",
                run.ratio
            );
            assert_eq!(run.join.glitches(), 0, "{ppm} ppm");
        }
    }

    #[test]
    fn the_ratio_holds_steady_once_locked() {
        // Packets of 441 against blocks of 64 alias badly without the pending frames.
        let mut ratios = Vec::new();
        for seconds in [60.0, 61.0, 62.0, 63.0] {
            ratios.push(run(120.0, 441, 64, seconds, true).join.ratio);
        }
        for ratio in ratios {
            assert!((ratio - 1.000_12).abs() < 3e-6, "ratio {ratio}");
        }
    }

    #[test]
    fn without_correction_the_fifo_drifts_away() {
        // 400 ppm for a minute is 1152 frames, more than the lead kept.
        let run_fast = run(400.0, 480, 128, 60.0, false);
        assert!(
            run_fast.join.fill() > 1_500.0,
            "fill {}",
            run_fast.join.fill()
        );
        assert!(run(-400.0, 480, 128, 60.0, false).join.glitches() > 0);
    }

    #[test]
    fn one_clock_passes_samples_through_unchanged() {
        let mut join = InputJoin::new(1, RATE, 16, 16, false);
        let mut next = 1.0f32;
        let mut output = vec![vec![0.0f32; 16]];
        let mut seen = Vec::new();
        // Many times the buffers' length, so read frames give up their room many times.
        for _ in 0..400 {
            join.push(16, |_, slice| {
                for sample in slice {
                    *sample = next;
                    next += 1.0;
                }
            });
            join.pull(&mut output, 16, 0.0);
            seen.extend_from_slice(&output[0]);
        }
        let started = seen.iter().position(|&s| s != 0.0).unwrap();
        let tail = &seen[started..];
        assert!(tail.windows(2).all(|w| w[1] == w[0] + 1.0), "{tail:?}");
        assert_eq!(join.glitches(), 0);
    }

    #[test]
    fn after_running_dry_only_new_frames_are_read() {
        let mut join = InputJoin::new(1, RATE, 16, 16, false);
        let mut next = 1.0f32;
        let mut output = vec![vec![0.0f32; 16]];
        let mut seen = Vec::new();
        let mut step = |join: &mut InputJoin, packets: usize, seen: &mut Vec<f32>| {
            for _ in 0..packets {
                join.push(16, |_, slice| {
                    for sample in slice {
                        *sample = next;
                        next += 1.0;
                    }
                });
            }
            join.pull(&mut output, 16, 0.0);
            seen.extend(output[0].iter().copied().filter(|&sample| sample != 0.0));
        };
        for _ in 0..20 {
            step(&mut join, 1, &mut seen);
        }
        // The input stops: the FIFO runs dry, once.
        for _ in 0..20 {
            step(&mut join, 0, &mut seen);
        }
        assert_eq!(join.glitches(), 1);
        let before = seen.len();
        assert!(before > 0);
        for _ in 0..20 {
            step(&mut join, 1, &mut seen);
        }
        assert!(seen.len() > before, "reading again once refilled");
        assert!(seen.windows(2).all(|w| w[1] > w[0]), "a frame came twice");
    }

    #[test]
    fn an_overflow_restarts_and_counts() {
        let mut join = InputJoin::new(2, RATE, 16, 16, false);
        let capacity = join.capacity();
        join.push(capacity, |_, slice| slice.fill(1.0));
        assert_eq!(join.glitches(), 0);
        join.push(1, |_, slice| slice.fill(1.0));
        assert_eq!(join.glitches(), 1);
        assert_eq!(join.fill(), 0.0);
    }

    #[test]
    fn hermite_is_exact_on_lines_and_at_samples() {
        let line = [0.0f32, 1.0, 2.0, 3.0, 4.0];
        assert_eq!(interpolate(&line, 2.0), 2.0);
        assert!((interpolate(&line, 1.25) - 1.25).abs() < 1e-6);
        assert!((interpolate(&line, 2.5) - 2.5).abs() < 1e-6);
    }

    #[test]
    fn the_corrected_signal_stays_clean() {
        // A 1 kHz sine through a 300 ppm correction: no step between samples is larger
        // than the sine's own steepest.
        let run = run(300.0, 480, 128, 20.0, true);
        let max_step = (std::f64::consts::TAU * 1_000.0 / f64::from(RATE)) as f32 * 1.01;
        assert!(
            run.last_block
                .windows(2)
                .all(|w| (w[1] - w[0]).abs() <= max_step)
        );
        assert!(run.last_block.iter().any(|s| s.abs() > 0.5));
    }
}
