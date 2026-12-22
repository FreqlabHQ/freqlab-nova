//! Wavetable synthesis from a user's single-cycle waveform. [`Wavetable::new`] builds
//! band-limited copies of the cycle, one per octave (mip levels, by FFT: the cycle's
//! spectrum with the harmonics above each level's limit removed), and
//! [`WavetableOscillator`] plays one at any pitch, interpolating linearly within a table
//! and crossfading between the two levels around its pitch so nothing aliases and the
//! brightness changes smoothly as the pitch sweeps.
//!
//! A table is built once (it allocates and runs FFTs: `Dsp::new` or a task) and shared by
//! any number of oscillators (voices), which only keep a phase.

use realfft::RealFftPlanner;
use realfft::num_complex::Complex32;

/// Samples per mip level unless chosen ([`Wavetable::with_size`]).
pub const DEFAULT_TABLE_SIZE: usize = 2_048;

/// Band-limited versions of one single-cycle waveform.
#[derive(Debug, Clone)]
pub struct Wavetable {
    /// `log2(size)`.
    bits: u32,
    size: usize,
    /// Level `m` holds harmonics up to `size / 2 >> m`, plus one guard sample (a copy of
    /// the first) so interpolation never wraps.
    levels: Vec<Vec<f32>>,
}

impl Wavetable {
    /// `cycle`: one period of the waveform, any length. An empty cycle gives silence.
    pub fn new(cycle: &[f32]) -> Self {
        Self::with_size(cycle, DEFAULT_TABLE_SIZE)
    }

    /// `size` samples per level (a power of two, 64 or more; larger keeps more of a
    /// long cycle's harmonics at low pitches).
    #[expect(
        clippy::expect_used,
        clippy::missing_panics_doc,
        reason = "the transforms only fail on buffers of the wrong length, and their plans made these"
    )]
    pub fn with_size(cycle: &[f32], size: usize) -> Self {
        let size = size.max(64).next_power_of_two();
        let bits = size.trailing_zeros();
        let mut planner = RealFftPlanner::<f32>::new();
        // The cycle's harmonics (bin h is harmonic h).
        let length = cycle.len().max(1);
        let mut input = vec![0.0; length];
        input[..cycle.len()].copy_from_slice(cycle);
        let forward = planner.plan_fft_forward(length);
        let mut harmonics = forward.make_output_vec();
        forward
            .process(&mut input, &mut harmonics)
            .expect("buffers sized by the plan");
        // A harmonic is usable if the cycle actually resolves it (below its own Nyquist).
        let available = (length - 1) / 2;
        let inverse = planner.plan_fft_inverse(size);
        let mut spectrum = inverse.make_input_vec();
        let mut output = inverse.make_output_vec();
        let levels = (0..bits)
            .map(|m| {
                let limit = ((size / 2) >> m).min(size / 2 - 1).min(available);
                spectrum.fill(Complex32::new(0.0, 0.0));
                for (bin, harmonic) in spectrum.iter_mut().zip(&harmonics).take(limit + 1) {
                    *bin = harmonic / length as f32;
                }
                spectrum[0].im = 0.0;
                inverse
                    .process(&mut spectrum, &mut output)
                    .expect("buffers sized by the plan, DC and Nyquist real");
                let mut table = Vec::with_capacity(size + 1);
                table.extend_from_slice(&output);
                table.push(output[0]);
                table
            })
            .collect();
        Self { bits, size, levels }
    }

    /// Samples per level.
    pub fn size(&self) -> usize {
        self.size
    }

    /// Mip levels: one per octave, the last a pure fundamental.
    pub fn levels(&self) -> usize {
        self.levels.len()
    }

    /// Level `level` at `phase` (0..1), linearly interpolated.
    #[inline]
    pub fn read(&self, level: usize, phase: f32) -> f32 {
        let phase = if phase.is_finite() {
            phase.rem_euclid(1.0)
        } else {
            0.0
        };
        self.read_wrapped(level.min(self.levels.len() - 1), phase)
    }

    /// [`read`](Self::read) for a `level` that exists and a `phase` already in 0..=1,
    /// which the oscillator guarantees without a division per read.
    #[inline]
    fn read_wrapped(&self, level: usize, phase: f32) -> f32 {
        let table = &self.levels[level];
        let position = phase * self.size as f32;
        let index = (position as usize).min(self.size - 1);
        let fraction = position - index as f32;
        let (a, b) = (table[index], table[index + 1]);
        a + (b - a) * fraction
    }
}

/// Plays a [`Wavetable`] (passed to each call, so voices share one table).
#[derive(Debug, Clone, Copy)]
pub struct WavetableOscillator {
    phase: f32,
    dt: f32,
    /// `log2(dt)`: with the table's size it picks the mip levels without a per-sample log.
    octave: f32,
}

impl Default for WavetableOscillator {
    fn default() -> Self {
        Self::new()
    }
}

impl WavetableOscillator {
    /// Silent (0 Hz) until [`set_frequency`](Self::set_frequency).
    pub fn new() -> Self {
        Self {
            phase: 0.0,
            dt: 0.0,
            octave: f32::NEG_INFINITY,
        }
    }

    /// Cheap (one `log2`), so it can follow pitch modulation per sample. 0 Hz ..=
    /// Nyquist; a NaN frequency or an unusable sample rate (0, NaN, before activation)
    /// stops the oscillator.
    #[inline]
    pub fn set_frequency(&mut self, hz: f32, sample_rate: f64) {
        self.dt = crate::osc::phase_step(hz, sample_rate) as f32;
        self.octave = self.dt.log2();
    }

