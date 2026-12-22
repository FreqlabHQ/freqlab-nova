//! [`StftHelper`]: a short-time Fourier transform over every channel at once, with zero
//! padding, a sidechain and an analysis-only form.

use super::{Complex32, Fft};
use crate::window::Window;

/// Smallest frame [`StftHelper::set_size`] takes.
const MIN_SIZE: usize = 16;

/// Short-time Fourier transform over several channels at once, with overlap-add
/// resynthesis. Every `hop` samples each channel's last `size` samples are windowed,
/// followed by `size × padding` zeros, transformed and handed to the callback with the
/// channel's index. The spectrum it leaves is transformed back and overlap-added into the
/// output, which is the input delayed by [`latency`](Self::latency) (`size` samples) when
/// the spectra are left alone.
///
/// - **Zero padding** (`padding` > 0): the FFT is `(1 + padding) × size` long, so a
///   spectral filter's impulse response can ring past the frame without wrapping around.
///   The window is applied once, before the FFT (a synthesis window would cut the
///   ringing off), so use a window that overlap-adds to a constant by itself: Hann at
///   `hop = size / 2` or `size / 4`.
///   Without padding the window is applied before and after (Hann at `size / 4`).
/// - **Sidechain** ([`process_sidechain`](Self::process_sidechain)): the sidechain
///   channels' spectra, from the same frames, sit beside each main channel's in the
///   callback.
/// - **Analysis only** ([`analyze`](Self::analyze)): the spectra of the input, audio
///   untouched and no latency.
///
/// [`set_size`](Self::set_size) changes the frame size (a power of two up to the
/// `max_size` given to `new`) and hop without allocating: the FFTs for every size are
/// planned in `new`. Processing never allocates.
pub struct StftHelper {
    /// One FFT per power-of-two frame size from `MIN_SIZE` to the largest, each
    /// `(1 + padding) × size` long.
    ffts: Vec<Fft>,
    /// Index into `ffts` of the current size.
    current: usize,
    size: usize,
    hop: usize,
    padding: usize,
    window_shape: Window,
    window: Vec<f32>,
    /// Per main channel: the last `size` inputs (a ring) and `fft_size` of output.
    inputs: Vec<Vec<f32>>,
    outputs: Vec<Vec<f32>>,
    /// Per sidechain channel: the last `size` inputs.
    sidechain_inputs: Vec<Vec<f32>>,
    /// Spectra of the sidechain channels at the current frame, one after another.
    sidechain_spectra: Vec<Complex32>,
    input_position: usize,
    output_position: usize,
    until_frame: usize,
    frame: Vec<f32>,
    spectrum: Vec<Complex32>,
    scale: f32,
}

impl std::fmt::Debug for StftHelper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StftHelper")
            .field("channels", &self.inputs.len())
            .field("sidechain_channels", &self.sidechain_inputs.len())
            .field("size", &self.size)
            .field("hop", &self.hop)
            .field("padding", &self.padding)
            .finish()
    }
}

/// The sidechain spectra of one frame, for [`StftHelper::process_sidechain`]'s callback.
#[derive(Debug, Clone, Copy)]
pub struct SidechainSpectra<'a> {
    spectra: &'a [Complex32],
    bins: usize,
}

impl<'a> SidechainSpectra<'a> {
    /// Sidechain channels.
    pub fn len(&self) -> usize {
        self.spectra.len().checked_div(self.bins).unwrap_or(0)
    }

    /// True without sidechain channels.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Channel `channel`'s spectrum (`bins` long), or an empty slice past the last one.
    pub fn channel(&self, channel: usize) -> &'a [Complex32] {
        self.spectra
            .get(channel * self.bins..(channel + 1) * self.bins)
            .unwrap_or(&[])
    }
}

