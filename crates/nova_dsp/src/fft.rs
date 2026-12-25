//! FFTs for spectral processing and analysis: [`Fft`] (real forward/inverse, wrapping
//! [realfft](https://github.com/HEnquist/realfft)) and [`Stft`], an overlap-add
//! short-time Fourier transform that hands each windowed frame's spectrum to a callback
//! and reports its latency.
//!
//! Plans and buffers are built in `new`; transforms never allocate.

use std::sync::Arc;

pub use realfft::num_complex::{Complex32, Complex64};
use realfft::{ComplexToReal, FftError, RealFftPlanner, RealToComplex};

use crate::window::Window;

mod helper;
pub use helper::{SidechainSpectra, StftHelper};

/// Checks a realfft result on the audio thread, where every buffer was sized by the plan
/// at construction: the only error left is the inverse's note that the DC or Nyquist bin
/// had an imaginary part (a NaN counts), which it reports after transforming anyway. A
/// length error would be a bug here, so debug builds assert there is none.
#[inline]
pub(crate) fn sized(result: Result<(), FftError>) {
    debug_assert!(
        matches!(result, Ok(()) | Err(FftError::InputValues(..))),
        "{result:?}"
    );
}

/// A real FFT of one size. The spectrum has `size / 2 + 1` bins, DC first.
pub struct Fft {
    size: usize,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    time: Vec<f32>,
    spectrum: Vec<Complex32>,
    scratch_forward: Vec<Complex32>,
    scratch_inverse: Vec<Complex32>,
}

impl std::fmt::Debug for Fft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fft")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl Fft {
    /// Any size works; powers of two are fastest.
    pub fn new(size: usize) -> Self {
        let size = size.max(2);
        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(size);
        let inverse = planner.plan_fft_inverse(size);
        Self {
            size,
            time: forward.make_input_vec(),
            spectrum: forward.make_output_vec(),
            scratch_forward: forward.make_scratch_vec(),
            scratch_inverse: inverse.make_scratch_vec(),
            forward,
            inverse,
        }
    }

    /// Samples per transform.
    pub fn size(&self) -> usize {
        self.size
    }

    /// Bins per spectrum: `size / 2 + 1`.
    pub fn bins(&self) -> usize {
        self.size / 2 + 1
    }

    /// A zeroed spectrum buffer of the right length (allocates).
    pub fn make_spectrum(&self) -> Vec<Complex32> {
        vec![Complex32::new(0.0, 0.0); self.bins()]
    }

    /// Forward transform of `input` (`size` samples; shorter is zero-padded) into
    /// `output` (`bins()` long). Unnormalised: a full-scale sine of amplitude `a` on bin
    /// `k` shows `a * size / 2` there.
    pub fn forward(&mut self, input: &[f32], output: &mut [Complex32]) {
        self.transform(input);
        let bins = output.len().min(self.spectrum.len());
        output[..bins].copy_from_slice(&self.spectrum[..bins]);
    }

    /// Forward transform of `input` straight to bin magnitudes (`out` is `bins()` long),
    /// for analyzers that don't need the phases.
    pub fn forward_magnitudes(&mut self, input: &[f32], out: &mut [f32]) {
        self.transform(input);
        magnitudes(&self.spectrum, out);
    }

    /// `input`, zero-padded to `size`, transformed into `self.spectrum`.
    fn transform(&mut self, input: &[f32]) {
        let n = input.len().min(self.size);
        self.time[..n].copy_from_slice(&input[..n]);
        self.time[n..].fill(0.0);
        sized(self.forward.process_with_scratch(
            &mut self.time,
            &mut self.spectrum,
            &mut self.scratch_forward,
        ));
    }

    /// Inverse transform of `input` (`bins()` long) into `output` (`size` samples),
    /// scaled by `1 / size` so `inverse(forward(x)) == x`. The imaginary parts of the DC
    /// and Nyquist bins are ignored (a real signal has none).
    pub fn inverse(&mut self, input: &[Complex32], output: &mut [f32]) {
        let bins = input.len().min(self.spectrum.len());
        self.spectrum[..bins].copy_from_slice(&input[..bins]);
        self.spectrum[bins..].fill(Complex32::new(0.0, 0.0));
        self.spectrum[0].im = 0.0;
        if self.size.is_multiple_of(2)
            && let Some(last) = self.spectrum.last_mut()
        {
            last.im = 0.0;
        }
        sized(self.inverse.process_with_scratch(
            &mut self.spectrum,
            &mut self.time,
            &mut self.scratch_inverse,
        ));
        let scale = 1.0 / self.size as f32;
        for (out, x) in output.iter_mut().zip(&self.time) {
            *out = x * scale;
        }
    }
}

