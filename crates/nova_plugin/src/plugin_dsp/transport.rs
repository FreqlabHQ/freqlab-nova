//! [`Transport`]: the host's playhead, with tempo-synced conversions.

pub use nova_plugin_api::{Chord, FrameRate, PitchSet, Timecode};

/// Straight, dotted or triplet note lengths, for [`Transport::note_division`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NoteModifier {
    /// The plain length.
    #[default]
    Straight,
    /// One and a half times as long.
    Dotted,
    /// Two thirds as long (three in the time of two).
    Triplet,
}

/// The host's transport at the start of the host's block ([`Block::transport`]), when the
/// host provides one. Hosts report what they know: every field that may be missing is an
/// `Option`, and the methods convert between beats, seconds and samples from whichever
/// timeline the host gave.
///
/// A tempo-synced delay time:
///
/// ```
/// use nova_plugin::{NoteModifier, Transport};
///
/// let transport = Transport { tempo: Some(120.0), ..Transport::default() };
/// // A dotted eighth at 120 BPM and 48 kHz: 0.75 of a beat of 24 000 samples.
/// let delay = transport.note_division(1, 8, NoteModifier::Dotted, 48_000.0);
/// assert_eq!(delay, Some(18_000.0));
/// ```
///
/// [`Block::transport`]: crate::Block::transport
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Transport {
    /// The transport is running.
    pub playing: bool,
    /// Beats per minute, when the host reports tempo.
    pub tempo: Option<f64>,
    /// Song position in quarter notes, when the host reports a beat timeline.
    pub position_beats: Option<f64>,
    /// Song position in seconds, when the host reports a seconds timeline.
    pub position_seconds: Option<f64>,
    /// Time signature as (numerator, denominator), when reported.
    pub time_signature: Option<(u16, u16)>,
    /// Start of the current bar in quarter notes.
    pub bar_start_beats: Option<f64>,
    /// The current bar; the bar at song position 0 is bar 0 (CLAP numbering).
    pub bar_number: Option<i32>,
    /// Loop range in quarter notes, when the host loops.
    pub loop_beats: Option<(f64, f64)>,
    /// Loop range in seconds, when the host loops and reports a seconds timeline.
    /// [`loop_range_seconds`](Self::loop_range_seconds) converts from beats for a host that
    /// gives the loop in beats alone.
    pub loop_seconds: Option<(f64, f64)>,
    /// The host is recording (take loggers, record-only processing).
    pub recording: bool,
    /// Inside the pre-roll before a recording punch-in.
    pub pre_roll: bool,
    /// Tempo change per sample, for tempo ramps (0 when constant).
    pub tempo_increment: f64,
    /// Samples on a clock that runs while the host processes and never jumps, independent
    /// of the transport (CLAP steady time, VST3 continuous time, AU sample time). For LFOs
    /// and other free-running modulation that must not restart when the playhead moves.
    pub steady_time: Option<i64>,
    /// The host's system time at the start of the block, in nanoseconds (VST3, AU).
    pub system_time_ns: Option<u64>,
    /// The project's frame rate and SMPTE start offset (VST3), for timecode displays and
    /// post-production tools.
    pub timecode: Option<Timecode>,
    /// The chord on the host's chord track at this point (VST3: Cubase, Nuendo).
    pub chord: Option<Chord>,
    /// The scale the host's chord or scale track sets (VST3 scale events).
    pub scale: Option<PitchSet>,
    /// Samples to the next MIDI clock tick (24 per quarter note), when the host says (VST3).
    pub samples_to_next_clock: Option<u32>,
}

impl Transport {
    /// The tempo, when the host reports a usable (positive) one.
    fn known_tempo(&self) -> Option<f64> {
        self.tempo.filter(|tempo| *tempo > 0.0)
    }

    /// Samples per beat at `sample_rate`, when the tempo is known.
    pub fn samples_per_beat(&self, sample_rate: f64) -> Option<f64> {
        self.known_tempo().map(|tempo| sample_rate * 60.0 / tempo)
    }

