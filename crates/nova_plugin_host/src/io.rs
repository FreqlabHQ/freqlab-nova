//! Audio I/O shared by every hosted format's processor: the caller's buffers in either
//! precision, the processor's own scratch the plugin reads and writes, and splitting long
//! blocks with their events. Nothing here allocates after construction.

use nova_graph::{EventBuffer, Transport};

use crate::fault::FaultState;

/// The sample format a hosted plugin processes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Precision {
    /// 32-bit float buffers (every plugin supports these).
    #[default]
    F32,
    /// 64-bit float buffers, for plugins whose ports all support them.
    F64,
}

/// The caller's audio for one block.
pub(crate) enum Audio<'a> {
    F32 {
        inputs: &'a [Vec<f32>],
        outputs: &'a mut [Vec<f32>],
    },
    F64 {
        inputs: &'a [Vec<f64>],
        outputs: &'a mut [Vec<f64>],
    },
}

/// One block's work, in the caller's buffers.
pub(crate) struct Block<'a> {
    pub(crate) frames: usize,
    pub(crate) audio: Audio<'a>,
    pub(crate) events_in: &'a EventBuffer,
    pub(crate) events_out: &'a mut EventBuffer,
    pub(crate) transport: Option<&'a Transport>,
}

impl<'a> Block<'a> {
    /// A block over f32 buffers, `frames` capped at the shortest buffer so no copy can run
    /// past one.
    pub(crate) fn f32(
        frames: usize,
        inputs: &'a [Vec<f32>],
        outputs: &'a mut [Vec<f32>],
        events: (&'a EventBuffer, &'a mut EventBuffer),
        transport: Option<&'a Transport>,
    ) -> Self {
        let frames = shortest(frames, inputs, outputs);
        Self {
            frames,
            audio: Audio::F32 { inputs, outputs },
            events_in: events.0,
            events_out: events.1,
            transport,
        }
    }

    /// As [`f32`](Self::f32), over f64 buffers.
    pub(crate) fn f64(
        frames: usize,
        inputs: &'a [Vec<f64>],
        outputs: &'a mut [Vec<f64>],
        events: (&'a EventBuffer, &'a mut EventBuffer),
        transport: Option<&'a Transport>,
    ) -> Self {
        let frames = shortest(frames, inputs, outputs);
        Self {
            frames,
            audio: Audio::F64 { inputs, outputs },
            events_in: events.0,
            events_out: events.1,
            transport,
        }
    }

    pub(crate) fn from_context(context: &'a mut nova_graph::ProcessContext<'_>) -> Self {
        let parts = context.parts();
        Self {
            frames: parts.frames,
            audio: Audio::F32 {
                inputs: parts.inputs,
                outputs: parts.outputs,
            },
            events_in: parts.events_in,
            events_out: parts.events_out,
            transport: parts.transport,
        }
    }

    /// Silences `frames` output frames from `offset`.
    pub(crate) fn silence(&mut self, offset: usize, frames: usize) {
        fn clear<T: Copy + Default>(outputs: &mut [Vec<T>], offset: usize, frames: usize) {
            for output in outputs {
                let end = (offset + frames).min(output.len());
                if offset < end {
                    output[offset..end].fill(T::default());
                }
            }
        }
        match &mut self.audio {
            Audio::F32 { outputs, .. } => clear(outputs, offset, frames),
            Audio::F64 { outputs, .. } => clear(outputs, offset, frames),
        }
    }
}

fn shortest<I, O>(frames: usize, inputs: &[Vec<I>], outputs: &[Vec<O>]) -> usize {
    inputs
        .iter()
        .map(Vec::len)
        .chain(outputs.iter().map(Vec::len))
        .fold(frames, usize::min)
}

/// The processor's own buffers in the plugin's precision; the caller's audio is copied in
/// and out, so a plugin can never write into the caller's inputs.
pub(crate) enum Scratch {
    F32 {
        inputs: Vec<Vec<f32>>,
        outputs: Vec<Vec<f32>>,
    },
    F64 {
        inputs: Vec<Vec<f64>>,
        outputs: Vec<Vec<f64>>,
    },
}

/// Samples after each channel's `frames` holding [`CANARY_32`]/[`CANARY_64`]: a plugin
/// that writes past the end of its buffer overwrites them instead of the heap, and the
/// processor sees it.
pub(crate) const GUARD: usize = 16;
/// A NaN with a payload no arithmetic produces, compared by its bits.
const CANARY_32: u32 = 0x7fc0_9e57;
const CANARY_64: u64 = 0x7ff8_0000_9e57_c0de;