/// A complex-to-complex FFT of one size, in place (rustfft): for analytic signals,
/// Hilbert transforms, complex filter banks. Plans and scratch are built in `new`.
pub struct ComplexFft {
    size: usize,
    forward: Arc<dyn rustfft::Fft<f32>>,
    inverse: Arc<dyn rustfft::Fft<f32>>,
    scratch: Vec<Complex32>,
}

impl std::fmt::Debug for ComplexFft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComplexFft")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl ComplexFft {
    /// Any size works; powers of two are fastest.
    pub fn new(size: usize) -> Self {
        let size = size.max(1);
        let mut planner = rustfft::FftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(size);
        let inverse = planner.plan_fft_inverse(size);
        let scratch_len = forward
            .get_inplace_scratch_len()
            .max(inverse.get_inplace_scratch_len());
        Self {
            size,
            forward,
            inverse,
            scratch: vec![Complex32::new(0.0, 0.0); scratch_len],
        }
    }

    /// Samples per transform.
    pub fn size(&self) -> usize {
        self.size
    }

    /// Forward transform of `data[..size]` in place, unnormalised. Returns false (and
    /// does nothing) if `data` is shorter than the size.
    pub fn forward(&mut self, data: &mut [Complex32]) -> bool {
        let Some(frame) = data.get_mut(..self.size) else {
            return false;
        };
        self.forward.process_with_scratch(frame, &mut self.scratch);
        true
    }

    /// Inverse transform of `data[..size]` in place, scaled by `1 / size` so it undoes
    /// [`forward`](Self::forward). Returns false if `data` is too short.
    pub fn inverse(&mut self, data: &mut [Complex32]) -> bool {
        let Some(frame) = data.get_mut(..self.size) else {
            return false;
        };
        self.inverse.process_with_scratch(frame, &mut self.scratch);
        let scale = 1.0 / self.size as f32;
        for x in frame {
            *x *= scale;
        }
        true
    }
}

/// `|spectrum[k]|` into `out[k]` (scale by `2 / size` for amplitude).
pub fn magnitudes(spectrum: &[Complex32], out: &mut [f32]) {
    for (out, bin) in out.iter_mut().zip(spectrum) {
        *out = bin.norm();
    }
}

/// Short-time Fourier transform with overlap-add resynthesis, for one channel and a
/// frame of any size (keep one per channel; [`StftHelper`] runs several channels at
/// once, with zero padding and a sidechain, at power-of-two sizes).
///
/// Every `hop` samples, the last `size` input samples are windowed, transformed and
/// passed to the callback, which may change the spectrum in place; the result is
/// transformed back, windowed again and overlap-added into the output. With the callback
/// leaving the spectrum alone the output is the input delayed by [`Stft::latency`]
/// (`size` samples) for hops of `size / 4` or less (Hann windows; `size / 2` needs a
/// window whose square overlap-adds to a constant).
pub struct Stft {
    fft: Fft,
    window: Vec<f32>,
    hop: usize,
    /// Rings of `size` samples, both indexed by `position`.
    input: Vec<f32>,
    output: Vec<f32>,
    position: usize,
    until_frame: usize,
    frame: Vec<f32>,
    spectrum: Vec<Complex32>,
    /// Undoes the analysis × synthesis window gain summed over the overlaps.
    scale: f32,
}

impl std::fmt::Debug for Stft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stft")
            .field("size", &self.window.len())
            .field("hop", &self.hop)
            .finish_non_exhaustive()
    }
}

impl Stft {
    /// `size` samples per frame, a new frame every `hop` samples (clamped to `1..=size`),
    /// `window` applied before the FFT and after the inverse (periodic form).
    pub fn new(size: usize, hop: usize, window: Window) -> Self {
        let fft = Fft::new(size);
        let size = fft.size();
        let hop = hop.clamp(1, size);
        let mut shape = vec![0.0; size];
        window.fill_periodic(&mut shape);
        let energy: f32 = shape.iter().map(|w| w * w).sum();
        Self {
            window: shape,
            hop,
            input: vec![0.0; size],
            output: vec![0.0; size],
            position: 0,
            until_frame: hop,
            frame: vec![0.0; size],
            spectrum: fft.make_spectrum(),
            scale: if energy > 0.0 {
                hop as f32 / energy
            } else {
                0.0
            },
            fft,
        }
    }

    /// Samples per frame.
    pub fn size(&self) -> usize {
        self.fft.size()
    }

    /// Samples between frames.
    pub fn hop(&self) -> usize {
        self.hop
    }

    /// Bins per spectrum: `size / 2 + 1`. Bin `k` is `k * sample_rate / size` Hz.
    pub fn bins(&self) -> usize {
        self.fft.bins()
    }

    /// Delay from input to output, in samples.
    pub fn latency(&self) -> u32 {
        self.size() as u32
    }

