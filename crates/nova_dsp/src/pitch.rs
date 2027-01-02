//! Pitch and frequency: MIDI notes to hertz and back, frequencies spaced evenly on a log
//! scale for the x axis of a response curve, a pitch detector ([`PitchDetector`]), and pitch
//! shifters: an exact phase-vocoder one ([`SpectralPitchShifter`]) and a cheap low-latency
//! delay-line one ([`PitchShifter`]).

mod detect;
mod shift;
mod spectral;

pub use detect::{Pitch, PitchDetector};
pub use shift::PitchShifter;
pub use spectral::SpectralPitchShifter;

/// MIDI note to frequency, A4 (69) = 440 Hz. Fractional notes are fine.
#[inline]
pub fn note_to_hz(note: f32) -> f32 {
    440.0 * 2.0_f32.powf((note - 69.0) / 12.0)
}

/// Frequency to (fractional) MIDI note, the inverse of [`note_to_hz`]: 440 Hz is 69.
#[inline]
pub fn hz_to_note(hz: f32) -> f32 {
    69.0 + 12.0 * (hz.max(1e-6) / 440.0).log2()
}

/// `count` frequencies spaced evenly on a log scale from `low` to `high` (both included):
/// the x axis of a response curve or spectrum drawing.
/// `log_frequencies(256, 20.0, 20_000.0).map(|f| gain_to_db(eq.magnitude(f, rate)))` is a
/// curve ready to plot.
pub fn log_frequencies(count: usize, low: f32, high: f32) -> impl Iterator<Item = f32> {
    let (low, high) = (low.max(1e-3) as f64, high.max(1e-3) as f64);
    let ratio = (high / low).ln();
    let last = count.saturating_sub(1).max(1) as f64;
    (0..count).map(move |index| (low * (ratio * index as f64 / last).exp()) as f32)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(crate) fn sine(hz: f32, rate: f32, length: usize) -> Vec<f32> {
        (0..length)
            .map(|n| (n as f32 * hz / rate * std::f32::consts::TAU).sin())
            .collect()
    }

    /// The frequency from `low` to `high` (1 Hz steps) with the most energy in `signal`.
    pub(crate) fn strongest(signal: &[f32], rate: f32, low: f32, high: f32) -> f32 {
        let power = |hz: f32| {
            let (mut re, mut im) = (0.0f64, 0.0f64);
            for (n, x) in signal.iter().enumerate() {
                let angle = f64::from(std::f32::consts::TAU * hz / rate) * n as f64;
                re += f64::from(*x) * angle.cos();
                im -= f64::from(*x) * angle.sin();
            }
            re * re + im * im
        };
        let mut best = (low, 0.0);
        let mut hz = low;
        while hz <= high {
            let energy = power(hz);
            if energy > best.1 {
                best = (hz, energy);
            }
            hz += 1.0;
        }
        best.0
    }

    #[test]
    fn notes_and_hertz_convert_both_ways() {
        assert!((note_to_hz(69.0) - 440.0).abs() < 1e-3);
        assert!((note_to_hz(57.0) - 220.0).abs() < 1e-3);
        assert!((hz_to_note(440.0) - 69.0).abs() < 1e-5);
        assert!((hz_to_note(261.6256) - 60.0).abs() < 1e-3);
        assert!((hz_to_note(note_to_hz(42.5)) - 42.5).abs() < 1e-4);
    }
}