fn guarded<T: Copy + Default>(channels: usize, frames: usize, canary: T) -> Vec<Vec<T>> {
    (0..channels)
        .map(|_| {
            let mut channel = vec![T::default(); frames + GUARD];
            channel[frames..].fill(canary);
            channel
        })
        .collect()
}

impl Scratch {
    pub(crate) fn new(precision: Precision, inputs: usize, outputs: usize, frames: usize) -> Self {
        match precision {
            Precision::F32 => {
                let canary = f32::from_bits(CANARY_32);
                Self::F32 {
                    inputs: guarded(inputs, frames, canary),
                    outputs: guarded(outputs, frames, canary),
                }
            }
            Precision::F64 => {
                let canary = f64::from_bits(CANARY_64);
                Self::F64 {
                    inputs: guarded(inputs, frames, canary),
                    outputs: guarded(outputs, frames, canary),
                }
            }
        }
    }

    /// The first channel whose guard samples were overwritten (`(output, channel)`), with
    /// every guard restored for the next block.
    fn overrun(&mut self) -> Option<(bool, usize)> {
        fn check<T: Copy>(
            channels: &mut [Vec<T>],
            intact: impl Fn(T) -> bool,
            canary: T,
        ) -> Option<usize> {
            let mut first = None;
            for (index, channel) in channels.iter_mut().enumerate() {
                let start = channel.len() - GUARD;
                let guard = &mut channel[start..];
                // Every sample is compared, without stopping at the first difference, so
                // the check is a few vector compares rather than a branch per sample.
                if !guard.iter().fold(true, |ok, &sample| ok & intact(sample)) {
                    first = first.or(Some(index));
                    guard.fill(canary);
                }
            }
            first
        }
        match self {
            Self::F32 { inputs, outputs } => {
                let intact = |x: f32| x.to_bits() == CANARY_32;
                let canary = f32::from_bits(CANARY_32);
                let output = check(outputs, intact, canary).map(|channel| (true, channel));
                let input = check(inputs, intact, canary).map(|channel| (false, channel));
                output.or(input)
            }
            Self::F64 { inputs, outputs } => {
                let intact = |x: f64| x.to_bits() == CANARY_64;
                let canary = f64::from_bits(CANARY_64);
                let output = check(outputs, intact, canary).map(|channel| (true, channel));
                let input = check(inputs, intact, canary).map(|channel| (false, channel));
                output.or(input)
            }
        }
    }

    /// Silences the first `frames` output frames if any is NaN or infinite (one bad
    /// sample would poison every filter and delay line downstream). Returns whether it did.
    fn silence_non_finite(&mut self, frames: usize) -> bool {
        fn scrub<T: Copy + Default>(
            outputs: &mut [Vec<T>],
            frames: usize,
            finite: impl Fn(T) -> bool,
        ) -> bool {
            // Folded without an early exit, as above: one branch per channel, not per
            // sample.
            let bad = outputs
                .iter()
                .any(|channel| !channel[..frames].iter().fold(true, |ok, &x| ok & finite(x)));
            if bad {
                outputs
                    .iter_mut()
                    .for_each(|channel| channel[..frames].fill(T::default()));
            }
            bad
        }
        match self {
            Self::F32 { outputs, .. } => scrub(outputs, frames, f32::is_finite),
            Self::F64 { outputs, .. } => scrub(outputs, frames, f64::is_finite),
        }
    }

    /// The check every format's processor makes after each call into the plugin, before
    /// any of its output is used: a block holding NaN or infinite samples is silenced, and
    /// a write past the end of a buffer is recorded. False for such a write: the caller
    /// silences the block and stops calling the plugin, whose memory may be damaged.
    pub(crate) fn verify_output(&mut self, frames: usize, faults: &FaultState) -> bool {
        if let Some((output, channel)) = self.overrun() {
            faults.overrun(output, channel);
            return false;
        }
        if self.silence_non_finite(frames) {
            faults.non_finite_block();
        }
        true
    }