    /// Samples in `beats` quarter notes at the current tempo.
    pub fn beats_to_samples(&self, beats: f64, sample_rate: f64) -> Option<f64> {
        self.samples_per_beat(sample_rate)
            .map(|per_beat| per_beat * beats)
    }

    /// Samples in a note division for tempo-synced times. `note_division(1, 8, modifier,
    /// rate)` is an eighth; [`NoteModifier::Dotted`] makes it one and a half times as long,
    /// [`NoteModifier::Triplet`] two thirds.
    pub fn note_division(
        &self,
        numerator: u32,
        denominator: u32,
        modifier: NoteModifier,
        sample_rate: f64,
    ) -> Option<f64> {
        let quarter_notes = 4.0 * numerator as f64 / denominator.max(1) as f64;
        let scale = match modifier {
            NoteModifier::Straight => 1.0,
            NoteModifier::Dotted => 1.5,
            NoteModifier::Triplet => 2.0 / 3.0,
        };
        self.beats_to_samples(quarter_notes * scale, sample_rate)
    }

    /// The song position in seconds: the host's, or (when it reports only beats) converted
    /// at the current tempo. A tempo map before this point isn't known, so the conversion
    /// assumes a constant tempo.
    pub fn position_in_seconds(&self) -> Option<f64> {
        self.position_seconds.or_else(|| {
            let beats = self.position_beats?;
            Some(beats * 60.0 / self.known_tempo()?)
        })
    }

    /// The song position in quarter notes: the host's, or converted from seconds at the
    /// current tempo.
    pub fn position_in_beats(&self) -> Option<f64> {
        self.position_beats.or_else(|| {
            let seconds = self.position_seconds?;
            Some(seconds * self.known_tempo()? / 60.0)
        })
    }

    /// The song position in samples at `sample_rate`, from
    /// [`position_in_seconds`](Self::position_in_seconds).
    pub fn position_in_samples(&self, sample_rate: f64) -> Option<f64> {
        self.position_in_seconds()
            .map(|seconds| seconds * sample_rate)
    }

    /// The loop range in seconds: the host's, or converted from beats at the current tempo.
    pub fn loop_range_seconds(&self) -> Option<(f64, f64)> {
        self.loop_seconds.or_else(|| {
            let (start, end) = self.loop_beats?;
            let per_beat = 60.0 / self.known_tempo()?;
            Some((start * per_beat, end * per_beat))
        })
    }

    /// The loop range in quarter notes: the host's, or converted from seconds.
    pub fn loop_range_beats(&self) -> Option<(f64, f64)> {
        self.loop_beats.or_else(|| {
            let (start, end) = self.loop_seconds?;
            let per_second = self.known_tempo()? / 60.0;
            Some((start * per_second, end * per_second))
        })
    }

    /// The SMPTE time of the song position, as (hours, minutes, seconds, frames), when the
    /// host reports a timecode and a seconds timeline. A frame rate of 0 counts as 1.
    pub fn smpte(&self) -> Option<(u32, u32, u32, u32)> {
        let timecode = self.timecode?;
        let rate = timecode.frame_rate;
        let fps = u64::from(rate.frames_per_second.max(1));
        let real_fps = if rate.pull_down {
            fps as f64 * 1000.0 / 1001.0
        } else {
            fps as f64
        };
        let offset_frames = f64::from(timecode.offset_subframes) / 80.0;
        let frames = (self.position_in_seconds()? * real_fps + offset_frames).floor();
        if frames < 0.0 {
            return None;
        }
        let mut frames = frames as u64;
        if rate.drop_frame && fps % 30 == 0 {
            // Drop-frame numbering skips 2 frame numbers (4 at 60) each minute but every tenth.
            let dropped = fps / 15;
            let per_ten_minutes = fps * 600 - dropped * 9;
            let per_minute = fps * 60 - dropped;
            let tens = frames / per_ten_minutes;
            let rest = frames % per_ten_minutes;
            frames += dropped * 9 * tens;
            if rest > dropped {
                frames += dropped * ((rest - dropped) / per_minute);
            }
        }
        Some((
            (frames / (fps * 3600)) as u32,
            (frames / (fps * 60) % 60) as u32,
            (frames / fps % 60) as u32,
            (frames % fps) as u32,
        ))
    }

