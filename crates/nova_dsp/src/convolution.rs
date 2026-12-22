//! Partitioned FFT convolution (overlap-save): reverbs from impulse responses, cabinet
//! simulation, linear-phase EQ. Latency is one head partition.
//!
//! The IR is split non-uniformly (Gardner style): three partitions of the head size `B`,
//! then three of `4B`, three of `16B`, ... up to a maximum size, which repeats to the end
//! of the IR. Each size is a uniformly partitioned stage with its own frequency-domain
//! delay line, and each stage's segment starts exactly where its own block delay is
//! hidden by the head latency, so the output is the plain convolution delayed by `B`.
//! Cost grows with the logarithm of the IR length instead of linearly: a 1 s IR at a
//! 64-sample head costs about what a 4096-sample uniform partition would. The price is
//! that a large stage does its FFTs in the block where its partition fills, so per-block
//! CPU is uneven (a spike every `max_partition` samples); [`Convolver::with_max_partition`]
//! bounds it, and `max_partition == partition` is the uniform convolver.
//!
//! Build a [`Convolver`] off the audio thread (in `Dsp::new` or a background task that
//! loads the IR) and hand it to the DSP; `process_block` never allocates. [`normalize`],
//! [`trim_leading_silence`] and [`Convolver::per_channel`] prepare multi-channel IRs and
//! allocate.
//!
//! To change the IR while playing, use [`Convolution`]: an [`IrLoader`] prepares the new
//! IR on another thread and the audio thread crossfades to it, never allocating or
//! freeing.

use std::sync::Arc;

mod swap;
pub use swap::{Convolution, IrLoader, IrOptions};

use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use crate::fft::sized;

/// Largest partition [`Convolver::new`] grows to.
pub const DEFAULT_MAX_PARTITION: usize = 4_096;

/// Partitions of one size before the next size up (with 4× growth this lines each
/// stage's start up with its block delay).
const PER_STAGE: usize = 3;

/// One uniformly partitioned overlap-save convolver for a segment of the IR.
struct Stage {
    partition: usize,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    /// IR spectrum per partition.
    filters: Vec<Vec<Complex32>>,
    /// Input spectra, newest at `head` (a ring the same length as `filters`).
    history: Vec<Vec<Complex32>>,
    head: usize,
    /// The last two partitions of input (overlap-save window).
    window: Vec<f32>,
    /// Input collected toward the next partition, and output ready from the last.
    pending: Vec<f32>,
    ready: Vec<f32>,
    fill: usize,
    accumulator: Vec<Complex32>,
    time: Vec<f32>,
    scratch_forward: Vec<Complex32>,
    scratch_inverse: Vec<Complex32>,
}