    /// Copies the caller's inputs in (missing channels silent) and clears the outputs.
    /// Returns whether the input was silent.
    pub(crate) fn load(&mut self, audio: &Audio<'_>, offset: usize, frames: usize) -> bool {
        fn copy<A: Copy + Into<f64>, B: Copy + Default>(
            to: &mut [Vec<B>],
            from: &[Vec<A>],
            offset: usize,
            frames: usize,
            convert: impl Fn(A) -> B,
        ) -> bool {
            let mut quiet = true;
            for (channel, scratch) in to.iter_mut().enumerate() {
                let scratch = &mut scratch[..frames];
                match from.get(channel) {
                    Some(input) if input.len() >= offset + frames => {
                        for (y, x) in scratch.iter_mut().zip(&input[offset..offset + frames]) {
                            quiet &= (*x).into() == 0.0;
                            *y = convert(*x);
                        }
                    }
                    _ => scratch.fill(B::default()),
                }
            }
            quiet
        }
        let quiet = match (&mut *self, audio) {
            (Self::F32 { inputs, .. }, Audio::F32 { inputs: from, .. }) => {
                copy(inputs, from, offset, frames, |x| x)
            }
            (Self::F32 { inputs, .. }, Audio::F64 { inputs: from, .. }) => {
                copy(inputs, from, offset, frames, |x| x as f32)
            }
            (Self::F64 { inputs, .. }, Audio::F32 { inputs: from, .. }) => {
                copy(inputs, from, offset, frames, f64::from)
            }
            (Self::F64 { inputs, .. }, Audio::F64 { inputs: from, .. }) => {
                copy(inputs, from, offset, frames, |x| x)
            }
        };
        match self {
            Self::F32 { outputs, .. } => outputs.iter_mut().for_each(|o| o[..frames].fill(0.0)),
            Self::F64 { outputs, .. } => outputs.iter_mut().for_each(|o| o[..frames].fill(0.0)),
        }
        quiet
    }

    /// Copies the outputs to the caller's buffers. Returns whether they were silent.
    pub(crate) fn store(&self, audio: &mut Audio<'_>, offset: usize, frames: usize) -> bool {
        fn copy<A: Copy + Into<f64>, B: Copy>(
            from: &[Vec<A>],
            to: &mut [Vec<B>],
            offset: usize,
            frames: usize,
            convert: impl Fn(A) -> B,
        ) -> bool {
            let mut quiet = true;
            for (channel, scratch) in from.iter().enumerate() {
                let scratch = &scratch[..frames];
                quiet &= scratch.iter().all(|x| (*x).into() == 0.0);
                if let Some(output) = to.get_mut(channel)
                    && output.len() >= offset + frames
                {
                    for (y, x) in output[offset..offset + frames].iter_mut().zip(scratch) {
                        *y = convert(*x);
                    }
                }
            }
            quiet
        }
        match (self, audio) {
            (Self::F32 { outputs, .. }, Audio::F32 { outputs: to, .. }) => {
                copy(outputs, to, offset, frames, |x| x)
            }
            (Self::F32 { outputs, .. }, Audio::F64 { outputs: to, .. }) => {
                copy(outputs, to, offset, frames, f64::from)
            }
            (Self::F64 { outputs, .. }, Audio::F32 { outputs: to, .. }) => {
                copy(outputs, to, offset, frames, |x| x as f32)
            }
            (Self::F64 { outputs, .. }, Audio::F64 { outputs: to, .. }) => {
                copy(outputs, to, offset, frames, |x| x)
            }
        }
    }

    /// Bytes per sample (4 or 8).
    #[cfg(target_os = "macos")]
    pub(crate) fn sample_size(&self) -> usize {
        match self {
            Self::F32 { .. } => 4,
            Self::F64 { .. } => 8,
        }
    }

    /// One channel's samples as raw memory (for APIs that take untyped buffers), with its
    /// length in samples (the guard samples after it left out).
    #[cfg(target_os = "macos")]
    pub(crate) fn channel_ptr(
        &mut self,
        input: bool,
        index: usize,
    ) -> Option<(*mut std::ffi::c_void, usize)> {
        match self {
            Self::F32 { inputs, outputs } => (if input { inputs } else { outputs })
                .get_mut(index)
                .map(|c| (c.as_mut_ptr() as *mut std::ffi::c_void, c.len() - GUARD)),
            Self::F64 { inputs, outputs } => (if input { inputs } else { outputs })
                .get_mut(index)
                .map(|c| (c.as_mut_ptr() as *mut std::ffi::c_void, c.len() - GUARD)),
        }
    }

