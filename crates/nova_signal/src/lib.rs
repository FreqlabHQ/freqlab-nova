//! Freqlab Nova signal channel.
//!
//! ```text
//! audio thread --(SignalTap / NoteState)--> SignalSession worker --(latest slot)-->
//!     UI-thread tick: SignalSession::collect --> SignalTransport --> page
//! ```
//!
//! - The audio thread only writes lock-free taps; a full tap overwrites old samples.
//! - Analysis runs on a per-editor worker, only for subscribed signals while visible.
//! - Each signal keeps one latest frame. The UI tick batches changed frames within a byte
//!   budget (16 KB by default) and drops nothing but stale frames.
//! - Frames carry signal ID, sequence, sample rate and sample position, then LE f32 data.

#![cfg_attr(docsrs, feature(doc_cfg))]
#![forbid(unsafe_code)]

#[cfg(test)]
#[global_allocator]
static ALLOC: nova_alloc_check::CheckingAllocator = nova_alloc_check::CheckingAllocator;

mod analysis;
pub mod frame;
mod notes;
pub mod offline;
mod record_request;
mod session;
mod tap;
pub mod transport;

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::analysis::AnalyzerInput;

pub use analysis::{FFT_MAX_DB, FFT_MIN_DB, fft_band_frequency};
pub use frame::{SignalFrame, decode_batch, encode_batch, fnv1a_32};
pub use notes::{NOTE_FIELDS, NOTE_KEYS, NoteState};
pub use offline::OfflineAnalysis;
pub use record_request::{record_request_dir, record_request_file};
pub use session::{DEFAULT_ANALYSIS_INTERVAL, DEFAULT_BUDGET_BYTES, SessionStats, SignalSession};
pub use tap::{SignalTap, TAP_CAPACITY};
pub use transport::{
    DEFAULT_ENCODING, FetchStore, MissingFetchStore, ScriptError, ScriptSink, SendError,
    SignalEncoding, SignalTransport, make_transport,
};

/// What a signal measures. The numeric values are part of the wire format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u8)]
#[non_exhaustive]
pub enum SignalKind {
    /// One value: max |x| since the previous frame.
    Peak = 1,
    /// One value: RMS since the previous frame.
    Rms = 2,
    /// `size` [min, max] pairs over the newest `size × 4` samples.
    Waveform = 3,
    /// `size` log-spaced magnitude bins, 0..=1 over -90..0 dBFS.
    Fft = 4,
    /// Active notes as [key, velocity, channel, note_id] quadruples (`note_id` -1 when the
    /// note has none, or one above 2^24).
    Notes = 5,
}

impl SignalKind {
    /// The kind with this wire value.
    pub fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            1 => Self::Peak,
            2 => Self::Rms,
            3 => Self::Waveform,
            4 => Self::Fft,
            5 => Self::Notes,
            _ => return None,
        })
    }

    /// The kind called `value` in plugin.toml (`"peak"`, `"rms"`, `"waveform"`, `"fft"`,
    /// `"notes"`).
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "peak" => Self::Peak,
            "rms" => Self::Rms,
            "waveform" => Self::Waveform,
            "fft" => Self::Fft,
            "notes" => Self::Notes,
            _ => return None,
        })
    }

    /// Values per frame for a given `size`, used for budget checks.
    pub fn values_per_frame(self, size: usize) -> usize {
        match self {
            Self::Peak | Self::Rms => 1,
            Self::Waveform => size * 2,
            Self::Fft => size,
            Self::Notes => NOTE_KEYS * NOTE_FIELDS,
        }
    }
}

/// Where a signal's data comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SignalSource {
    /// Index into [`SignalSources::taps`].
    Tap(usize),
    /// The instance's [`NoteState`].
    Notes,
}

/// The taps and note state of one plugin instance. Shared by the processor and editors.
#[derive(Debug)]
pub struct SignalSources {
    /// Each tap under the name signals call it by (`"output"`, say).
    pub taps: Vec<(String, Arc<SignalTap>)>,
    /// The notes the instance is playing.
    pub notes: Arc<NoteState>,
}

impl SignalSources {
    /// The named `taps`, and a note state with nothing held.
    pub fn new(taps: Vec<(String, Arc<SignalTap>)>) -> Self {
        Self {
            taps,
            notes: Arc::new(NoteState::new()),
        }
    }

    /// The tap called `name`.
    pub fn tap(&self, name: &str) -> Option<&Arc<SignalTap>> {
        self.taps
            .iter()
            .find(|(tap, _)| tap == name)
            .map(|(_, tap)| tap)
    }

    /// `[main-thread]` Tells every tap the rate its samples are made at, at activation.
    pub fn set_sample_rate(&self, sample_rate: f64) {
        for (_, tap) in &self.taps {
            tap.set_sample_rate(sample_rate);
        }
    }

    /// What an analyser of `source` reads, and the sample rate its frames carry (notes
    /// take the first tap's rate).
    pub(crate) fn input(&self, source: SignalSource) -> (AnalyzerInput<'_>, f64) {
        match source {
            SignalSource::Tap(tap) => {
                let tap = &self.taps[tap].1;
                (AnalyzerInput::Tap(tap), tap.sample_rate())
            }
            SignalSource::Notes => (
                AnalyzerInput::Notes(&self.notes),
                self.taps.first().map_or(0.0, |(_, tap)| tap.sample_rate()),
            ),
        }
    }
}

/// One declared signal, as in a `[[signal]]` table of plugin.toml.
#[derive(Debug, Clone, PartialEq)]
pub struct SignalSpec {
    /// The name the page subscribes by.
    pub key: String,
    /// `key` hashed ([`fnv1a_32`]): the signal's ID in frames.
    pub id: u32,
    /// What is analysed.
    pub kind: SignalKind,
    /// Where the data comes from.
    pub source: SignalSource,
    /// Bins for `fft`, points for `waveform`; ignored otherwise.
    pub size: usize,
}

impl SignalSpec {
    /// `source` names a tap (for example `"output"`), or is ignored for `notes`.
    ///
    /// # Errors
    ///
    /// [`UnknownSource`] when `sources` has no tap called `source`.
    pub fn new(
        key: &str,
        kind: SignalKind,
        source: &str,
        size: usize,
        sources: &SignalSources,
    ) -> Result<Self, UnknownSource> {
        let source = if kind == SignalKind::Notes {
            SignalSource::Notes
        } else {
            let index = sources
                .taps
                .iter()
                .position(|(name, _)| name == source)
                .ok_or_else(|| UnknownSource {
                    signal: key.to_string(),
                    source: source.to_string(),
                })?;
            SignalSource::Tap(index)
        };
        Ok(Self {
            key: key.to_string(),
            id: fnv1a_32(key),
            kind,
            source,
            size,
        })
    }

    /// Bytes one frame of this signal takes in a batch, at most.
    pub fn encoded_frame_bytes(&self) -> usize {
        frame::FRAME_HEADER_BYTES + self.kind.values_per_frame(self.size) * 4
    }
}

/// A signal names a source its instance has no tap for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownSource {
    /// The signal's key.
    pub signal: String,
    /// The source it asked for.
    pub source: String,
}

impl std::fmt::Display for UnknownSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "signal {}: unknown source {:?}",
            self.signal, self.source
        )
    }
}

impl std::error::Error for UnknownSource {}
