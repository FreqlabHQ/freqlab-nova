//! Signal analysers. Each runs on the analysis worker thread, never on the audio thread.

use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{RealFftPlanner, RealToComplex};

use crate::SignalKind;
use crate::notes::NoteState;
use crate::tap::SignalTap;

/// The level an `fft` value of 0 stands for, in dBFS. Magnitudes map to 0..=1 between this
/// and `FFT_MAX_DB`.
pub const FFT_MIN_DB: f32 = -90.0;
/// The level an `fft` value of 1 stands for, in dBFS.
pub const FFT_MAX_DB: f32 = 0.0;
const FFT_MIN_FREQUENCY_HZ: f32 = 20.0;
/// RMS and peak frames cover at most this many of the newest samples.
const LEVEL_MAX_WINDOW: usize = 8192;

/// Where an analyser reads from.
pub(crate) enum AnalyzerInput<'a> {
    Tap(&'a SignalTap),
    Notes(&'a NoteState),
}

pub(crate) trait Analyzer: Send {
    /// Writes one frame's values into `out` and returns the sample position it ends at,
    /// or `None` when there's nothing new to report.
    fn analyze(&mut self, input: AnalyzerInput<'_>, out: &mut Vec<f32>) -> Option<u64>;
}

pub(crate) fn make_analyzer(kind: SignalKind, size: usize) -> Box<dyn Analyzer> {
    match kind {
        SignalKind::Peak => Box::new(LevelAnalyzer::new(LevelMode::Peak)),
        SignalKind::Rms => Box::new(LevelAnalyzer::new(LevelMode::Rms)),
        SignalKind::Waveform => Box::new(WaveformAnalyzer::new(size)),
        SignalKind::Fft => Box::new(FftAnalyzer::new(size)),
        SignalKind::Notes => Box::new(NotesAnalyzer::default()),
    }
}

#[derive(Clone, Copy)]
enum LevelMode {
    Peak,
    Rms,
}

/// Peak (max |x|) or RMS over every sample written since the previous frame.
struct LevelAnalyzer {
    mode: LevelMode,
    cursor: Option<u64>,
    scratch: Vec<f32>,
}

impl LevelAnalyzer {
    fn new(mode: LevelMode) -> Self {
        Self {
            mode,
            cursor: None,
            scratch: vec![0.0; LEVEL_MAX_WINDOW],
        }
    }
}

impl LevelAnalyzer {
    /// The frame for the samples up to `end`, a position the tap has reached. The audio
    /// thread may have written any amount since `end` was read: a window it has lapped is
    /// refused by the copy, so nothing here reads the tap's position again.
    fn analyze_until(&mut self, tap: &SignalTap, end: u64, out: &mut Vec<f32>) -> Option<u64> {
        let start = self
            .cursor
            .unwrap_or(end)
            .max(end.saturating_sub(LEVEL_MAX_WINDOW as u64));
        self.cursor = Some(end);
        let len = (end - start) as usize;
        if len == 0 {
            return None;
        }
        let window = &mut self.scratch[..len];
        if !tap.copy_range(start, window) {
            return None;
        }
        let value = match self.mode {
            LevelMode::Peak => window.iter().fold(0.0_f32, |peak, s| peak.max(s.abs())),
            LevelMode::Rms => (window.iter().map(|s| s * s).sum::<f32>() / len as f32).sqrt(),
        };
        out.clear();
        out.push(value);
        Some(end)
    }
}

impl Analyzer for LevelAnalyzer {
    fn analyze(&mut self, input: AnalyzerInput<'_>, out: &mut Vec<f32>) -> Option<u64> {
        let AnalyzerInput::Tap(tap) = input else {
            return None;
        };
        self.analyze_until(tap, tap.position(), out)
    }
}

/// The newest `points × 4` samples, reduced to `points` [min, max] pairs.
struct WaveformAnalyzer {
    window: Vec<f32>,
    last_end: u64,
}

impl WaveformAnalyzer {
    const SAMPLES_PER_POINT: usize = 4;

    fn new(points: usize) -> Self {
        let points = points.clamp(16, 2048);
        Self {
            window: vec![0.0; points * Self::SAMPLES_PER_POINT],
            last_end: 0,
        }
    }
}

impl Analyzer for WaveformAnalyzer {
    fn analyze(&mut self, input: AnalyzerInput<'_>, out: &mut Vec<f32>) -> Option<u64> {
        let AnalyzerInput::Tap(tap) = input else {
            return None;
        };
        let end = tap.read_latest(&mut self.window)?;
        if end == self.last_end {
            return None;
        }
        self.last_end = end;
        out.clear();
        for chunk in self.window.chunks(Self::SAMPLES_PER_POINT) {
            let (min, max) = chunk
                .iter()
                .fold((f32::MAX, f32::MIN), |(lo, hi), s| (lo.min(*s), hi.max(*s)));
            out.push(min);
            out.push(max);
        }
        Some(end)
    }
}

/// Log-spaced magnitude spectrum, normalised to 0..=1 over [`FFT_MIN_DB`, `FFT_MAX_DB`].
pub(crate) struct FftAnalyzer {
    bins: usize,
    fft: Arc<dyn RealToComplex<f32>>,
    input: Vec<f32>,
    spectrum: Vec<Complex32>,
    scratch: Vec<Complex32>,
    window: Vec<f32>,
    window_gain: f32,
    magnitudes_db: Vec<f32>,
    last_end: u64,
}

/// Most bins an FFT signal can have (plugin.toml allows 8..=4096).
pub(crate) const MAX_FFT_BINS: usize = 4096;

// The largest FFT must fit in a tap's readable window, or that signal never produces a
// frame.
const _: () = assert!(
    (MAX_FFT_BINS * 4).next_power_of_two() <= crate::tap::TAP_CAPACITY - crate::tap::PUBLISH_CHUNK,
    "TAP_CAPACITY is too small for the largest FFT"
);

impl FftAnalyzer {
    pub(crate) fn new(bins: usize) -> Self {
        let bins = bins.clamp(8, MAX_FFT_BINS);
        // At least four FFT bins per output bin at the top of the range.
        let fft_size = (bins * 4).next_power_of_two().max(2048);
        let mut planner = RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(fft_size);
        let window = hann_window(fft_size);
        let window_gain = window.iter().sum::<f32>() / 2.0;
        Self {
            bins,
            input: fft.make_input_vec(),
            spectrum: fft.make_output_vec(),
            scratch: fft.make_scratch_vec(),
            magnitudes_db: vec![FFT_MIN_DB; fft_size / 2 + 1],
            fft,
            window,
            window_gain,
            last_end: 0,
        }
    }

    /// Turns the samples in `input` into a frame in `out`. False, with `out` untouched,
    /// if the transform refuses its buffers.
    pub(crate) fn analyze_window(&mut self, sample_rate: f64, out: &mut Vec<f32>) -> bool {
        for (sample, weight) in self.input.iter_mut().zip(&self.window) {
            *sample *= weight;
        }
        if self
            .fft
            .process_with_scratch(&mut self.input, &mut self.spectrum, &mut self.scratch)
            .is_err()
        {
            return false;
        }
        for (db, bin) in self.magnitudes_db.iter_mut().zip(&self.spectrum) {
            let magnitude = bin.norm() / self.window_gain;
            *db = if magnitude <= 0.0 {
                FFT_MIN_DB
            } else {
                (20.0 * magnitude.log10()).max(FFT_MIN_DB)
            };
        }
        out.clear();
        out.resize(self.bins, 0.0);
        map_to_log_bins(&self.magnitudes_db, sample_rate, out);
        true
    }
}

impl Analyzer for FftAnalyzer {
    fn analyze(&mut self, input: AnalyzerInput<'_>, out: &mut Vec<f32>) -> Option<u64> {
        let AnalyzerInput::Tap(tap) = input else {
            return None;
        };
        let end = tap.read_latest(&mut self.input)?;
        if end == self.last_end {
            return None;
        }
        self.last_end = end;
        self.analyze_window(tap.sample_rate(), out).then_some(end)
    }
}

/// Active notes as `[key, velocity, channel, note_id]` quadruples, from the note state the
/// audio thread updates.
#[derive(Default)]
struct NotesAnalyzer {
    last_generation: Option<u64>,
}

impl Analyzer for NotesAnalyzer {
    fn analyze(&mut self, input: AnalyzerInput<'_>, out: &mut Vec<f32>) -> Option<u64> {
        let AnalyzerInput::Notes(notes) = input else {
            return None;
        };
        let generation = notes.generation();
        if self.last_generation == Some(generation) {
            return None;
        }
        self.last_generation = Some(generation);
        out.clear();
        notes.write_active(out);
        Some(notes.sample_position())
    }
}

fn hann_window(len: usize) -> Vec<f32> {
    (0..len)
        .map(|index| {
            let phase = std::f32::consts::TAU * index as f32 / len as f32;
            0.5 - 0.5 * phase.cos()
        })
        .collect()
}

/// Maps linear FFT bins onto `out.len()` log-spaced bands from 20 Hz to Nyquist, taking
/// the peak in each band.
fn map_to_log_bins(magnitudes_db: &[f32], sample_rate: f64, out: &mut [f32]) {
    let nyquist = (sample_rate as f32 / 2.0).max(FFT_MIN_FREQUENCY_HZ * 2.0);
    let hz_per_bin = nyquist / (magnitudes_db.len() - 1) as f32;
    let ratio = nyquist / FFT_MIN_FREQUENCY_HZ;
    let band_count = out.len() as f32;
    for (band, value) in out.iter_mut().enumerate() {
        let low_hz = FFT_MIN_FREQUENCY_HZ * ratio.powf(band as f32 / band_count);
        let high_hz = FFT_MIN_FREQUENCY_HZ * ratio.powf((band + 1) as f32 / band_count);
        let low = ((low_hz / hz_per_bin).floor() as usize).min(magnitudes_db.len() - 1);
        let high = ((high_hz / hz_per_bin).ceil() as usize).clamp(low + 1, magnitudes_db.len());
        let peak = magnitudes_db[low..high]
            .iter()
            .copied()
            .fold(FFT_MIN_DB, f32::max);
        *value = ((peak - FFT_MIN_DB) / (FFT_MAX_DB - FFT_MIN_DB)).clamp(0.0, 1.0);
    }
}

/// Frequency in Hz at the start of log band `band` of `bands`. Shared with the page.
pub fn fft_band_frequency(band: usize, bands: usize, sample_rate: f64) -> f32 {
    let ratio = (sample_rate as f32 / 2.0) / FFT_MIN_FREQUENCY_HZ;
    FFT_MIN_FREQUENCY_HZ * ratio.powf(band as f32 / bands as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frequency: f32, sample_rate: f64, len: usize, amplitude: f32) -> Vec<f32> {
        (0..len)
            .map(|i| {
                amplitude
                    * (std::f32::consts::TAU * frequency * i as f32 / sample_rate as f32).sin()
            })
            .collect()
    }

    #[test]
    fn fft_peaks_near_the_sine_frequency() {
        let tap = SignalTap::new();
        tap.set_sample_rate(48_000.0);
        tap.write(&sine(1_000.0, 48_000.0, 4096, 1.0));
        let mut analyzer = FftAnalyzer::new(512);
        let mut out = Vec::new();
        analyzer
            .analyze(AnalyzerInput::Tap(&tap), &mut out)
            .unwrap();
        assert_eq!(out.len(), 512);
        let (band, peak) =
            out.iter().enumerate().fold(
                (0, 0.0),
                |best, (i, v)| if *v > best.1 { (i, *v) } else { best },
            );
        let hz = fft_band_frequency(band, 512, 48_000.0);
        assert!((hz / 1_000.0 - 1.0).abs() < 0.05, "peak at {hz} Hz");
        assert!(peak > 0.95, "peak {peak}");
    }

    #[test]
    fn the_largest_fft_produces_frames() {
        for bins in [2048, 2049, MAX_FFT_BINS] {
            let tap = SignalTap::new();
            tap.set_sample_rate(48_000.0);
            tap.write(&sine(1_000.0, 48_000.0, 20_000, 1.0));
            let mut analyzer = FftAnalyzer::new(bins);
            let mut out = Vec::new();
            assert!(
                analyzer
                    .analyze(AnalyzerInput::Tap(&tap), &mut out)
                    .is_some(),
                "{bins} bins produced no frame"
            );
            assert_eq!(out.len(), bins);
        }
    }

    #[test]
    fn fft_reports_nothing_without_new_audio() {
        let tap = SignalTap::new();
        tap.write(&vec![0.1; 4096]);
        let mut analyzer = FftAnalyzer::new(64);
        let mut out = Vec::new();
        assert!(
            analyzer
                .analyze(AnalyzerInput::Tap(&tap), &mut out)
                .is_some()
        );
        assert!(
            analyzer
                .analyze(AnalyzerInput::Tap(&tap), &mut out)
                .is_none()
        );
    }

    #[test]
    fn peak_and_rms_cover_samples_since_last_frame() {
        let tap = SignalTap::new();
        let mut peak = LevelAnalyzer::new(LevelMode::Peak);
        let mut rms = LevelAnalyzer::new(LevelMode::Rms);
        let mut out = Vec::new();
        // First call sets the cursor; nothing has been written since.
        assert!(peak.analyze(AnalyzerInput::Tap(&tap), &mut out).is_none());
        assert!(rms.analyze(AnalyzerInput::Tap(&tap), &mut out).is_none());

        tap.write(&sine(100.0, 48_000.0, 4800, 0.5));
        peak.analyze(AnalyzerInput::Tap(&tap), &mut out).unwrap();
        assert!((out[0] - 0.5).abs() < 0.01, "peak {}", out[0]);
        rms.analyze(AnalyzerInput::Tap(&tap), &mut out).unwrap();
        let expected = 0.5 / 2.0_f32.sqrt();
        assert!((out[0] - expected).abs() < 0.01, "rms {}", out[0]);

        tap.write(&[0.0; 512]);
        peak.analyze(AnalyzerInput::Tap(&tap), &mut out).unwrap();
        assert_eq!(out[0], 0.0, "only the new silent block counts");
    }

    #[test]
    fn a_level_window_the_audio_thread_lapped_is_skipped() {
        let tap = SignalTap::new();
        let mut peak = LevelAnalyzer::new(LevelMode::Peak);
        let mut out = Vec::new();
        assert!(peak.analyze(AnalyzerInput::Tap(&tap), &mut out).is_none());
        tap.write(&[0.25; 2048]);

        // The worker reads the position, then is descheduled while the audio thread
        // writes more than the tap holds.
        let end = tap.position();
        tap.write(&vec![1.0; crate::tap::TAP_CAPACITY + 1024]);
        assert_eq!(peak.analyze_until(&tap, end, &mut out), None);
        assert!(out.is_empty());

        // The next frame covers the newest samples.
        tap.write(&[0.5; 512]);
        let end = tap.position();
        assert_eq!(peak.analyze(AnalyzerInput::Tap(&tap), &mut out), Some(end));
        assert_eq!(out, [1.0]);
    }

    #[test]
    fn waveform_returns_min_max_pairs() {
        let tap = SignalTap::new();
        tap.write(&sine(1_000.0, 48_000.0, 4096, 0.8));
        let mut analyzer = WaveformAnalyzer::new(64);
        let mut out = Vec::new();
        analyzer
            .analyze(AnalyzerInput::Tap(&tap), &mut out)
            .unwrap();
        assert_eq!(out.len(), 128);
        for pair in out.chunks(2) {
            assert!(pair[0] <= pair[1]);
            assert!(pair[0] >= -0.81 && pair[1] <= 0.81);
        }
    }
}
