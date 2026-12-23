//! The standalone's own transport: a tempo, a time signature and play/stop, running from
//! the first block. The main thread changes it through [`TransportControl`]; the audio
//! thread reads the changes at the start of each block and advances the position.

use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use nova_plugin_api::{TransportEvent, TransportFlags};

/// What the main thread sets. Lock-free: the audio thread loads it every block.
#[derive(Debug)]
pub struct TransportControl {
    tempo_bits: AtomicU64,
    /// Numerator in the high half, denominator in the low.
    time_signature: AtomicU32,
    playing: AtomicBool,
    /// Set to move the play head back to the start.
    rewind: AtomicBool,
}

/// The tempo in BPM until something valid sets one.
pub const DEFAULT_TEMPO: f64 = 120.0;
/// The time signature until something valid sets one, as (numerator, denominator).
pub const DEFAULT_TIME_SIGNATURE: (u16, u16) = (4, 4);
/// The tempos the transport takes, in BPM.
pub const TEMPO_RANGE: RangeInclusive<f64> = 1.0..=999.0;
/// The largest time signature numerator, and the largest denominator (a power of two).
pub const MAX_TIME_SIGNATURE: u16 = 64;

impl TransportControl {
    /// A transport at `tempo` and `time_signature`, each replaced by its default when it
    /// is not one the setters take: a saved settings file is a file anyone can edit, and
    /// a zero tempo or denominator would hand the plugin infinite or NaN positions.
    pub fn new(tempo: f64, time_signature: (u16, u16), playing: bool) -> Self {
        let control = Self {
            tempo_bits: AtomicU64::new(DEFAULT_TEMPO.to_bits()),
            time_signature: AtomicU32::new(pack(DEFAULT_TIME_SIGNATURE)),
            playing: AtomicBool::new(playing),
            rewind: AtomicBool::new(false),
        };
        control.set_tempo(tempo);
        control.set_time_signature(time_signature.0, time_signature.1);
        if control.tempo() != tempo || control.time_signature() != time_signature {
            log::warn!(
                "the transport started at {} bpm {}/{}: {tempo} bpm {}/{} is out of range",
                control.tempo(),
                control.time_signature().0,
                control.time_signature().1,
                time_signature.0,
                time_signature.1
            );
        }
        control
    }

    /// The tempo, in beats (quarter notes) per minute.
    pub fn tempo(&self) -> f64 {
        f64::from_bits(self.tempo_bits.load(Ordering::Relaxed))
    }

    /// Sets the tempo in BPM from the next block; ignored unless finite and within 1 to 999.
    pub fn set_tempo(&self, tempo: f64) {
        if TEMPO_RANGE.contains(&tempo) {
            self.tempo_bits.store(tempo.to_bits(), Ordering::Relaxed);
        }
    }

    /// The time signature, as (numerator, denominator).
    pub fn time_signature(&self) -> (u16, u16) {
        let packed = self.time_signature.load(Ordering::Relaxed);
        ((packed >> 16) as u16, packed as u16)
    }

    /// Sets the time signature from the next block; ignored unless the numerator is 1 to 64
    /// and the denominator a power of two up to 64.
    pub fn set_time_signature(&self, numerator: u16, denominator: u16) {
        if (1..=MAX_TIME_SIGNATURE).contains(&numerator)
            && denominator.is_power_of_two()
            && denominator <= MAX_TIME_SIGNATURE
        {
            self.time_signature
                .store(pack((numerator, denominator)), Ordering::Relaxed);
        }
    }

    /// Whether the play head is moving.
    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }

    /// Starts or stops the play head, from the next block; stopping keeps its position.
    pub fn set_playing(&self, playing: bool) {
        self.playing.store(playing, Ordering::Relaxed);
    }

    /// Moves the play head to the start of bar 1.
    pub fn rewind(&self) {
        self.rewind.store(true, Ordering::Relaxed);
    }
}

fn pack((numerator, denominator): (u16, u16)) -> u32 {
    u32::from(numerator) << 16 | u32::from(denominator)
}

/// The audio thread's side: where the play head is.
#[derive(Debug, Default)]
pub struct TransportClock {
    /// Quarter notes from the start.
    beats: f64,
    seconds: f64,
}