impl Stage {
    /// Convolves with `segment` (already offset), delayed by one `partition`.
    fn new(planner: &mut RealFftPlanner<f32>, segment: &[f32], partition: usize) -> Self {
        let size = 2 * partition;
        let forward = planner.plan_fft_forward(size);
        let inverse = planner.plan_fft_inverse(size);
        let mut scratch_forward = forward.make_scratch_vec();
        let count = segment.len().div_ceil(partition).max(1);
        let mut time = forward.make_input_vec();
        let filters = (0..count)
            .map(|index| {
                time.fill(0.0);
                let start = index * partition;
                let end = (start + partition).min(segment.len());
                if start < end {
                    time[..end - start].copy_from_slice(&segment[start..end]);
                }
                let mut spectrum = forward.make_output_vec();
                #[expect(
                    clippy::expect_used,
                    reason = "the transform only fails on buffers of the wrong length, and the plan made these"
                )]
                forward
                    .process_with_scratch(&mut time, &mut spectrum, &mut scratch_forward)
                    .expect("buffers sized by the plan");
                spectrum
            })
            .collect();
        let bins = size / 2 + 1;
        Self {
            partition,
            history: vec![vec![Complex32::new(0.0, 0.0); bins]; count],
            head: 0,
            window: vec![0.0; size],
            pending: vec![0.0; partition],
            ready: vec![0.0; partition],
            fill: 0,
            accumulator: vec![Complex32::new(0.0, 0.0); bins],
            time,
            scratch_inverse: inverse.make_scratch_vec(),
            scratch_forward,
            filters,
            forward,
            inverse,
        }
    }

    fn run_partition(&mut self) {
        let p = self.partition;
        // Slide the window: old second half becomes the first, new input the second.
        self.window.copy_within(p.., 0);
        self.window[p..].copy_from_slice(&self.pending);
        self.time.copy_from_slice(&self.window);
        self.head = (self.head + self.history.len() - 1) % self.history.len();
        sized(self.forward.process_with_scratch(
            &mut self.time,
            &mut self.history[self.head],
            &mut self.scratch_forward,
        ));
        // Sum input spectra × IR partitions (frequency-domain delay line).
        self.accumulator.fill(Complex32::new(0.0, 0.0));
        let count = self.history.len();
        for (index, filter) in self.filters.iter().enumerate() {
            let input = &self.history[(self.head + index) % count];
            for ((sum, x), h) in self.accumulator.iter_mut().zip(input).zip(filter) {
                *sum += x * h;
            }
        }
        // The DC and Nyquist bins of a real signal's spectrum are real.
        if let Some(first) = self.accumulator.first_mut() {
            first.im = 0.0;
        }
        if let Some(last) = self.accumulator.last_mut() {
            last.im = 0.0;
        }
        sized(self.inverse.process_with_scratch(
            &mut self.accumulator,
            &mut self.time,
            &mut self.scratch_inverse,
        ));
        let scale = 1.0 / (2 * p) as f32;
        for (out, value) in self.ready.iter_mut().zip(&self.time[p..]) {
            *out = value * scale;
        }
    }

    fn reset(&mut self) {
        for spectrum in &mut self.history {
            spectrum.fill(Complex32::new(0.0, 0.0));
        }
        self.window.fill(0.0);
        self.ready.fill(0.0);
        self.fill = 0;
    }
}

/// One channel of IR convolution. Allocates in its constructors only.
pub struct Convolver {
    /// Head first; every partition size is a multiple of the head's, so the head's
    /// partition boundaries include everyone's.
    stages: Vec<Stage>,
}

impl std::fmt::Debug for Convolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Convolver")
            .field("stages", &self.stages.len())
            .finish_non_exhaustive()
    }
}

impl Convolver {
    /// `partition` samples in the head block (a power of two; 64–512 is typical): the
    /// latency. Later partitions grow up to [`DEFAULT_MAX_PARTITION`].
    pub fn new(impulse: &[f32], partition: usize) -> Self {
        Self::with_max_partition(impulse, partition, DEFAULT_MAX_PARTITION)
    }

    /// Like [`Convolver::new`], with the largest partition chosen: larger is cheaper on
    /// average and does more work in the blocks where it fills. `max_partition` equal to
    /// `partition` gives uniform partitions (even CPU per block, cost linear in IR length).
    pub fn with_max_partition(impulse: &[f32], partition: usize, max_partition: usize) -> Self {
        let head = partition.max(16).next_power_of_two();
        let max = max_partition.next_power_of_two().max(head);
        let mut planner = RealFftPlanner::<f32>::new();
        let mut stages = Vec::new();
        let mut size = head;
        loop {
            // A stage of size P delays by P; starting its segment at P - head (the head
            // latency hides the rest) keeps the whole output aligned.
            let offset = size - head;
            let remaining = impulse.len().saturating_sub(offset);
            let next = (size * 4).min(max);
            let last = size == max || remaining <= PER_STAGE * size;
            let length = if last {
                remaining
            } else {
                // Up to where the next size's segment starts.
                next - head - offset
            };
            let end = (offset + length).min(impulse.len());
            let segment = impulse.get(offset..end).unwrap_or(&[]);
            stages.push(Stage::new(&mut planner, segment, size));
            if last {
                break;
            }
            size = next;
        }
        Self { stages }
    }