    /// The loop range in samples at `sample_rate`.
    pub fn loop_range_samples(&self, sample_rate: f64) -> Option<(f64, f64)> {
        let rate = sample_rate;
        self.loop_range_seconds()
            .map(|(start, end)| (start * rate, end * rate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions_follow_the_tempo_and_either_timeline() {
        // 120 BPM at 48 kHz: a quarter note is 24000 samples.
        let transport = Transport {
            tempo: Some(120.0),
            ..Transport::default()
        };
        assert_eq!(transport.beats_to_samples(1.0, 48_000.0), Some(24_000.0));
        assert_eq!(
            transport.note_division(1, 8, NoteModifier::Straight, 48_000.0),
            Some(12_000.0)
        );
        assert_eq!(
            transport.note_division(1, 8, NoteModifier::Dotted, 48_000.0),
            Some(18_000.0)
        );
        assert_eq!(
            transport.note_division(1, 4, NoteModifier::Triplet, 48_000.0),
            Some(16_000.0)
        );
        assert_eq!(
            Transport::default().note_division(1, 4, NoteModifier::Straight, 48_000.0),
            None
        );
        // Positions and loops from whichever timeline the host gives.
        let beats_only = Transport {
            tempo: Some(120.0),
            position_beats: Some(8.0),
            loop_beats: Some((4.0, 12.0)),
            ..Transport::default()
        };
        assert_eq!(beats_only.position_in_seconds(), Some(4.0));
        assert_eq!(beats_only.position_in_samples(48_000.0), Some(192_000.0));
        assert_eq!(beats_only.loop_range_seconds(), Some((2.0, 6.0)));
        assert_eq!(
            beats_only.loop_range_samples(1000.0),
            Some((2000.0, 6000.0))
        );
        let seconds_only = Transport {
            tempo: Some(90.0),
            position_seconds: Some(2.0),
            loop_seconds: Some((0.0, 4.0)),
            ..Transport::default()
        };
        assert_eq!(seconds_only.position_in_beats(), Some(3.0));
        assert_eq!(seconds_only.loop_range_beats(), Some((0.0, 6.0)));
        let no_tempo = Transport {
            position_beats: Some(8.0),
            ..Transport::default()
        };
        assert_eq!(
            no_tempo.position_in_seconds(),
            None,
            "no tempo, no conversion"
        );
        assert_eq!(no_tempo.position_in_beats(), Some(8.0));
    }

    fn at(seconds: f64, frames_per_second: u32, pull_down: bool, drop_frame: bool) -> Transport {
        Transport {
            position_seconds: Some(seconds),
            timecode: Some(Timecode {
                frame_rate: FrameRate {
                    frames_per_second,
                    pull_down,
                    drop_frame,
                },
                offset_subframes: 0,
            }),
            ..Transport::default()
        }
    }

    #[test]
    fn drop_frame_timecode_skips_frame_numbers_each_minute_but_the_tenth() {
        // 29.97 drop: one minute of frames (1800) reads 00:01:00:02, ten minutes 00:10:00:00.
        let per_frame = 1001.0 / 30_000.0;
        let minute = at(1800.0 * per_frame + 0.001, 30, true, true);
        assert_eq!(minute.smpte(), Some((0, 1, 0, 2)));
        let ten_minutes = at(17_982.0 * per_frame + 0.001, 30, true, true);
        assert_eq!(ten_minutes.smpte(), Some((0, 10, 0, 0)));
    }

    #[test]
    fn a_frame_rate_of_zero_counts_as_one_frame_per_second() {
        for drop_frame in [false, true] {
            assert_eq!(at(61.5, 0, false, drop_frame).smpte(), Some((0, 1, 1, 0)));
        }
    }
}