impl StftHelper {
    /// `channels` main channels and `sidechain_channels` (0 if none), frames of up to
    /// `max_size` samples (a power of two, 16 at least; others round up), starting at
    /// `max_size` with a hop of `hop`, `padding` frames of zeros after each (0 to 7),
    /// `window` applied as described on the type. Allocates.
    pub fn new(
        channels: usize,
        sidechain_channels: usize,
        max_size: usize,
        hop: usize,
        padding: usize,
        window: Window,
    ) -> Self {
        let max_size = max_size.clamp(MIN_SIZE, 1 << 20).next_power_of_two();
        let padding = padding.min(7);
        let mut ffts = Vec::new();
        let mut size = MIN_SIZE;
        while size <= max_size {
            ffts.push(Fft::new(size * (1 + padding)));
            size *= 2;
        }
        let max_fft = max_size * (1 + padding);
        let bins = max_fft / 2 + 1;
        let mut helper = Self {
            current: ffts.len() - 1,
            ffts,
            size: max_size,
            hop: 1,
            padding,
            window_shape: window,
            window: vec![0.0; max_size],
            inputs: vec![vec![0.0; max_size]; channels],
            outputs: vec![vec![0.0; max_fft]; channels],
            sidechain_inputs: vec![vec![0.0; max_size]; sidechain_channels],
            sidechain_spectra: vec![Complex32::new(0.0, 0.0); bins * sidechain_channels],
            input_position: 0,
            output_position: 0,
            until_frame: 1,
            frame: vec![0.0; max_fft],
            spectrum: vec![Complex32::new(0.0, 0.0); bins],
            scale: 0.0,
        };
        helper.set_size(max_size, hop);
        helper
    }

    /// Frame size and hop: `size` rounds up to a power of two and is clamped to
    /// 16..=`max_size`; `hop` to 1..=`size`. Clears the state. Doesn't allocate.
    pub fn set_size(&mut self, size: usize, hop: usize) {
        let largest = MIN_SIZE << (self.ffts.len() - 1);
        let size = size.clamp(MIN_SIZE, largest).next_power_of_two();
        self.current = (size / MIN_SIZE).trailing_zeros() as usize;
        self.size = size;
        self.hop = hop.clamp(1, size);
        self.set_window(self.window_shape);
    }

    /// Changes the window (periodic form) without allocating; clears the state.
    pub fn set_window(&mut self, window: Window) {
        self.window_shape = window;
        let shape = &mut self.window[..self.size];
        window.fill_periodic(shape);
        // Overlap-adding hop-spaced windows sums to (Σ w) / hop with the window applied
        // once, (Σ w²) / hop with it applied twice.
        let gain: f32 = if self.padding > 0 {
            shape.iter().sum()
        } else {
            shape.iter().map(|w| w * w).sum()
        };
        self.scale = if gain > 0.0 {
            self.hop as f32 / gain
        } else {
            0.0
        };
        self.reset();
    }

    /// Samples per frame, before padding.
    pub fn size(&self) -> usize {
        self.size
    }

    /// Samples between frames.
    pub fn hop(&self) -> usize {
        self.hop
    }

    /// The FFT length: `size × (1 + padding)`.
    pub fn fft_size(&self) -> usize {
        self.size * (1 + self.padding)
    }

    /// Bins per spectrum: `fft_size / 2 + 1`. Bin `k` is `k * sample_rate / fft_size` Hz.
    pub fn bins(&self) -> usize {
        self.fft_size() / 2 + 1
    }

    /// Main channels.
    pub fn channel_count(&self) -> usize {
        self.inputs.len()
    }

    /// Sidechain channels.
    pub fn sidechain_channel_count(&self) -> usize {
        self.sidechain_inputs.len()
    }

    /// Delay from input to output of [`process_channels`](Self::process_channels), in
    /// samples (`size`): report it to the host.
    pub fn latency(&self) -> u32 {
        self.size as u32
    }

    /// Runs every channel through the STFT in place (one slice per main channel, as
    /// many frames as the shortest holds; channels past `channels()` are left alone).
    /// `frame(channel, spectrum)` sees each channel's spectrum of each frame and may
    /// change it. `[audio-thread]`
    pub fn process_channels<C: AsMut<[f32]>>(
        &mut self,
        channels: &mut [C],
        mut frame: impl FnMut(usize, &mut [Complex32]),
    ) {
        self.run(channels, &[] as &[&[f32]], |channel, spectrum, _| {
            frame(channel, spectrum)
        });
    }