    /// One convolver per output channel for a multi-channel IR: channel `i` uses IR
    /// channel `i % impulse_channels.len()` (a mono IR on every channel, a stereo IR
    /// left-to-left and right-to-right).
    pub fn per_channel(
        impulse_channels: &[Vec<f32>],
        channels: usize,
        partition: usize,
    ) -> Vec<Self> {
        (0..channels)
            .map(|channel| {
                let impulse = impulse_channels
                    .get(channel % impulse_channels.len().max(1))
                    .map_or(&[][..], Vec::as_slice);
                Self::new(impulse, partition)
            })
            .collect()
    }

    /// Samples of delay `process_block` adds (report it, or delay the dry signal to match).
    pub fn latency(&self) -> u32 {
        self.stages[0].partition as u32
    }

    /// Partition sizes in use, head first (one entry per partition).
    pub fn partitions(&self) -> impl Iterator<Item = usize> + '_ {
        self.stages
            .iter()
            .flat_map(|stage| std::iter::repeat_n(stage.partition, stage.filters.len()))
    }

    /// Convolves `samples` in place, any block size.
    pub fn process_block(&mut self, samples: &mut [f32]) {
        let head = self.stages[0].partition;
        let mut start = 0;
        while start < samples.len() {
            // Up to the head's next partition boundary (also every other stage's).
            let length = (head - self.stages[0].fill).min(samples.len() - start);
            let chunk = &mut samples[start..start + length];
            for stage in &mut self.stages {
                stage.pending[stage.fill..stage.fill + length].copy_from_slice(chunk);
            }
            let (first, rest) = self.stages.split_at_mut(1);
            let first = &mut first[0];
            chunk.copy_from_slice(&first.ready[first.fill..first.fill + length]);
            for stage in rest {
                for (out, ready) in chunk
                    .iter_mut()
                    .zip(&stage.ready[stage.fill..stage.fill + length])
                {
                    *out += ready;
                }
            }
            for stage in &mut self.stages {
                stage.fill += length;
                if stage.fill == stage.partition {
                    stage.fill = 0;
                    stage.run_partition();
                }
            }
            start += length;
        }
    }

    /// Clears the input history and the tail; the impulse response stays.
    pub fn reset(&mut self) {
        for stage in &mut self.stages {
            stage.reset();
        }
    }
}

/// Samples before the first one louder than `threshold` (linear) in any channel.
pub fn leading_silence(channels: &[Vec<f32>], threshold: f32) -> usize {
    channels
        .iter()
        .map(|channel| {
            channel
                .iter()
                .position(|x| x.abs() > threshold)
                .unwrap_or(channel.len())
        })
        .min()
        .unwrap_or(0)
}

/// Removes the silence before an IR's onset, the same amount from every channel so their
/// relative timing is kept (an IR recorded with pre-roll otherwise adds a pre-delay).
/// `threshold` is linear, e.g. `db_to_gain(-60.0)` relative to a peak-normalised IR.
pub fn trim_leading_silence(channels: &mut [Vec<f32>], threshold: f32) {
    let silence = leading_silence(channels, threshold);
    for channel in channels {
        channel.drain(..silence.min(channel.len()));
    }
}