    /// Runs `samples` through the STFT in place (any block size); `frame` sees each
    /// frame's spectrum and may modify it.
    pub fn process_block(&mut self, samples: &mut [f32], mut frame: impl FnMut(&mut [Complex32])) {
        let size = self.size();
        for sample in samples {
            let output = self.output[self.position];
            self.output[self.position] = 0.0;
            self.input[self.position] = *sample;
            *sample = output;
            self.position = (self.position + 1) % size;
            self.until_frame -= 1;
            if self.until_frame == 0 {
                self.until_frame = self.hop;
                self.run_frame(&mut frame);
            }
        }
    }

    fn run_frame(&mut self, callback: &mut impl FnMut(&mut [Complex32])) {
        helper::windowed_frame(&mut self.frame, &self.input, self.position, &self.window);
        self.fft.forward(&self.frame, &mut self.spectrum);
        callback(&mut self.spectrum);
        self.fft.inverse(&self.spectrum, &mut self.frame);
        helper::overlap_add(
            &mut self.output,
            self.position,
            &self.frame,
            &self.window,
            self.scale,
        );
    }

    /// Clears the input history and the pending output.
    pub fn reset(&mut self) {
        self.input.fill(0.0);
        self.output.fill(0.0);
        self.position = 0;
        self.until_frame = self.hop;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn complex_fft_round_trips_and_finds_a_complex_tone() {
        let size = 64;
        let mut fft = ComplexFft::new(size);
        // e^{i·2π·5n/N} puts everything in bin 5 (and nothing in bin N-5).
        let tone: Vec<Complex32> = (0..size)
            .map(|n| {
                Complex32::from_polar(1.0, std::f32::consts::TAU * 5.0 * n as f32 / size as f32)
            })
            .collect();
        let mut data = tone.clone();
        assert!(fft.forward(&mut data));
        assert!((data[5].norm() - size as f32).abs() < 1e-3);
        assert!(data[size - 5].norm() < 1e-3);
        assert!(fft.inverse(&mut data));
        for (a, b) in data.iter().zip(&tone) {
            assert!((a - b).norm() < 1e-5);
        }
        assert!(!fft.forward(&mut data[..10]));
        // Frequency-only transform of a real sine: amplitude a on bin k reads a·N/2.
        let mut real = Fft::new(size);
        let sine: Vec<f32> = (0..size)
            .map(|n| 0.5 * (std::f32::consts::TAU * 3.0 * n as f32 / size as f32).sin())
            .collect();
        let mut magnitudes = vec![0.0; real.bins()];
        real.forward_magnitudes(&sine, &mut magnitudes);
        assert!((magnitudes[3] - 0.5 * size as f32 / 2.0).abs() < 1e-3);
        assert!(magnitudes[4] < 1e-3);
    }

    #[test]
    fn fft_round_trip_and_sine_bin() {
        let mut fft = Fft::new(256);
        let input: Vec<f32> = (0..256)
            .map(|n| (TAU * 8.0 * n as f32 / 256.0).sin())
            .collect();
        let mut spectrum = fft.make_spectrum();
        fft.forward(&input, &mut spectrum);
        let mut mags = vec![0.0; fft.bins()];
        magnitudes(&spectrum, &mut mags);
        assert!((mags[8] - 128.0).abs() < 1e-2, "{}", mags[8]);
        assert!(mags[7] < 1e-2 && mags[9] < 1e-2);
        let mut back = vec![0.0; 256];
        fft.inverse(&spectrum, &mut back);
        for (a, b) in input.iter().zip(&back) {
            assert!((a - b).abs() < 1e-5);
        }
    }

    #[test]
    fn stft_passes_the_signal_through_delayed_by_its_latency() {
        for hop in [256, 128] {
            let mut stft = Stft::new(1_024, hop, Window::Hann);
            let input: Vec<f32> = (0..10_000)
                .map(|n| ((n * 7919) % 101) as f32 / 101.0 - 0.5)
                .collect();
            let mut output = input.clone();
            let mut frames = 0;
            for block in output.chunks_mut(300) {
                stft.process_block(block, |_| frames += 1);
            }
            assert_eq!(frames, 10_000 / hop);
            let latency = stft.latency() as usize;
            for n in 2_048..10_000 {
                assert!(
                    (output[n] - input[n - latency]).abs() < 1e-4,
                    "hop {hop}, sample {n}"
                );
            }
        }
    }

    #[test]
    fn stft_spectral_changes_reach_the_output() {
        let mut stft = Stft::new(512, 128, Window::Hann);
        let mut block: Vec<f32> = (0..8_192).map(|n| (n as f32 * 0.3).sin()).collect();
        stft.process_block(&mut block, |spectrum| {
            spectrum.fill(Complex32::new(0.0, 0.0))
        });
        assert!(block.iter().all(|x| x.abs() < 1e-6));
    }
}
