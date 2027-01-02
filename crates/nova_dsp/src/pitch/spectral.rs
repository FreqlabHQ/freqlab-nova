//! Phase-vocoder pitch shifting: each spectral component moved to its shifted frequency, its
//! phase kept continuous from frame to frame.

use crate::fft::{Complex32, Stft};
use crate::window::Window;

/// Shifts pitch without changing timing, by moving every frequency component of the short-time
/// spectrum to its shifted frequency with its phase kept continuous: a tone comes out at
/// exactly the shifted pitch, for pitch correction, harmonies and octave effects on tonal
/// material. Transients soften (each frame spreads them over its length). Mono; use one per
/// channel. Latency: one frame ([`latency`](Self::latency)). Allocates in `new` only.
///
/// For a cheap, low-latency shifter whose warble suits a shimmer reverb's tail, see
/// [`PitchShifter`](super::PitchShifter).
#[derive(Debug)]
pub struct SpectralPitchShifter {
    stft: Stft,
    vocoder: Vocoder,
}

#[derive(Debug)]
struct Vocoder {
    size: usize,
    hop: usize,
    ratio: f32,
    /// Each bin's phase in the last frame analysed.
    last_phase: Vec<f32>,
    /// Each output bin's running phase.
    sum_phase: Vec<f32>,
    /// The frame's components after the shift: magnitude and frequency (in bins).
    magnitude: Vec<f32>,
    frequency: Vec<f32>,
    /// The frame's analysed components before it.
    in_magnitude: Vec<f32>,
    in_frequency: Vec<f32>,
}

impl SpectralPitchShifter {
    /// Frames of `frame_size` samples (rounded to a power of two from 256 to 8192; 2048
    /// suits 44.1 and 48 kHz), four overlapping, at a ratio of 1.
    pub fn new(frame_size: usize) -> Self {
        let size = frame_size.clamp(256, 8192).next_power_of_two().min(8192);
        let hop = size / 4;
        let bins = size / 2 + 1;
        Self {
            stft: Stft::new(size, hop, Window::Hann),
            vocoder: Vocoder {
                size,
                hop,
                ratio: 1.0,
                last_phase: vec![0.0; bins],
                sum_phase: vec![0.0; bins],
                magnitude: vec![0.0; bins],
                frequency: vec![0.0; bins],
                in_magnitude: vec![0.0; bins],
                in_frequency: vec![0.0; bins],
            },
        }
    }

    /// The pitch ratio: 2 an octave up, 0.5 an octave down (clamped to 0.25 ..= 4). Takes
    /// effect from the next frame.
    pub fn set_ratio(&mut self, ratio: f32) {
        if ratio.is_finite() {
            self.vocoder.ratio = ratio.clamp(0.25, 4.0);
        }
    }

    /// The shift in semitones (12 an octave up).
    pub fn set_semitones(&mut self, semitones: f32) {
        self.set_ratio(2.0f32.powf(semitones / 12.0));
    }

    /// The samples the output lags the input by.
    pub fn latency(&self) -> u32 {
        self.stft.latency()
    }

    /// Shifts `samples` in place (any block size).
    pub fn process(&mut self, samples: &mut [f32]) {
        let vocoder = &mut self.vocoder;
        self.stft
            .process_block(samples, |spectrum| vocoder.frame(spectrum));
    }

    /// Clears the frames and phases.
    pub fn reset(&mut self) {
        self.stft.reset();
        self.vocoder.last_phase.fill(0.0);
        self.vocoder.sum_phase.fill(0.0);
    }
}

impl Vocoder {
    fn frame(&mut self, spectrum: &mut [Complex32]) {
        use std::f32::consts::{PI, TAU};
        let bins = spectrum.len().min(self.last_phase.len());
        let step = TAU * self.hop as f32 / self.size as f32;
        // Analysis: each bin's true frequency from how far its phase moved since the last
        // frame, beyond what the bin's own frequency accounts for.
        for (k, bin) in spectrum[..bins].iter().enumerate() {
            let (magnitude, phase) = bin.to_polar();
            let mut moved = phase - self.last_phase[k] - step * k as f32;
            self.last_phase[k] = phase;
            moved -= TAU * ((moved + PI) / TAU).floor();
            self.in_magnitude[k] = magnitude;
            self.in_frequency[k] = k as f32 + moved / step;
        }
        // The shift: each component to the bin of its new frequency.
        self.magnitude.fill(0.0);
        self.frequency.fill(0.0);
        for k in 0..bins {
            let target = (k as f32 * self.ratio).round() as usize;
            if target < bins && self.in_magnitude[k] > self.magnitude[target] {
                // The strongest component claims the bin (two landing on one would beat).
                self.magnitude[target] = self.in_magnitude[k];
                self.frequency[target] = self.in_frequency[k] * self.ratio;
            }
        }
        // Synthesis: each output bin's phase advanced by its component's frequency.
        for (k, bin) in spectrum[..bins].iter_mut().enumerate() {
            self.sum_phase[k] = (self.sum_phase[k] + step * self.frequency[k]).rem_euclid(TAU);
            *bin = Complex32::from_polar(self.magnitude[k], self.sum_phase[k]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{sine, strongest};
    use super::*;

    #[test]
    fn a_tone_comes_out_at_exactly_the_shifted_pitch() {
        for (semitones, expected) in [(12.0, 440.0), (-12.0, 110.0), (7.0, 329.63)] {
            let mut shifter = SpectralPitchShifter::new(2048);
            shifter.set_semitones(semitones);
            let mut signal = sine(220.0, 48_000.0, 48_000);
            shifter.process(&mut signal);
            let hz = strongest(&signal[24_000..], 48_000.0, expected * 0.8, expected * 1.25);
            let cents = 1200.0 * (hz / expected).log2();
            assert!(cents.abs() < 10.0, "{semitones} st: heard {hz} Hz");
        }
    }

    #[test]
    fn at_a_ratio_of_one_a_tone_passes_at_its_level_one_frame_late() {
        let mut shifter = SpectralPitchShifter::new(1024);
        let mut signal = sine(300.0, 48_000.0, 24_000);
        shifter.process(&mut signal);
        let peak = signal[12_000..]
            .iter()
            .fold(0.0f32, |peak, x| peak.max(x.abs()));
        assert!((0.9..=1.1).contains(&peak), "{peak}");
        assert_eq!(shifter.latency(), 1024);
    }
}
