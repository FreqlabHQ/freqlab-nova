//! The backend's bypass, for a plug-in without a bypass parameter of its own: the master
//! bypass crossfades the main outputs to the main input, delayed by the latency the
//! plug-in reports so bypassing doesn't move the track in time, and fades every other
//! output to silence. A main output past the inputs' count takes the last input channel,
//! so a mono-to-stereo plug-in passes its input on both sides.
//!
//! Real-time safe: the buffers are allocated up front, and a latency change builds the new
//! delay line on the main thread ([`DryDelay::new`]) for [`Bypass::replace_delay`].

const FADE_MS: f64 = 10.0;

pub(crate) struct Bypass {
    /// How much of the main outputs is the dry signal: 0 (processed) to 1 (bypassed).
    mix: f32,
    /// How far `mix` moves per sample.
    step: f32,
    /// Per main output channel: this block's dry signal.
    dry: Vec<Vec<f32>>,
    delay: DryDelay,
}

impl Bypass {
    /// A bypass for `outputs` main output channels and blocks of up to `max_frames`,
    /// starting `bypassed` (without a fade).
    pub(crate) fn new(
        outputs: usize,
        max_frames: usize,
        sample_rate: f64,
        latency: usize,
        bypassed: bool,
    ) -> Self {
        Self {
            mix: if bypassed { 1.0 } else { 0.0 },
            step: 1.0 / (FADE_MS * 0.001 * sample_rate).max(1.0) as f32,
            dry: vec![vec![0.0; max_frames]; outputs],
            delay: DryDelay::new(outputs, latency),
        }
    }

    /// Swaps in a delay line built for a new latency, and gives the old one back to be
    /// freed outside the processing lock.
    pub(crate) fn replace_delay(&mut self, delay: DryDelay) -> DryDelay {
        std::mem::replace(&mut self.delay, delay)
    }

    /// Whether the plug-in need not run this block: bypassed, and the fade is over.
    pub(crate) fn skips_processor(&self, bypassed: bool) -> bool {
        bypassed && self.mix >= 1.0
    }

    /// Takes the block's main input (`inputs[channel][..frames]`) as the dry signal and
    /// applies the bypass to the outputs the block wrote: per port, per channel, the main
    /// port first. Once the fade has finished on the processed side and no latency has to
    /// be kept in time, it costs nothing.
    ///
    /// # Safety
    ///
    /// Every pointer in `outputs` is a channel of at least `frames` samples that nothing
    /// else references during the call.
    pub(crate) unsafe fn apply(
        &mut self,
        bypassed: bool,
        inputs: &[Vec<f32>],
        outputs: &[Vec<*mut f32>],
        frames: usize,
    ) {
        let target = if bypassed { 1.0 } else { 0.0 };
        let settled = !bypassed && self.mix == 0.0;
        if settled && self.delay.len() == 0 {
            return;
        }
        for (channel, dry) in self.dry.iter_mut().enumerate() {
            match inputs.get(channel).or_else(|| inputs.last()) {
                Some(source) => dry[..frames].copy_from_slice(&source[..frames]),
                None => dry[..frames].fill(0.0),
            }
        }
        self.delay.process(&mut self.dry, frames);
        if settled {
            return;
        }
        let (start, step) = (self.mix, self.step);
        for (port, channels) in outputs.iter().enumerate() {
            for (channel, &pointer) in channels.iter().enumerate() {
                // SAFETY: guaranteed by the caller.
                let output = unsafe { std::slice::from_raw_parts_mut(pointer, frames) };
                let dry = (port == 0)
                    .then(|| self.dry.get(channel))
                    .flatten()
                    .map(|dry| &dry[..frames]);
                let mut mix = start;
                for (index, sample) in output.iter_mut().enumerate() {
                    mix = next_mix(mix, target, step);
                    // Other ports fade to silence. Fully bypassed, neither what the buffer
                    // held nor a NaN from the plug-in (NaN × 0 is NaN) gets through.
                    let dry = dry.map_or(0.0, |dry| dry[index]);
                    *sample = if mix >= 1.0 {
                        dry
                    } else {
                        *sample * (1.0 - mix) + dry * mix
                    };
                }
            }
        }
        // Every channel walks the same ramp.
        self.mix = (0..frames).fold(start, |mix, _| next_mix(mix, target, step));
    }
}

/// `mix` one sample closer to `target`.
fn next_mix(mix: f32, target: f32, step: f32) -> f32 {
    if mix < target {
        (mix + step).min(target)
    } else {
        (mix - step).max(target)
    }
}

/// A delay of the plug-in's latency per channel, as rings the blocks swap through.
pub(crate) struct DryDelay {
    rings: Vec<Vec<f32>>,
    position: usize,
}

impl DryDelay {
    /// Allocates: built on the main thread, for [`Bypass::replace_delay`].
    pub(crate) fn new(channels: usize, latency: usize) -> Self {
        Self {
            rings: vec![vec![0.0; latency]; channels],
            position: 0,
        }
    }

    fn len(&self) -> usize {
        self.rings.first().map_or(0, Vec::len)
    }