    /// [`process_channels`](Self::process_channels) with a sidechain: `sidechain` holds one
    /// slice per sidechain channel (as many frames as the main block; missing ones are
    /// silent), and `frame(channel, spectrum, sidechain)` gets the sidechain spectra of the
    /// same frame beside each main channel's. `[audio-thread]`
    pub fn process_sidechain<C: AsMut<[f32]>, S: AsRef<[f32]>>(
        &mut self,
        channels: &mut [C],
        sidechain: &[S],
        frame: impl FnMut(usize, &mut [Complex32], SidechainSpectra<'_>),
    ) {
        self.run(channels, sidechain, frame);
    }

    /// The spectra of `channels` (one slice per main channel), frame by frame, for
    /// analysis: `frame(channel, spectrum)` reads them; the audio isn't changed and
    /// nothing is delayed. Windowed once, whatever the padding. `[audio-thread]`
    pub fn analyze<C: AsRef<[f32]>>(
        &mut self,
        channels: &[C],
        mut frame: impl FnMut(usize, &[Complex32]),
    ) {
        let frames = channels
            .iter()
            .map(|channel| channel.as_ref().len())
            .min()
            .unwrap_or(0);
        let count = channels.len().min(self.inputs.len());
        let mut done = 0;
        while done < frames {
            let step = self.until_frame.min(frames - done);
            for (input, channel) in self.inputs.iter_mut().zip(&channels[..count]) {
                push_ring(
                    &mut input[..self.size],
                    self.input_position,
                    &channel.as_ref()[done..done + step],
                );
            }
            self.input_position = (self.input_position + step) % self.size;
            self.until_frame -= step;
            done += step;
            if self.until_frame == 0 {
                self.until_frame = self.hop;
                let fft = &mut self.ffts[self.current];
                for (channel, input) in self.inputs.iter().enumerate() {
                    windowed_frame(
                        &mut self.frame[..fft.size()],
                        &input[..self.size],
                        self.input_position,
                        &self.window[..self.size],
                    );
                    fft.forward(&self.frame[..fft.size()], &mut self.spectrum[..fft.bins()]);
                    frame(channel, &self.spectrum[..fft.bins()]);
                }
            }
        }
    }

    fn run<C: AsMut<[f32]>, S: AsRef<[f32]>>(
        &mut self,
        channels: &mut [C],
        sidechain: &[S],
        mut frame: impl FnMut(usize, &mut [Complex32], SidechainSpectra<'_>),
    ) {
        let frames = channels
            .iter_mut()
            .map(|channel| channel.as_mut().len())
            .min()
            .unwrap_or(0);
        let count = channels.len().min(self.inputs.len());
        let fft_size = self.fft_size();
        let mut done = 0;
        while done < frames {
            let step = self.until_frame.min(frames - done);
            let rings = self.inputs.iter_mut().zip(&mut self.outputs);
            for (channel, (input, output)) in channels[..count].iter_mut().zip(rings) {
                let samples = &mut channel.as_mut()[done..done + step];
                push_ring(&mut input[..self.size], self.input_position, samples);
                // Read the output ring and clear what was read.
                let output = &mut output[..fft_size];
                for (k, sample) in samples.iter_mut().enumerate() {
                    let slot = (self.output_position + k) % fft_size;
                    *sample = output[slot];
                    output[slot] = 0.0;
                }
            }
            for (s, input) in self.sidechain_inputs.iter_mut().enumerate() {
                match sidechain
                    .get(s)
                    .and_then(|channel| channel.as_ref().get(done..done + step))
                {
                    Some(samples) => {
                        push_ring(&mut input[..self.size], self.input_position, samples)
                    }
                    None => push_silence(&mut input[..self.size], self.input_position, step),
                }
            }
            self.input_position = (self.input_position + step) % self.size;
            self.output_position = (self.output_position + step) % fft_size;
            self.until_frame -= step;
            done += step;
            if self.until_frame == 0 {
                self.until_frame = self.hop;
                self.run_frame(&mut frame);
            }
        }
    }

    fn run_frame(&mut self, frame: &mut impl FnMut(usize, &mut [Complex32], SidechainSpectra<'_>)) {
        let size = self.size;
        let fft = &mut self.ffts[self.current];
        let (fft_size, bins) = (fft.size(), fft.bins());
        let window = &self.window[..size];
        for (s, input) in self.sidechain_inputs.iter().enumerate() {
            windowed_frame(
                &mut self.frame[..fft_size],
                &input[..size],
                self.input_position,
                window,
            );
            fft.forward(
                &self.frame[..fft_size],
                &mut self.sidechain_spectra[s * bins..(s + 1) * bins],
            );
        }
        let sidechain = SidechainSpectra {
            spectra: &self.sidechain_spectra[..bins * self.sidechain_inputs.len()],
            bins,
        };
        for (channel, (input, output)) in self.inputs.iter().zip(&mut self.outputs).enumerate() {
            windowed_frame(
                &mut self.frame[..fft_size],
                &input[..size],
                self.input_position,
                window,
            );
            fft.forward(&self.frame[..fft_size], &mut self.spectrum[..bins]);
            frame(channel, &mut self.spectrum[..bins], sidechain);
            fft.inverse(&self.spectrum[..bins], &mut self.frame[..fft_size]);
            let output = &mut output[..fft_size];
            if self.padding == 0 {
                overlap_add(
                    output,
                    self.output_position,
                    &self.frame[..size],
                    window,
                    self.scale,
                );
            } else {
                for (i, x) in self.frame[..fft_size].iter().enumerate() {
                    output[(self.output_position + i) % fft_size] += x * self.scale;
                }
            }
        }
    }

    /// Clears every channel's history and output.
    pub fn reset(&mut self) {
        for buffer in self
            .inputs
            .iter_mut()
            .chain(&mut self.outputs)
            .chain(&mut self.sidechain_inputs)
        {
            buffer.fill(0.0);
        }
        self.input_position = 0;
        self.output_position = 0;
        self.until_frame = self.hop;
    }
}

/// Writes `samples` into `ring` from `position` on, wrapping.
fn push_ring(ring: &mut [f32], position: usize, samples: &[f32]) {
    for (k, &sample) in samples.iter().enumerate() {
        ring[(position + k) % ring.len()] = sample;
    }
}

fn push_silence(ring: &mut [f32], position: usize, count: usize) {
    for k in 0..count {
        ring[(position + k) % ring.len()] = 0.0;
    }
}

/// Adds `frame`, windowed and scaled, into `ring` from `position` on, wrapping.
pub(super) fn overlap_add(
    ring: &mut [f32],
    position: usize,
    frame: &[f32],
    window: &[f32],
    scale: f32,
) {
    let len = ring.len();
    for (i, (x, w)) in frame.iter().zip(window).enumerate() {
        ring[(position + i) % len] += x * w * scale;
    }
}

/// The ring's samples oldest first (from `position` around), windowed, then zeros to
/// the end of `frame`.
pub(super) fn windowed_frame(frame: &mut [f32], ring: &[f32], position: usize, window: &[f32]) {
    let (newer, older) = ring.split_at(position);
    let size = ring.len();
    frame[..older.len()].copy_from_slice(older);
    frame[older.len()..size].copy_from_slice(newer);
    for (x, w) in frame[..size].iter_mut().zip(window) {
        *x *= w;
    }
    frame[size..].fill(0.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(len: usize, seed: usize) -> Vec<f32> {
        (0..len)
            .map(|n| (((n + seed) * 7919) % 101) as f32 / 101.0 - 0.5)
            .collect()
    }

    #[test]
    fn every_channel_passes_through_delayed_by_the_latency_with_or_without_padding() {
        for (padding, hop) in [(0, 128), (0, 64), (1, 256), (1, 128), (3, 128)] {
            let mut stft = StftHelper::new(3, 0, 512, hop, padding, Window::Hann);
            let inputs: Vec<Vec<f32>> = (0..3).map(|c| noise(8_000, c * 13)).collect();
            let mut outputs = inputs.clone();
            let mut seen = [0usize; 3];
            // Uneven blocks.
            let mut start = 0;
            for size in [100, 1, 333, 512, 7].iter().cycle() {
                if start >= 8_000 {
                    break;
                }
                let end = (start + size).min(8_000);
                let mut block: Vec<&mut [f32]> =
                    outputs.iter_mut().map(|c| &mut c[start..end]).collect();
                stft.process_channels(&mut block, |channel, spectrum| {
                    assert_eq!(spectrum.len(), 512 * (1 + padding) / 2 + 1);
                    seen[channel] += 1;
                });
                start = end;
            }
            assert_eq!(seen, [8_000 / hop; 3], "padding {padding}, hop {hop}");
            let latency = stft.latency() as usize;
            for c in 0..3 {
                for n in 2_048..8_000 {
                    assert!(
                        (outputs[c][n] - inputs[c][n - latency]).abs() < 1e-4,
                        "padding {padding}, hop {hop}, channel {c}, sample {n}"
                    );
                }
            }
        }
    }

    #[test]
    fn padding_keeps_a_long_filter_from_wrapping_around() {
        // A spectral delay of 200 samples (a linear phase ramp) on a 256-sample frame:
        // with 1x padding the delayed frame fits in the 512-sample FFT, so the output is
        // the input 256 + 200 samples late; without padding it would wrap around.
        let delay = 200.0_f32;
        let mut stft = StftHelper::new(1, 0, 256, 128, 1, Window::Hann);
        let fft_size = stft.fft_size() as f32;
        let input = noise(6_000, 5);
        let mut output = input.clone();
        stft.process_channels(&mut [&mut output[..]], |_, spectrum| {
            for (k, bin) in spectrum.iter_mut().enumerate() {
                *bin *= Complex32::from_polar(
                    1.0,
                    -std::f32::consts::TAU * k as f32 * delay / fft_size,
                );
            }
        });
        let total = stft.latency() as usize + delay as usize;
        for n in 2_000..6_000 {
            assert!((output[n] - input[n - total]).abs() < 1e-3, "sample {n}");
        }
    }

    #[test]
    fn sidechain_spectra_come_with_every_main_channel() {
        // Spectral gating: each main bin is kept only where the sidechain has energy.
        let mut stft = StftHelper::new(2, 1, 256, 64, 0, Window::Hann);
        let main: Vec<Vec<f32>> = (0..2).map(|c| noise(4_096, c)).collect();
        let mut out = main.clone();
        let silent_sidechain = vec![0.0_f32; 4_096];
        let mut calls = 0;
        stft.process_sidechain(
            &mut out,
            &[&silent_sidechain],
            |channel, spectrum, sidechain| {
                assert!(channel < 2);
                assert_eq!(sidechain.len(), 1);
                assert!(sidechain.channel(1).is_empty());
                for (bin, key) in spectrum.iter_mut().zip(sidechain.channel(0)) {
                    if key.norm() < 1e-6 {
                        *bin = Complex32::new(0.0, 0.0);
                    }
                }
                calls += 1;
            },
        );
        assert_eq!(calls, 2 * 4_096 / 64);
        assert!(out.iter().flatten().all(|x| x.abs() < 1e-6));
        // A loud sidechain lets everything through; a missing one counts as silence.
        stft.reset();
        let loud = noise(4_096, 99);
        let mut out = main.clone();
        stft.process_sidechain(&mut out, &[&loud], |_, spectrum, sidechain| {
            for (bin, key) in spectrum.iter_mut().zip(sidechain.channel(0)) {
                if key.norm() < 1e-9 {
                    *bin = Complex32::new(0.0, 0.0);
                }
            }
        });
        for n in 1_024..4_096 {
            assert!((out[0][n] - main[0][n - 256]).abs() < 1e-3);
        }
        stft.reset();
        let mut out = main;
        stft.process_sidechain(&mut out, &[] as &[&[f32]], |_, _, sidechain| {
            assert!(sidechain.channel(0).iter().all(|bin| bin.norm() == 0.0));
        });
    }

    #[test]
    fn analysis_leaves_the_audio_alone_and_finds_the_tone() {
        let mut stft = StftHelper::new(2, 0, 1_024, 512, 0, Window::Hann);
        let rate = 48_000.0;
        // Bin 64 of 1024 at 48 kHz: 3 kHz.
        let tone: Vec<f32> = (0..8_192)
            .map(|n| (std::f32::consts::TAU * 3_000.0 * n as f32 / rate).sin())
            .collect();
        let silence = vec![0.0_f32; 8_192];
        let before = tone.clone();
        let mut frames = [0usize; 2];
        stft.analyze(&[&tone, &silence], |channel, spectrum| {
            frames[channel] += 1;
            let loudest = (0..spectrum.len())
                .max_by(|&a, &b| spectrum[a].norm().total_cmp(&spectrum[b].norm()))
                .unwrap_or(0);
            if channel == 0 && frames[0] > 2 {
                assert_eq!(loudest, 64);
            }
            if channel == 1 {
                assert!(spectrum.iter().all(|bin| bin.norm() == 0.0));
            }
        });
        assert_eq!(frames, [16, 16]);
        assert_eq!(tone, before);
    }

    #[test]
    fn sizes_change_without_reallocating_and_odd_arguments_are_clamped() {
        let mut stft = StftHelper::new(1, 0, 1_000, 0, 99, Window::Hann);
        assert_eq!(
            (stft.size(), stft.hop(), stft.fft_size()),
            (1_024, 1, 8_192)
        );
        stft.set_size(100, 32);
        assert_eq!(
            (stft.size(), stft.hop(), stft.bins()),
            (128, 32, 128 * 8 / 2 + 1)
        );
        stft.set_size(1, 1_000);
        assert_eq!((stft.size(), stft.hop()), (16, 16));
        stft.set_size(1 << 30, 256);
        assert_eq!(stft.size(), 1_024);
        stft.set_window(Window::Rectangular);
        // More channels than the helper has: the rest are left alone.
        let mut extra = [vec![0.5_f32; 64], vec![0.25; 64]];
        stft.process_channels(&mut extra, |_, _| {});
        assert!(extra[1].iter().all(|&x| x == 0.25));
        let mut none: [Vec<f32>; 0] = [];
        stft.process_channels(&mut none, |_, _| {});
        assert_eq!(stft.channel_count(), 1);
        assert_eq!(stft.sidechain_channel_count(), 0);
    }
}
