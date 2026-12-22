//! Convolution whose impulse response can be replaced while it runs: a [`Convolution`]
//! on the audio thread and an [`IrLoader`] for any other thread.
//!
//! The loader prepares a new IR off the audio thread (resampling it to the processing
//! rate, trimming leading silence, limiting its length, normalising) and builds its
//! convolvers there. It hands them over through a lock-free slot; the audio thread picks
//! them up at the start of a block and crossfades from the old IR to the new one, so a
//! swap doesn't click. The old convolvers go back through a second slot and are freed by
//! the loader ([`IrLoader::collect_garbage`], also run by every load), never on the audio
//! thread. Loading a file: decode it with `nova_plugin::audio_io` in a task, then
//! [`IrLoader::load`] the channels with the file's rate.
//!
//! ```
//! use nova_dsp::convolution::{Convolution, IrOptions};
//!
//! let mut convolution = Convolution::new(2, 48_000.0, 128, 512, 2_400);
//! let loader = convolution.loader(); // Send + Clone: give it to a worker thread
//! std::thread::spawn(move || {
//!     let ir = vec![vec![1.0, 0.5, 0.25]; 2];
//!     loader.load(&ir, IrOptions { source_rate: Some(44_100.0), ..IrOptions::default() });
//! })
//! .join()
//! .unwrap();
//! let mut left = [0.0_f32; 512];
//! let mut right = [0.0_f32; 512];
//! convolution.process_channels(&mut [&mut left[..], &mut right[..]]); // starts the crossfade
//! ```

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nova_sync::Handoff;

use super::{Convolver, normalize, trim_leading_silence};
use crate::interpolate::Sinc;
use crate::window::{Window, kaiser_beta};

/// How [`IrLoader::load`] prepares an impulse response.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IrOptions {
    /// The IR's sample rate; `None` means it is already at the processing rate. Other
    /// rates are resampled (band-limited sinc), keeping the IR's gain.
    pub source_rate: Option<f64>,
    /// Remove silence before the onset (below −60 dB of the peak), the same amount from
    /// every channel.
    pub trim: bool,
    /// Scale so the most energetic channel has unit energy ([`normalize`]).
    pub normalize: bool,
    /// Keep at most this many seconds (after trimming); `None` keeps it all.
    pub max_seconds: Option<f32>,
}

impl Default for IrOptions {
    /// Same rate, trimmed and normalised, full length.
    fn default() -> Self {
        Self {
            source_rate: None,
            trim: true,
            normalize: true,
            max_seconds: None,
        }
    }
}

/// One convolver per channel, swapped as a unit.
struct Engine {
    convolvers: Vec<Convolver>,
}

impl Engine {
    fn new(ir: &[Vec<f32>], channels: usize, partition: usize) -> Box<Self> {
        Box::new(Self {
            convolvers: Convolver::per_channel(ir, channels, partition),
        })
    }
}

struct Shared {
    /// New engines to the audio thread, finished ones back to the loader to be freed.
    handoff: Handoff<Engine>,
    channels: usize,
    partition: usize,
    sample_rate: f64,
    /// IRs the audio thread has finished fading in.
    swaps: AtomicUsize,
}

/// Prepares impulse responses off the audio thread for a [`Convolution`]. Cheap to clone;
/// every clone feeds the same convolution.
#[derive(Clone)]
pub struct IrLoader {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for IrLoader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IrLoader").finish_non_exhaustive()
    }
}

impl IrLoader {
    /// Prepares `ir` (one vector per channel; a mono IR feeds every channel, a stereo IR
    /// left-to-left and right-to-right) and queues it. Allocates and does FFT setup: call
    /// it from a task or worker, never from `process`. A queued IR the audio thread hasn't
    /// picked up yet is replaced (only the latest load matters).
    pub fn load(&self, ir: &[Vec<f32>], options: IrOptions) {
        let ir = self.prepare(ir, options);
        let engine = Engine::new(&ir, self.shared.channels, self.shared.partition);
        self.shared.handoff.publish(engine);
    }

    /// Frees convolvers the audio thread has finished with; returns whether there were
    /// any. [`load`](Self::load) calls it; call it from a timer too if you load rarely
    /// and want the old IR's memory back promptly.
    pub fn collect_garbage(&self) -> bool {
        self.shared.handoff.collect()
    }

