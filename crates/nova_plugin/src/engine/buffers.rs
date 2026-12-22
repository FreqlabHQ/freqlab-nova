//! Buffer helpers every driver of the engine shares: the finiteness test, conversion
//! between `f32` and the DSP's sample type, the mono mix for the signal taps, and the
//! dry-signal delay behind bypass.

use crate::sample::Sample;

/// Whether every sample of the block is finite. Vectorizes: `x - x` is 0 for finite values
/// and NaN for NaN and ±inf, and the sum stays 0 only if all of them were.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn all_finite<S: Sample>(channels: &[Vec<S>], frames: usize) -> bool {
    all_finite_as(channels, frames, |sample| sample)
}

/// As [`all_finite`], for a block that leaves as `T`: a value only the wider type can hold
/// becomes an infinity on the way out, so each sample is tested as converted.
#[expect(
    clippy::eq_op,
    reason = "`x - x` is the finiteness test: 0 for a finite x, NaN otherwise"
)]
pub(crate) fn all_finite_as<S: Sample, T: Sample>(
    channels: &[Vec<S>],
    frames: usize,
    convert: impl Fn(S) -> T,
) -> bool {
    channels.iter().all(|channel| {
        // Eight independent sums, so the loop isn't one long dependency chain.
        let mut lanes = [T::ZERO; 8];
        let samples = &channel[..frames];
        let mut chunks = samples.chunks_exact(8);
        for chunk in &mut chunks {
            for (lane, &sample) in lanes.iter_mut().zip(chunk) {
                let sample = convert(sample);
                *lane += sample - sample;
            }
        }
        for (lane, &sample) in lanes.iter_mut().zip(chunks.remainder()) {
            let sample = convert(sample);
            *lane += sample - sample;
        }
        lanes_finite(lanes)
    })
}

/// Whether eight lane sums of `x - x` are all 0 (no NaN among them). Added up rather than
/// compared one by one: NaN survives the sum, and there is no branch per lane.
#[inline(always)]
pub(crate) fn lanes_finite<S: Sample>(lanes: [S; 8]) -> bool {
    ((lanes[0] + lanes[4]) + (lanes[1] + lanes[5]))
        + ((lanes[2] + lanes[6]) + (lanes[3] + lanes[7]))
        == S::ZERO
}

/// `to = from` in the DSP's sample type.
pub(crate) fn to_dsp<S: Sample>(from: &[f32], to: &mut [S]) {
    for (to, from) in to.iter_mut().zip(from) {
        *to = S::from_f32(*from);
    }
}

/// `to = from` as `f32`.
pub(crate) fn from_dsp<S: Sample>(from: &[S], to: &mut [f32]) {
    for (to, from) in to.iter_mut().zip(from) {
        *to = from.to_f32();
    }
}

pub(crate) fn mix_to_mono<S: Sample>(channels: &[Vec<S>], out: &mut [f32]) {
    let scale = 1.0 / channels.len().max(1) as f32;
    out.fill(0.0);
    for channel in channels {
        for (sample, value) in out.iter_mut().zip(channel) {
            *sample += value.to_f32() * scale;
        }
    }
}

/// Delays the dry signal by the reported latency, so bypass doesn't shift timing.
pub(crate) struct DryDelay<S: Sample> {
    rings: Vec<Vec<S>>,
    position: usize,
}

impl<S: Sample> DryDelay<S> {
    pub(crate) fn new(channels: usize, latency: usize) -> Self {
        Self {
            rings: vec![vec![S::ZERO; latency]; channels],
            position: 0,
        }
    }

    /// Whether there is a latency to delay by (the line must then see every block).
    pub(crate) fn is_active(&self) -> bool {
        self.rings.first().is_some_and(|ring| !ring.is_empty())
    }

    pub(crate) fn clear(&mut self) {
        for ring in &mut self.rings {
            ring.fill(S::ZERO);
        }
    }

    /// Replaces `buffers[..][..frames]` with the same signal delayed by the latency.
    pub(crate) fn process(&mut self, buffers: &mut [Vec<S>], frames: usize) {
        let len = self.rings.first().map_or(0, Vec::len);
        if len == 0 {
            return;
        }
        for (ring, buffer) in self.rings.iter_mut().zip(buffers.iter_mut()) {
            // Swap in contiguous spans (at most two per ring lap) instead of a modulo per
            // sample.
            let mut position = self.position;
            let mut done = 0;
            while done < frames {
                let run = (len - position).min(frames - done);
                ring[position..position + run].swap_with_slice(&mut buffer[done..done + run]);
                done += run;
                position = (position + run) % len;
            }
        }
        self.position = (self.position + frames) % len;
    }
}