    /// Phase in 0..1 (hard sync, or a fixed start phase per note).
    pub fn set_phase(&mut self, phase: f32) {
        self.phase = if phase.is_finite() {
            phase.rem_euclid(1.0)
        } else {
            0.0
        };
    }

    /// The phase in 0..1.
    pub fn phase(&self) -> f32 {
        self.phase
    }

    /// The next sample of `table`, from the mip levels that hold no harmonics above
    /// Nyquist at the current pitch.
    #[inline]
    pub fn next_sample(&mut self, table: &Wavetable) -> f32 {
        // Level m holds harmonics up to size / 2^(m+1): alias-free when
        // m >= log2(size · dt). Blend the two alias-free levels around that point,
        // weighted so the mix is continuous as the pitch crosses an octave.
        let ideal = table.bits as f32 + self.octave;
        let last = table.levels() - 1;
        let ceiling = ideal.ceil();
        let (level, blend) = if ceiling < 0.0 {
            (0, 0.0)
        } else if ceiling as usize >= last {
            (last, 0.0)
        } else {
            (ceiling as usize, (ideal - ceiling + 1.0).clamp(0.0, 1.0))
        };
        let a = table.read_wrapped(level, self.phase);
        let out = if blend > 0.0 {
            a + (table.read_wrapped(level + 1, self.phase) - a) * blend
        } else {
            a
        };
        self.phase += self.dt;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        out
    }

    /// Fills `out` with the next samples of `table`.
    pub fn fill(&mut self, table: &Wavetable, out: &mut [f32]) {
        for sample in out {
            *sample = self.next_sample(table);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::Window;

    const SR: f64 = 48_000.0;

    fn saw_cycle() -> Vec<f32> {
        (0..2_048).map(|n| 2.0 * n as f32 / 2_048.0 - 1.0).collect()
    }

    /// Fraction of the energy that isn't within a few bins of a harmonic of `f0`
    /// (1 Hz bins over one second, Blackman–Harris window).
    fn inharmonic_ratio(signal: &[f32], f0: f32) -> f32 {
        let mut windowed = Window::BlackmanHarris.generate(signal.len());
        for (w, x) in windowed.iter_mut().zip(signal) {
            *w *= x;
        }
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(windowed.len());
        let mut spectrum = fft.make_output_vec();
        fft.process(&mut windowed, &mut spectrum).unwrap();
        let (mut total, mut stray) = (0.0_f64, 0.0_f64);
        for (bin, value) in spectrum.iter().enumerate().skip(1) {
            let energy = value.norm_sqr() as f64;
            total += energy;
            let harmonic = (bin as f32 / f0).round() * f0;
            if (bin as f32 - harmonic).abs() > 6.0 {
                stray += energy;
            }
        }
        (stray / total) as f32
    }

    #[test]
    fn pitch_is_correct() {
        let table = Wavetable::new(&saw_cycle());
        let mut osc = WavetableOscillator::new();
        osc.set_frequency(440.0, SR);
        let signal: Vec<f32> = (0..48_000).map(|_| osc.next_sample(&table)).collect();
        let mut crossings = 0;
        for pair in signal.windows(2) {
            if pair[0] < 0.0 && pair[1] >= 0.0 {
                crossings += 1;
            }
        }
        assert!((crossings - 440_i32).abs() <= 1, "{crossings}");
        assert!(signal.iter().all(|x| x.abs() < 1.2));
    }

    #[test]
    fn high_notes_do_not_alias() {
        let table = Wavetable::new(&saw_cycle());
        let f0 = 4_987.0;
        let mut osc = WavetableOscillator::new();
        osc.set_frequency(f0, SR);
        let signal: Vec<f32> = (0..48_000).map(|_| osc.next_sample(&table)).collect();
        let ratio = inharmonic_ratio(&signal, f0);
        assert!(ratio < 1e-6, "aliased energy {ratio}");
        // The measure does catch aliasing: a naive saw at the same pitch fails it.
        let naive: Vec<f32> = (0..48_000)
            .map(|n| 2.0 * (n as f32 * f0 / SR as f32).fract() - 1.0)
            .collect();
        assert!(inharmonic_ratio(&naive, f0) > 1e-3);
        // Sweeping across octaves stays finite and bounded.
        for n in 0..48_000 {
            osc.set_frequency(20.0 * (n as f32 / 4_000.0).exp2(), SR);
            assert!(osc.next_sample(&table).abs() < 1.5);
        }
    }

    #[test]
    fn levels_are_band_limited_copies() {
        let table = Wavetable::new(&saw_cycle());
        assert_eq!(table.levels(), 11);
        // The top level is the fundamental alone: a sine of the saw's first harmonic.
        let amplitude = (0..table.size())
            .map(|n| {
                table
                    .read(table.levels() - 1, n as f32 / table.size() as f32)
                    .abs()
            })
            .fold(0.0, f32::max);
        assert!(
            (amplitude - 2.0 / std::f32::consts::PI).abs() < 1e-3,
            "{amplitude}"
        );
        // A short cycle is resampled to the table size.
        let short = Wavetable::new(&[0.0, 1.0, 0.0, -1.0]);
        assert!((short.read(0, 0.25) - 1.0).abs() < 1e-4);
    }
}