    /// IR swaps the audio thread has completed (the crossfade has finished).
    pub fn completed_swaps(&self) -> usize {
        self.shared.swaps.load(Ordering::Acquire)
    }

    /// The IR as it will be convolved: resampled, trimmed, cut and normalised.
    pub fn prepare(&self, ir: &[Vec<f32>], options: IrOptions) -> Vec<Vec<f32>> {
        let target = self.shared.sample_rate;
        let mut channels = ir.to_vec();
        // NaN or infinity in a file would make every output sample NaN. Cleared before
        // resampling, which would spread one bad sample over the kernel's width.
        for channel in &mut channels {
            crate::limits::silence_non_finite(channel);
        }
        if let Some(source) = options.source_rate
            && crate::limits::is_usable_rate(source)
            && source != target
        {
            channels = resample_ir(&channels, source / target);
        }
        if options.trim {
            let peak = channels
                .iter()
                .flatten()
                .fold(0.0_f32, |peak, x| peak.max(x.abs()));
            trim_leading_silence(&mut channels, peak * 1e-3);
        }
        if let Some(seconds) = options.max_seconds {
            let frames = (f64::from(seconds.max(0.0)) * target).round() as usize;
            for channel in &mut channels {
                channel.truncate(frames.max(1));
            }
        }
        if options.normalize {
            normalize(&mut channels);
        }
        channels
    }
}

/// Band-limited resampling of a whole IR by `ratio` (source samples per output sample),
/// scaled by `ratio` so the IR's DC gain (its sum) is kept.
fn resample_ir(ir: &[Vec<f32>], ratio: f64) -> Vec<Vec<f32>> {
    let sinc = Sinc::new(
        32,
        Window::Kaiser {
            beta: kaiser_beta(90.0),
        },
        16.0,
    );
    ir.iter()
        .map(|channel| {
            let frames = (channel.len() as f64 / ratio).ceil() as usize;
            (0..frames)
                .map(|n| sinc.read(channel, n as f64 * ratio, ratio as f32) * ratio as f32)
                .collect()
        })
        .collect()
}

/// The audio-thread side: convolves every channel with the current IR and crossfades to
/// a new one when the [`IrLoader`] delivers it. `process` never allocates, frees, locks
/// or waits.
pub struct Convolution {
    current: Box<Engine>,
    next: Option<Box<Engine>>,
    /// An old engine waiting for the retired slot to be emptied by the loader.
    retiring: Option<Box<Engine>>,
    /// Samples the new engine has run for.
    fade_position: usize,
    fade: usize,
    latency: usize,
    /// One block of the new engine's output per channel.
    scratch: Vec<Vec<f32>>,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Convolution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Convolution")
            .field("latency", &self.latency)
            .field("fading", &self.next.is_some())
            .finish_non_exhaustive()
    }
}

impl Convolution {
    /// `channels` channels at `sample_rate`, a head partition of `partition` samples (the
    /// latency; rounded up to a power of two, at least 16), blocks of any size processed
    /// `max_block` at a time, and swaps crossfaded over `fade` samples (50 ms is a good
    /// default). Starts with a unit impulse (the input, delayed by the latency).
    /// Allocates.
    pub fn new(
        channels: usize,
        sample_rate: f64,
        partition: usize,
        max_block: usize,
        fade: usize,
    ) -> Self {
        let sample_rate = crate::limits::usable_rate_or_default(sample_rate);
        let channels = channels.max(1);
        let current = Engine::new(&[vec![1.0]], channels, partition);
        let latency = current.convolvers[0].latency() as usize;
        Self {
            current,
            next: None,
            retiring: None,
            fade_position: 0,
            fade,
            latency,
            scratch: vec![vec![0.0; max_block.max(1)]; channels],
            shared: Arc::new(Shared {
                handoff: Handoff::new(),
                channels,
                partition,
                sample_rate,
                swaps: AtomicUsize::new(0),
            }),
        }
    }

    /// A loader for this convolution (any number of them, on any threads).
    pub fn loader(&self) -> IrLoader {
        IrLoader {
            shared: self.shared.clone(),
        }
    }

    /// Samples of delay (one head partition); the same for every IR.
    pub fn latency(&self) -> u32 {
        self.latency as u32
    }

    /// Whether a crossfade to a new IR is running.
    pub fn is_swapping(&self) -> bool {
        self.next.is_some()
    }

