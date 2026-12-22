//! Offline analysis: the same analysers as a live session, driven synchronously from
//! rendered audio. Used to make recordings for browser replay and in tests.

use std::sync::Arc;

use crate::analysis::{Analyzer, AnalyzerInput, make_analyzer};
use crate::frame::SignalFrame;
use crate::{SignalSource, SignalSources, SignalSpec};

/// A signal session without the worker thread: [`tick`](Self::tick) analyses on the
/// caller's thread.
pub struct OfflineAnalysis {
    sources: Arc<SignalSources>,
    specs: Vec<SignalSpec>,
    analyzers: Vec<Box<dyn Analyzer>>,
    sequences: Vec<u64>,
    scratch: Vec<f32>,
}

impl std::fmt::Debug for OfflineAnalysis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OfflineAnalysis")
            .field("specs", &self.specs)
            .finish_non_exhaustive()
    }
}

impl OfflineAnalysis {
    /// `sources` taps must be written by the caller (they're enabled permanently here).
    pub fn new(sources: Arc<SignalSources>, specs: Vec<SignalSpec>) -> Self {
        for (_, tap) in &sources.taps {
            tap.add_subscriber();
        }
        let analyzers = specs
            .iter()
            .map(|spec| make_analyzer(spec.kind, spec.size))
            .collect();
        let sequences = vec![0; specs.len()];
        Self {
            sources,
            specs,
            analyzers,
            sequences,
            scratch: Vec::new(),
        }
    }

    /// The signals analysed.
    pub fn specs(&self) -> &[SignalSpec] {
        &self.specs
    }

    /// Analyses every signal once, as one worker tick would, and returns the new frames.
    pub fn tick(&mut self) -> Vec<SignalFrame> {
        let mut frames = Vec::new();
        for (index, spec) in self.specs.iter().enumerate() {
            let (input, sample_rate) = match spec.source {
                SignalSource::Tap(tap) => {
                    let tap = &self.sources.taps[tap].1;
                    (AnalyzerInput::Tap(tap), tap.sample_rate())
                }
                SignalSource::Notes => (
                    AnalyzerInput::Notes(&self.sources.notes),
                    self.sources
                        .taps
                        .first()
                        .map_or(0.0, |(_, tap)| tap.sample_rate()),
                ),
            };
            let Some(position) = self.analyzers[index].analyze(input, &mut self.scratch) else {
                continue;
            };
            self.sequences[index] += 1;
            frames.push(SignalFrame {
                signal_id: spec.id,
                kind: spec.kind,
                sequence: self.sequences[index],
                sample_rate,
                sample_position: position,
                data: self.scratch.clone(),
            });
        }
        frames
    }
}

impl Drop for OfflineAnalysis {
    fn drop(&mut self) {
        for (_, tap) in &self.sources.taps {
            tap.remove_subscriber();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SignalKind, SignalTap};

    #[test]
    fn produces_frames_as_audio_arrives() {
        let tap = Arc::new(SignalTap::new());
        let sources = Arc::new(SignalSources::new(vec![("output".into(), tap.clone())]));
        let specs = vec![
            SignalSpec::new("output.peak", SignalKind::Peak, "output", 1, &sources).unwrap(),
            SignalSpec::new("output.spectrum", SignalKind::Fft, "output", 64, &sources).unwrap(),
        ];
        let mut analysis = OfflineAnalysis::new(sources, specs);
        assert!(tap.is_enabled());
        assert!(analysis.tick().is_empty(), "no audio yet");
        tap.write(&vec![0.5; 4096]);
        let frames = analysis.tick();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].data, vec![0.5]);
        assert_eq!(frames[1].data.len(), 64);
        assert!(analysis.tick().is_empty(), "nothing new");
        drop(analysis);
        assert!(!tap.is_enabled());
    }
}