    /// Pointers to each channel, inputs or outputs, grouped by port channel counts.
    pub(crate) fn pointers(&mut self, input: bool, ports: &[u32]) -> Pointers {
        fn group<T>(channels: &mut [Vec<T>], ports: &[u32]) -> Vec<Vec<*mut T>> {
            let mut channels = channels.iter_mut();
            ports
                .iter()
                .map(|&count| {
                    (0..count)
                        .filter_map(|_| channels.next().map(|channel| channel.as_mut_ptr()))
                        .collect()
                })
                .collect()
        }
        match self {
            Self::F32 { inputs, outputs } => {
                Pointers::F32(group(if input { inputs } else { outputs }, ports))
            }
            Self::F64 { inputs, outputs } => {
                Pointers::F64(group(if input { inputs } else { outputs }, ports))
            }
        }
    }
}

/// Channel pointer tables per port, into a [`Scratch`] (stable: the scratch never
/// reallocates).
pub(crate) enum Pointers {
    F32(Vec<Vec<*mut f32>>),
    F64(Vec<Vec<*mut f64>>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_covers_only_what_the_shortest_buffer_holds() {
        let inputs = vec![vec![0.0_f32; 64], vec![0.0; 32]];
        let mut outputs = vec![vec![0.0_f32; 48]];
        let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
        let block = Block::f32(
            64,
            &inputs,
            &mut outputs,
            (&events_in, &mut events_out),
            None,
        );
        assert_eq!(block.frames, 32);
        let mut outputs = vec![vec![0.0_f64; 16]];
        let block = Block::f64(8, &[], &mut outputs, (&events_in, &mut events_out), None);
        assert_eq!(block.frames, 8, "longer buffers don't extend the block");
    }

    #[test]
    fn audio_converts_between_precisions_and_reports_silence() {
        let mut scratch = Scratch::new(Precision::F64, 2, 1, 4);
        let inputs = vec![vec![0.5_f32; 8], vec![0.0; 8]];
        let mut outputs = vec![vec![9.0_f32; 8]];
        let audio = Audio::F32 {
            inputs: &inputs,
            outputs: &mut outputs,
        };
        assert!(!scratch.load(&audio, 4, 4));
        let Scratch::F64 {
            inputs: loaded,
            outputs: out,
        } = &mut scratch
        else {
            unreachable!()
        };
        assert_eq!(loaded[0][..4], [0.5; 4]);
        out[0][..4].copy_from_slice(&[0.25; 4]);
        let mut audio = audio;
        assert!(!scratch.store(&mut audio, 4, 4));
        let Audio::F32 { outputs, .. } = audio else {
            unreachable!()
        };
        assert_eq!(outputs[0], [9.0, 9.0, 9.0, 9.0, 0.25, 0.25, 0.25, 0.25]);
    }

    #[test]
    fn writes_past_a_channel_are_caught_by_its_guard_and_the_guard_is_restored() {
        for precision in [Precision::F32, Precision::F64] {
            let mut scratch = Scratch::new(precision, 1, 2, 8);
            assert_eq!(scratch.overrun(), None);
            match &mut scratch {
                Scratch::F32 { outputs, .. } => outputs[1][8] = 0.0,
                Scratch::F64 { outputs, .. } => outputs[1][8 + GUARD - 1] = 1.0,
            }
            assert_eq!(scratch.overrun(), Some((true, 1)));
            assert_eq!(scratch.overrun(), None, "restored");
            match &mut scratch {
                Scratch::F32 { inputs, .. } => inputs[0][9] = 0.5,
                Scratch::F64 { inputs, .. } => inputs[0][9] = 0.5,
            }
            assert_eq!(scratch.overrun(), Some((false, 0)));
        }
    }

    #[test]
    fn non_finite_output_silences_the_block() {
        let mut scratch = Scratch::new(Precision::F32, 0, 2, 4);
        let Scratch::F32 { outputs, .. } = &mut scratch else {
            unreachable!()
        };
        outputs[0][..4].copy_from_slice(&[0.5; 4]);
        assert!(!scratch.silence_non_finite(4));
        let Scratch::F32 { outputs, .. } = &mut scratch else {
            unreachable!()
        };
        outputs[1][2] = f32::INFINITY;
        assert!(scratch.silence_non_finite(4));
        let Scratch::F32 { outputs, .. } = &scratch else {
            unreachable!()
        };
        assert_eq!(outputs[0][..4], [0.0; 4]);
        assert_eq!(scratch.overrun(), None, "the guard isn't part of the block");
    }
}