    /// Hands back a finished engine, and takes a new one if no swap is under way.
    fn exchange(&mut self) {
        if let Some(old) = self.retiring.take() {
            self.retiring = self.shared.handoff.retire(old).err();
        }
        // A new IR only starts once the previous old one has been handed back, so there
        // is never a second engine to free here.
        if self.next.is_none()
            && self.retiring.is_none()
            && let Some(engine) = self.shared.handoff.take()
        {
            self.next = Some(engine);
            self.fade_position = 0;
        }
    }

    /// Ends the crossfade: the new engine becomes current.
    fn finish_swap(&mut self) {
        if let Some(next) = self.next.take() {
            let old = std::mem::replace(&mut self.current, next);
            self.retiring = self.shared.handoff.retire(old).err();
            self.shared.swaps.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Convolves every channel in place (channels beyond the convolution's count are left
    /// alone), crossfading to a newly loaded IR if one has arrived.
    pub fn process_channels<C: AsMut<[f32]>>(&mut self, channels: &mut [C]) {
        self.exchange();
        let frames = channels
            .iter_mut()
            .map(|channel| channel.as_mut().len())
            .min()
            .unwrap_or(0);
        let count = channels.len().min(self.current.convolvers.len());
        let step = self.scratch[0].len();
        let mut start = 0;
        while start < frames {
            let len = step.min(frames - start);
            let Some(next) = self.next.as_mut() else {
                for (channel, convolver) in channels.iter_mut().zip(&mut self.current.convolvers) {
                    convolver.process_block(&mut channel.as_mut()[start..start + len]);
                }
                start += len;
                continue;
            };
            // The new engine gets the input from the moment it arrives; its gain stays at
            // 0 for one latency (until its own output starts), then ramps up linearly.
            let (latency, fade, position) = (self.latency, self.fade.max(1), self.fade_position);
            let lanes = channels
                .iter_mut()
                .zip(&mut self.scratch)
                .zip(self.current.convolvers.iter_mut().zip(&mut next.convolvers))
                .take(count);
            for ((channel, scratch), (old_convolver, new_convolver)) in lanes {
                let chunk = &mut channel.as_mut()[start..start + len];
                let scratch = &mut scratch[..len];
                scratch.copy_from_slice(chunk);
                old_convolver.process_block(chunk);
                new_convolver.process_block(scratch);
                for (n, (old, new)) in chunk.iter_mut().zip(scratch.iter()).enumerate() {
                    let ramp = (position + n + 1).saturating_sub(latency) as f32 / fade as f32;
                    let gain = ramp.min(1.0);
                    *old += (new - *old) * gain;
                }
            }
            self.fade_position += len;
            if self.fade_position >= latency + fade {
                self.finish_swap();
            }
            start += len;
        }
    }

    /// Clears every convolver's history (keeps the IR; a running swap completes at once).
    pub fn reset(&mut self) {
        self.finish_swap();
        for convolver in &mut self.current.convolvers {
            convolver.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send<T: Send>() {}

    #[test]
    fn a_loaded_ir_crossfades_in_without_a_dip_and_the_old_one_is_freed_elsewhere() {
        assert_send::<IrLoader>();
        assert_send::<Convolution>();
        let (partition, fade) = (64, 256);
        let mut convolution = Convolution::new(2, 48_000.0, partition, 100, fade);
        let latency = convolution.latency() as usize;
        assert_eq!(latency, 64);
        let loader = convolution.loader();
        let mut output = Vec::new();
        let run = |convolution: &mut Convolution, output: &mut Vec<f32>, blocks: usize| {
            for _ in 0..blocks {
                let mut left = [1.0_f32; 150];
                let mut right = [1.0_f32; 150];
                convolution.process_channels(&mut [&mut left[..], &mut right[..]]);
                assert_eq!(left, right);
                output.extend_from_slice(&left);
            }
        };
        run(&mut convolution, &mut output, 2);
        // The unit impulse passes the input through after the latency.
        assert!(output[..latency].iter().all(|&x| x == 0.0));
        assert!(output[latency..].iter().all(|&x| (x - 1.0).abs() < 1e-5));
        let worker = std::thread::spawn(move || {
            let options = IrOptions {
                normalize: false,
                ..IrOptions::default()
            };
            loader.load(&[vec![0.0, 0.0, 0.5]], options); // trimmed to [0.5]
            loader
        });
        let loader = worker.join().unwrap();
        let before = output.len();
        run(&mut convolution, &mut output, 4);
        assert!(!convolution.is_swapping());
        assert_eq!(loader.completed_swaps(), 1);
        let swap = &output[before..];
        // Flat at 1 for one latency, a straight ramp to 0.5, then 0.5: never below 0.5.
        for (n, &y) in swap.iter().enumerate() {
            let ramp = ((n + 1).saturating_sub(latency) as f32 / fade as f32).min(1.0);
            let expected = 1.0 - 0.5 * ramp;
            assert!((y - expected).abs() < 1e-4, "{n}: {y} vs {expected}");
        }
        assert!(
            loader.collect_garbage(),
            "the old engine came back to the loader"
        );
        assert!(!loader.collect_garbage());
    }

    #[test]
    fn loads_pile_up_safely_and_irs_are_prepared() {
        let mut convolution = Convolution::new(1, 48_000.0, 32, 64, 0);
        let loader = convolution.loader();
        // Two loads before the audio thread runs: only the latest is used.
        loader.load(
            &[vec![0.25]],
            IrOptions {
                normalize: false,
                ..IrOptions::default()
            },
        );
        loader.load(
            &[vec![2.0]],
            IrOptions {
                normalize: false,
                ..IrOptions::default()
            },
        );
        let mut block = [1.0_f32; 64];
        convolution.process_channels(&mut [&mut block[..]]);
        // A zero fade swaps after one latency.
        assert!(!convolution.is_swapping());
        block = [1.0; 64];
        convolution.process_channels(&mut [&mut block[..]]);
        assert!(block.iter().all(|&x| (x - 2.0).abs() < 1e-5), "{block:?}");
        // A new load while the old engine is still waiting to be collected waits too.
        loader.load(
            &[vec![1.0]],
            IrOptions {
                normalize: false,
                ..IrOptions::default()
            },
        );
        convolution.process_channels(&mut [&mut block[..]]);
        // Preparation: resampled 96 kHz → 48 kHz keeps the DC gain, NaN is dropped,
        // length is limited, normalising gives unit energy.
        let ir = vec![vec![0.5; 960]];
        let prepared = loader.prepare(
            &ir,
            IrOptions {
                source_rate: Some(96_000.0),
                trim: false,
                normalize: false,
                max_seconds: None,
            },
        );
        assert_eq!(prepared[0].len(), 480);
        let (sum_in, sum_out): (f32, f32) = (ir[0].iter().sum(), prepared[0].iter().sum());
        assert!((sum_out / sum_in - 1.0).abs() < 0.02, "{sum_in} {sum_out}");
        let prepared = loader.prepare(
            &[vec![f32::NAN, 0.0, 3.0, 4.0, 1.0]],
            IrOptions {
                max_seconds: Some(2.0 / 48_000.0),
                ..IrOptions::default()
            },
        );
        assert_eq!(prepared[0].len(), 2);
        assert!((prepared[0][0] - 0.6).abs() < 1e-6 && (prepared[0][1] - 0.8).abs() < 1e-6);
        // A bad sample is silence before the resampler can spread it: the result is that
        // of the same IR with a zero there.
        let options = IrOptions {
            source_rate: Some(96_000.0),
            trim: false,
            normalize: false,
            max_seconds: None,
        };
        let (mut bad, mut zeroed) = (vec![0.5; 960], vec![0.5; 960]);
        (bad[400], bad[700], zeroed[400], zeroed[700]) = (f32::NAN, f32::INFINITY, 0.0, 0.0);
        let prepared = loader.prepare(&[bad], options);
        assert_eq!(prepared, loader.prepare(&[zeroed], options));
        // Away from the two zeros it is the constant IR's level (twice the samples' value,
        // at half as many).
        assert!(
            (prepared[0][100] - 1.0).abs() < 2e-3,
            "{}",
            prepared[0][100]
        );
        assert!(prepared[0][200] < 0.75, "{}", prepared[0][200]);
        // A degenerate rate builds at 48 kHz.
        let fallback = Convolution::new(0, f64::NAN, 64, 0, 10);
        assert_eq!(fallback.loader().shared.sample_rate, 48_000.0);
    }
}