    /// Replaces `buffers[..][..frames]` with the same signal delayed by the latency.
    fn process(&mut self, buffers: &mut [Vec<f32>], frames: usize) {
        let len = self.len();
        if len == 0 {
            return;
        }
        for (ring, buffer) in self.rings.iter_mut().zip(buffers.iter_mut()) {
            // Contiguous spans, at most two per lap of the ring.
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

#[cfg(test)]
mod tests {
    use super::*;

    const FRAMES: usize = 8;

    /// One block through `bypass`: the processed main outputs hold `wet`, the other
    /// output `aux`; returns them after the bypass.
    fn block(
        bypass: &mut Bypass,
        bypassed: bool,
        inputs: &[Vec<f32>],
        wet: f32,
        main_channels: usize,
    ) -> (Vec<Vec<f32>>, Vec<f32>) {
        let mut main = vec![vec![wet; FRAMES]; main_channels];
        let mut aux = vec![0.5; FRAMES];
        let outputs = vec![
            main.iter_mut()
                .map(|channel| channel.as_mut_ptr())
                .collect(),
            vec![aux.as_mut_ptr()],
        ];
        // SAFETY: each pointer is a channel of `FRAMES` samples of its own.
        unsafe { bypass.apply(bypassed, inputs, &outputs, FRAMES) };
        (main, aux)
    }

    fn ramp(start: f32) -> Vec<f32> {
        (0..FRAMES).map(|index| start + index as f32).collect()
    }

    #[test]
    fn bypassed_the_main_input_passes_delayed_by_the_latency() {
        let mut bypass = Bypass::new(1, FRAMES, 48_000.0, 3, true);
        let (first, aux) = block(&mut bypass, true, &[ramp(1.0)], 9.0, 1);
        assert_eq!(first[0], [0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(aux, [0.0; FRAMES], "other outputs are silent");
        let (second, _) = block(&mut bypass, true, &[ramp(9.0)], 9.0, 1);
        assert_eq!(second[0], [6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0]);
    }

    #[test]
    fn a_main_output_past_the_inputs_takes_the_last_input_channel() {
        let mut bypass = Bypass::new(2, FRAMES, 48_000.0, 0, true);
        let (main, _) = block(&mut bypass, true, &[vec![0.25; FRAMES]], 9.0, 2);
        assert_eq!(main, [vec![0.25; FRAMES], vec![0.25; FRAMES]]);
        let mut instrument = Bypass::new(2, FRAMES, 48_000.0, 0, true);
        let (main, _) = block(&mut instrument, true, &[], 9.0, 2);
        assert_eq!(
            main,
            [vec![0.0; FRAMES], vec![0.0; FRAMES]],
            "no input: silence"
        );
    }

    #[test]
    fn engaging_and_releasing_the_bypass_crossfade() {
        // A fade of 8 samples: 0.8 kHz × 10 ms.
        let mut bypass = Bypass::new(1, FRAMES, 800.0, 0, false);
        assert!(
            !bypass.skips_processor(true),
            "the plug-in runs during the fade"
        );
        let (main, aux) = block(&mut bypass, true, &[vec![1.0; FRAMES]], 0.0, 1);
        let expected: Vec<f32> = (1..=FRAMES).map(|step| step as f32 / 8.0).collect();
        assert_eq!(main[0], expected, "from the processed output to the input");
        let faded: Vec<f32> = expected.iter().map(|mix| 0.5 * (1.0 - mix)).collect();
        assert_eq!(aux, faded, "other outputs fade out along the same ramp");
        assert!(bypass.skips_processor(true));

        let (main, _) = block(&mut bypass, false, &[vec![1.0; FRAMES]], 0.0, 1);
        let back: Vec<f32> = (1..=FRAMES).map(|step| 1.0 - step as f32 / 8.0).collect();
        assert_eq!(main[0], back, "and back");
        let (main, aux) = block(&mut bypass, false, &[vec![1.0; FRAMES]], 0.0, 1);
        assert_eq!(
            (main[0].clone(), aux),
            (vec![0.0; FRAMES], vec![0.5; FRAMES])
        );
    }

    #[test]
    fn the_delay_runs_while_processing_so_an_engaged_bypass_is_in_time() {
        let mut bypass = Bypass::new(1, FRAMES, 48_000.0, 2, false);
        let (main, _) = block(&mut bypass, false, &[ramp(1.0)], 9.0, 1);
        assert_eq!(main[0], [9.0; FRAMES], "processed output untouched");
        bypass.mix = 1.0;
        let (main, _) = block(&mut bypass, true, &[ramp(9.0)], 9.0, 1);
        assert_eq!(main[0], [7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0]);
    }

    #[test]
    fn a_new_latency_takes_a_delay_line_built_elsewhere() {
        let mut bypass = Bypass::new(1, FRAMES, 48_000.0, 0, true);
        let old = bypass.replace_delay(DryDelay::new(1, 1));
        assert_eq!(old.len(), 0);
        let (main, _) = block(&mut bypass, true, &[ramp(1.0)], 9.0, 1);
        assert_eq!(main[0], [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
    }
}