/// Scales every channel by one factor so the most energetic channel has unit energy
/// (sum of squares 1): broadband material comes out at about the level it went in,
/// whatever the IR's length or recording level. Silent IRs are left alone.
pub fn normalize(channels: &mut [Vec<f32>]) {
    let energy = channels
        .iter()
        .map(|channel| channel.iter().map(|x| (x * x) as f64).sum::<f64>())
        .fold(0.0, f64::max);
    if energy > 0.0 {
        let scale = (1.0 / energy.sqrt()) as f32;
        for sample in channels.iter_mut().flatten() {
            *sample *= scale;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(len: usize, seed: usize) -> Vec<f32> {
        (0..len)
            .map(|n| ((n * 7919 + seed * 104_729) % 101) as f32 / 101.0 - 0.5)
            .collect()
    }

    fn run_uneven(convolver: &mut Convolver, output: &mut [f32]) {
        let mut start = 0;
        for size in [100, 37, 256, 513, 1, 2_000].iter().cycle() {
            if start >= output.len() {
                break;
            }
            let end = (start + size).min(output.len());
            convolver.process_block(&mut output[start..end]);
            start = end;
        }
    }

    fn direct(impulse: &[f32], input: &[f32], t: usize) -> f32 {
        (0..impulse.len().min(t + 1))
            .map(|k| impulse[k] as f64 * input[t - k] as f64)
            .sum::<f64>() as f32
    }

    #[test]
    fn matches_direct_convolution_delayed_by_one_partition() {
        let impulse = noise(700, 1);
        let input: Vec<f32> = (0..3_000)
            .map(|n| ((n * 104_729) % 97) as f32 / 97.0 - 0.5)
            .collect();
        for max in [128, DEFAULT_MAX_PARTITION] {
            let mut convolver = Convolver::with_max_partition(&impulse, 128, max);
            let mut output = input.clone();
            run_uneven(&mut convolver, &mut output);
            let latency = convolver.latency() as usize;
            let mut worst = 0.0_f32;
            for (n, &out) in output.iter().enumerate().skip(latency) {
                worst = worst.max((out - direct(&impulse, &input, n - latency)).abs());
            }
            assert!(worst < 1e-3, "max {max}: worst error {worst}");
        }
    }

    #[test]
    fn a_long_ir_matches_direct_convolution() {
        // 2.5 s at 48 kHz, decaying like a room.
        let impulse: Vec<f32> = noise(120_000, 2)
            .iter()
            .enumerate()
            .map(|(n, x)| x * (-(n as f32) / 30_000.0).exp())
            .collect();
        let input = noise(125_000, 3);
        let mut convolver = Convolver::new(&impulse, 64);
        assert_eq!(convolver.latency(), 64);
        let sizes: Vec<usize> = convolver.partitions().collect();
        assert_eq!(&sizes[..7], &[64, 64, 64, 256, 256, 256, 1_024]);
        assert_eq!(*sizes.last().unwrap(), DEFAULT_MAX_PARTITION);
        let mut output = input.clone();
        run_uneven(&mut convolver, &mut output);
        // Excerpts across every stage's start and the full-IR steady state.
        let mut worst = 0.0_f32;
        let mut peak = 0.0_f32;
        for range in [64..400, 4_000..4_200, 16_300..16_500, 124_700..125_000] {
            for n in range {
                let expected = direct(&impulse, &input, n - 64);
                peak = peak.max(expected.abs());
                worst = worst.max((output[n] - expected).abs());
            }
        }
        assert!(worst < 1e-4 * peak.max(1.0), "worst {worst}, peak {peak}");
    }

    #[test]
    fn multi_channel_helpers() {
        let mut channels = vec![
            vec![0.0, 0.0, 0.001, 0.5, 0.25],
            vec![0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        ];
        assert_eq!(leading_silence(&channels, 0.01), 3);
        trim_leading_silence(&mut channels, 0.01);
        assert_eq!(channels[0], vec![0.5, 0.25]);
        assert_eq!(channels[1], vec![0.0, 1.0, 0.0]);
        normalize(&mut channels);
        let energy: f32 = channels[1].iter().map(|x| x * x).sum();
        assert!((energy - 1.0).abs() < 1e-6);
        // Both channels scaled by the same factor.
        assert!((channels[0][0] - 0.5).abs() < 1e-6);
        let convolvers = Convolver::per_channel(&channels, 2, 64);
        assert_eq!(convolvers.len(), 2);
        let mut left = [1.0_f32; 128];
        let mut right = [1.0_f32; 128];
        let mut convolvers = convolvers.into_iter();
        convolvers.next().unwrap().process_block(&mut left);
        convolvers.next().unwrap().process_block(&mut right);
        assert!((left[64] - 0.5).abs() < 1e-5 && right[64].abs() < 1e-5);
        assert!((right[65] - 1.0).abs() < 1e-5);
    }
}