impl TransportClock {
    /// The transport for a block of `frames` at `sample_rate` starting now, then advances
    /// past the block if playing. `[realtime-safe]`
    pub fn next_block(
        &mut self,
        control: &TransportControl,
        frames: u32,
        sample_rate: f64,
    ) -> TransportEvent {
        if control.rewind.swap(false, Ordering::Relaxed) {
            self.beats = 0.0;
            self.seconds = 0.0;
        }
        let tempo = control.tempo();
        let (numerator, denominator) = control.time_signature();
        let playing = control.is_playing();
        let beats_per_bar = f64::from(numerator) * 4.0 / f64::from(denominator);
        let bar = (self.beats / beats_per_bar).floor();
        let mut flags = TransportFlags::HAS_TEMPO
            .union(TransportFlags::HAS_BEATS_TIMELINE)
            .union(TransportFlags::HAS_SECONDS_TIMELINE)
            .union(TransportFlags::HAS_TIME_SIGNATURE);
        if playing {
            flags = flags.union(TransportFlags::IS_PLAYING);
        }
        let event = TransportEvent {
            time: 0,
            flags,
            tempo,
            tempo_inc: 0.0,
            song_position_beats: self.beats,
            song_position_seconds: self.seconds,
            bar_start_beats: bar * beats_per_bar,
            bar_number: bar as i32,
            tsig_num: numerator,
            tsig_denom: denominator,
            ..TransportEvent::default()
        };
        if playing && sample_rate > 0.0 {
            let seconds = f64::from(frames) / sample_rate;
            self.seconds += seconds;
            self.beats += seconds * tempo / 60.0;
        }
        event
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_playing_transport_advances_by_the_tempo() {
        let control = TransportControl::new(120.0, (4, 4), true);
        let mut clock = TransportClock::default();
        let first = clock.next_block(&control, 24_000, 48_000.0);
        assert_eq!(first.song_position_beats, 0.0);
        assert!(first.flags.is_playing());
        assert!(first.flags.has_tempo() && first.flags.has_time_signature());
        // Half a second at 120 bpm is one beat.
        let second = clock.next_block(&control, 24_000, 48_000.0);
        assert_eq!(second.song_position_beats, 1.0);
        assert_eq!(second.song_position_seconds, 0.5);
        for _ in 0..3 {
            clock.next_block(&control, 24_000, 48_000.0);
        }
        let fifth_beat = clock.next_block(&control, 24_000, 48_000.0);
        assert_eq!(fifth_beat.bar_number, 1);
        assert_eq!(fifth_beat.bar_start_beats, 4.0);
    }

    #[test]
    fn stopped_holds_still_and_rewind_returns_to_the_start() {
        let control = TransportControl::new(90.0, (3, 4), false);
        let mut clock = TransportClock::default();
        clock.next_block(&control, 4_800, 48_000.0);
        let still = clock.next_block(&control, 4_800, 48_000.0);
        assert_eq!(still.song_position_beats, 0.0);
        assert!(!still.flags.is_playing());
        assert_eq!((still.tsig_num, still.tsig_denom), (3, 4));
        control.set_playing(true);
        clock.next_block(&control, 48_000, 48_000.0);
        assert_eq!(
            clock.next_block(&control, 0, 48_000.0).song_position_beats,
            1.5
        );
        control.rewind();
        assert_eq!(
            clock.next_block(&control, 0, 48_000.0).song_position_beats,
            0.0
        );
    }

    #[test]
    fn a_transport_made_from_out_of_range_values_starts_at_the_defaults() {
        for (tempo, time_signature) in [
            (0.0, (4, 0)),
            (f64::NAN, (0, 4)),
            (f64::INFINITY, (4, 3)),
            (-120.0, (65, 4)),
        ] {
            let control = TransportControl::new(tempo, time_signature, true);
            assert_eq!(control.tempo(), DEFAULT_TEMPO);
            assert_eq!(control.time_signature(), DEFAULT_TIME_SIGNATURE);
            let mut clock = TransportClock::default();
            clock.next_block(&control, 48_000, 48_000.0);
            let block = clock.next_block(&control, 48_000, 48_000.0);
            assert!(block.song_position_beats.is_finite());
            assert!(block.bar_start_beats.is_finite());
            assert_eq!(block.bar_number, 0);
        }
        // One bad value doesn't cost the good one.
        let control = TransportControl::new(90.0, (4, 0), true);
        assert_eq!(control.tempo(), 90.0);
        assert_eq!(control.time_signature(), DEFAULT_TIME_SIGNATURE);
    }

    #[test]
    fn out_of_range_changes_are_ignored() {
        let control = TransportControl::new(120.0, (4, 4), true);
        control.set_tempo(0.0);
        control.set_tempo(f64::NAN);
        control.set_time_signature(5, 6);
        control.set_time_signature(0, 4);
        assert_eq!(control.tempo(), 120.0);
        assert_eq!(control.time_signature(), (4, 4));
        control.set_time_signature(6, 8);
        assert_eq!(control.time_signature(), (6, 8));
    }
}
