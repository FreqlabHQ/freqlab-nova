//! The standalone's own transport: a tempo, a time signature, play/stop, a loop and a
//! record switch, running from the first block. The main thread changes it through
//! [`TransportControl`]; the audio thread reads the changes at the start of each block and
//! advances the position. Besides the playhead, each block carries what a plugin gets in a
//! DAW: a steady sample clock, the system time and the distance to the next MIDI clock.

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
    recording: AtomicBool,
    looping: AtomicBool,
    /// The loop region in beats, as written by the main thread under `loop_sequence`.
    loop_start_bits: AtomicU64,
    loop_end_bits: AtomicU64,
    /// Odd while the main thread writes the loop region.
    loop_sequence: AtomicU32,
    /// A position, in beats, to move the play head to; NaN when none is asked for.
    jump_bits: AtomicU64,
}

/// The tempo in BPM until something valid sets one.
pub const DEFAULT_TEMPO: f64 = 120.0;
/// The time signature until something valid sets one, as (numerator, denominator).
pub const DEFAULT_TIME_SIGNATURE: (u16, u16) = (4, 4);
/// The tempos the transport takes, in BPM.
pub const TEMPO_RANGE: RangeInclusive<f64> = 1.0..=999.0;
/// The largest time signature numerator, and the largest denominator (a power of two).
pub const MAX_TIME_SIGNATURE: u16 = 64;
/// The shortest loop, in beats: a loop region shorter than this is refused.
pub const MIN_LOOP_BEATS: f64 = 1.0 / 16.0;
/// Bars the loop covers, from the start, until a loop region is set.
pub const DEFAULT_LOOP_BARS: f64 = 4.0;
/// MIDI clock ticks per quarter note.
const CLOCKS_PER_BEAT: f64 = 24.0;

impl TransportControl {
    /// A transport at `tempo` and `time_signature`, each replaced by its default when it
    /// is not one the setters take: a saved settings file is a file anyone can edit, and
    /// a zero tempo or denominator would hand the plugin infinite or NaN positions.
    pub fn new(tempo: f64, time_signature: (u16, u16), playing: bool) -> Self {
        let control = Self {
            tempo_bits: AtomicU64::new(DEFAULT_TEMPO.to_bits()),
            time_signature: AtomicU32::new(pack(DEFAULT_TIME_SIGNATURE)),
            playing: AtomicBool::new(playing),
            recording: AtomicBool::new(false),
            looping: AtomicBool::new(false),
            loop_start_bits: AtomicU64::new(0f64.to_bits()),
            loop_end_bits: AtomicU64::new(0f64.to_bits()),
            loop_sequence: AtomicU32::new(0),
            jump_bits: AtomicU64::new(f64::NAN.to_bits()),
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
        self.jump(0.0);
    }

    /// Moves the play head to `beats` (quarter notes from the start) at the next block;
    /// ignored unless finite and not negative.
    pub fn jump(&self, beats: f64) {
        if beats.is_finite() && beats >= 0.0 {
            self.jump_bits.store(beats.to_bits(), Ordering::Relaxed);
        }
    }

    /// Whether the plugin is told the transport records. The app records nothing itself.
    pub fn is_recording(&self) -> bool {
        self.recording.load(Ordering::Relaxed)
    }

    /// Turns the record switch on or off, from the next block.
    pub fn set_recording(&self, recording: bool) {
        self.recording.store(recording, Ordering::Relaxed);
    }

    /// Whether the play head loops over [`loop_region`](Self::loop_region).
    pub fn is_looping(&self) -> bool {
        self.looping.load(Ordering::Relaxed)
    }

    /// Turns looping on or off, from the next block.
    pub fn set_looping(&self, looping: bool) {
        self.looping.store(looping, Ordering::Relaxed);
    }

    /// Sets the loop to `length` beats from `start`; ignored unless both are finite, the
    /// start isn't negative and the length is at least [`MIN_LOOP_BEATS`]. Call from one
    /// thread (the main thread).
    pub fn set_loop_region(&self, start: f64, length: f64) {
        let end = start + length;
        if !(start.is_finite() && end.is_finite() && start >= 0.0 && length >= MIN_LOOP_BEATS) {
            return;
        }
        self.loop_sequence.fetch_add(1, Ordering::AcqRel);
        self.loop_start_bits
            .store(start.to_bits(), Ordering::Release);
        self.loop_end_bits.store(end.to_bits(), Ordering::Release);
        self.loop_sequence.fetch_add(1, Ordering::AcqRel);
    }

    /// The loop as (start, end) in beats: the region set last, or the first
    /// [`DEFAULT_LOOP_BARS`] bars until one is set. `None` while the main thread is
    /// changing it. `[realtime-safe]`
    pub fn loop_region(&self) -> Option<(f64, f64)> {
        let before = self.loop_sequence.load(Ordering::Acquire);
        let start = f64::from_bits(self.loop_start_bits.load(Ordering::Acquire));
        let end = f64::from_bits(self.loop_end_bits.load(Ordering::Acquire));
        if before % 2 == 1 || self.loop_sequence.load(Ordering::Acquire) != before {
            return None;
        }
        if end > start {
            return Some((start, end));
        }
        let (numerator, denominator) = self.time_signature();
        let bar = f64::from(numerator) * 4.0 / f64::from(denominator);
        Some((0.0, bar * DEFAULT_LOOP_BARS))
    }
}

fn pack((numerator, denominator): (u16, u16)) -> u32 {
    u32::from(numerator) << 16 | u32::from(denominator)
}

/// Where a block stands on the clocks that run apart from the play head.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlockClock {
    /// Frames the engine has run since the app started: it never jumps or stops with the
    /// play head, and goes on across device changes.
    pub steady_frames: u64,
    /// The host clock at the block's first frame, in nanoseconds.
    pub system_time_ns: u64,
}

/// The audio thread's side: where the play head is.
#[derive(Debug, Default)]
pub struct TransportClock {
    /// Quarter notes from the start.
    beats: f64,
    seconds: f64,
    /// The loop region as last read whole: kept while the main thread is changing it.
    loop_region: Option<(f64, f64)>,
}

impl TransportClock {
    /// The transport for a block of up to `frames` at `sample_rate` starting now, and how
    /// many frames the block runs: all of them, or fewer when a looping play head reaches
    /// the loop's end inside it. The block then ends there and the next starts at the
    /// loop's start, as a DAW splits its blocks. Advances past the block if playing.
    /// `[realtime-safe]`
    pub fn next_block(
        &mut self,
        control: &TransportControl,
        frames: u32,
        sample_rate: f64,
        clock: BlockClock,
    ) -> (TransportEvent, u32) {
        let tempo = control.tempo();
        let jump = f64::from_bits(
            control
                .jump_bits
                .swap(f64::NAN.to_bits(), Ordering::Relaxed),
        );
        if !jump.is_nan() {
            self.beats = jump;
            self.seconds = jump * 60.0 / tempo;
        }
        if let Some(region) = control.loop_region() {
            self.loop_region = Some(region);
        }
        let (numerator, denominator) = control.time_signature();
        let playing = control.is_playing();
        let recording = control.is_recording();
        let looping = control.is_looping().then_some(self.loop_region).flatten();
        let seconds_per_beat = 60.0 / tempo;
        let beats_per_bar = f64::from(numerator) * 4.0 / f64::from(denominator);
        let bar = (self.beats / beats_per_bar).floor();
        let mut flags = TransportFlags::HAS_TEMPO
            .union(TransportFlags::HAS_BEATS_TIMELINE)
            .union(TransportFlags::HAS_SECONDS_TIMELINE)
            .union(TransportFlags::HAS_TIME_SIGNATURE);
        if playing {
            flags = flags.union(TransportFlags::IS_PLAYING);
        }
        if recording {
            flags = flags.union(TransportFlags::IS_RECORDING);
        }
        if looping.is_some() {
            flags = flags.union(TransportFlags::IS_LOOP_ACTIVE);
        }
        let (loop_start, loop_end) = looping.unwrap_or_default();
        // Frames until the play head meets the loop's end, when that is ahead of it.
        let to_loop_end = looping
            .filter(|&(_, end)| playing && sample_rate > 0.0 && self.beats < end)
            .map(|(_, end)| {
                let frames = ((end - self.beats) * seconds_per_beat * sample_rate).ceil();
                frames.clamp(1.0, f64::from(u32::MAX)) as u32
            });
        let run = to_loop_end.map_or(frames, |to_end| to_end.min(frames));
        let event = TransportEvent {
            time: 0,
            flags,
            tempo,
            tempo_inc: 0.0,
            song_position_beats: self.beats,
            song_position_seconds: self.seconds,
            loop_start_beats: loop_start,
            loop_end_beats: loop_end,
            loop_start_seconds: loop_start * seconds_per_beat,
            loop_end_seconds: loop_end * seconds_per_beat,
            bar_start_beats: bar * beats_per_bar,
            bar_number: bar as i32,
            tsig_num: numerator,
            tsig_denom: denominator,
            steady_time: Some(clock.steady_frames.min(i64::MAX as u64) as i64),
            system_time_ns: Some(clock.system_time_ns),
            samples_to_next_clock: playing
                .then(|| samples_to_next_clock(self.beats, seconds_per_beat, sample_rate)),
            ..TransportEvent::default()
        };
        if playing && sample_rate > 0.0 {
            let seconds = f64::from(run) / sample_rate;
            self.seconds += seconds;
            self.beats += seconds / seconds_per_beat;
            if to_loop_end == Some(run) {
                self.beats = loop_start + (self.beats - loop_end).max(0.0);
                self.seconds -= (loop_end - loop_start) * seconds_per_beat;
            }
        }
        (event, run)
    }
}

/// Samples from `beats` to the next MIDI clock tick (24 a quarter note); 0 on a tick.
fn samples_to_next_clock(beats: f64, seconds_per_beat: f64, sample_rate: f64) -> u32 {
    let ticks = beats * CLOCKS_PER_BEAT;
    let to_next = ticks.ceil() - ticks;
    (to_next / CLOCKS_PER_BEAT * seconds_per_beat * sample_rate).round() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block of `frames` at 48 kHz, on clocks that don't matter to the test.
    fn block(
        clock: &mut TransportClock,
        control: &TransportControl,
        frames: u32,
    ) -> TransportEvent {
        clock
            .next_block(control, frames, 48_000.0, BlockClock::default())
            .0
    }

    #[test]
    fn a_playing_transport_advances_by_the_tempo() {
        let control = TransportControl::new(120.0, (4, 4), true);
        let mut clock = TransportClock::default();
        let first = block(&mut clock, &control, 24_000);
        assert_eq!(first.song_position_beats, 0.0);
        assert!(first.flags.is_playing());
        assert!(first.flags.has_tempo() && first.flags.has_time_signature());
        // Half a second at 120 bpm is one beat.
        let second = block(&mut clock, &control, 24_000);
        assert_eq!(second.song_position_beats, 1.0);
        assert_eq!(second.song_position_seconds, 0.5);
        for _ in 0..3 {
            block(&mut clock, &control, 24_000);
        }
        let fifth_beat = block(&mut clock, &control, 24_000);
        assert_eq!(fifth_beat.bar_number, 1);
        assert_eq!(fifth_beat.bar_start_beats, 4.0);
    }

    #[test]
    fn stopped_holds_still_and_rewind_returns_to_the_start() {
        let control = TransportControl::new(90.0, (3, 4), false);
        let mut clock = TransportClock::default();
        block(&mut clock, &control, 4_800);
        let still = block(&mut clock, &control, 4_800);
        assert_eq!(still.song_position_beats, 0.0);
        assert!(!still.flags.is_playing());
        assert_eq!((still.tsig_num, still.tsig_denom), (3, 4));
        control.set_playing(true);
        block(&mut clock, &control, 48_000);
        assert_eq!(block(&mut clock, &control, 0).song_position_beats, 1.5);
        control.rewind();
        let rewound = block(&mut clock, &control, 0);
        assert_eq!(rewound.song_position_beats, 0.0);
        assert_eq!(rewound.song_position_seconds, 0.0);
    }

    #[test]
    fn a_jump_moves_the_play_head_in_beats_and_seconds() {
        let control = TransportControl::new(120.0, (4, 4), false);
        let mut clock = TransportClock::default();
        control.jump(6.0);
        control.jump(f64::NAN);
        control.jump(-1.0);
        let moved = block(&mut clock, &control, 512);
        assert_eq!(moved.song_position_beats, 6.0);
        assert_eq!(moved.song_position_seconds, 3.0);
        assert_eq!(moved.bar_number, 1);
    }

    #[test]
    fn every_block_carries_the_steady_clock_and_the_system_time() {
        let control = TransportControl::new(120.0, (4, 4), false);
        let mut clock = TransportClock::default();
        let (event, frames) = clock.next_block(
            &control,
            256,
            48_000.0,
            BlockClock {
                steady_frames: 1_024,
                system_time_ns: 5_000_000,
            },
        );
        assert_eq!(frames, 256);
        assert_eq!(event.steady_time, Some(1_024));
        assert_eq!(event.system_time_ns, Some(5_000_000));
        // Stopped: no MIDI clock runs.
        assert_eq!(event.samples_to_next_clock, None);
    }

    #[test]
    fn the_next_midi_clock_tick_is_counted_from_the_play_head() {
        let control = TransportControl::new(125.0, (4, 4), true);
        let mut clock = TransportClock::default();
        // On a tick at the start.
        assert_eq!(
            block(&mut clock, &control, 100).samples_to_next_clock,
            Some(0)
        );
        // A tick at 125 bpm is 960 samples at 48 kHz; 100 have gone.
        assert_eq!(
            block(&mut clock, &control, 100).samples_to_next_clock,
            Some(860)
        );
    }

    #[test]
    fn recording_is_a_flag_the_plugin_sees() {
        let control = TransportControl::new(120.0, (4, 4), true);
        let mut clock = TransportClock::default();
        assert!(!block(&mut clock, &control, 64).flags.is_recording());
        control.set_recording(true);
        assert!(control.is_recording());
        assert!(block(&mut clock, &control, 64).flags.is_recording());
    }

    #[test]
    fn a_looping_play_head_ends_the_block_at_the_loop_end_and_goes_back() {
        let control = TransportControl::new(120.0, (4, 4), true);
        // One beat from beat 1: 24 000 frames at 120 bpm and 48 kHz.
        control.set_loop_region(1.0, 1.0);
        control.set_looping(true);
        control.jump(1.5);
        let mut clock = TransportClock::default();
        let (event, frames) = clock.next_block(&control, 20_000, 48_000.0, BlockClock::default());
        assert!(event.flags.is_loop_active());
        assert_eq!((event.loop_start_beats, event.loop_end_beats), (1.0, 2.0));
        assert_eq!(
            (event.loop_start_seconds, event.loop_end_seconds),
            (0.5, 1.0)
        );
        assert_eq!(event.song_position_beats, 1.5);
        // Half a beat to the end: the block stops there.
        assert_eq!(frames, 12_000);
        let (event, frames) = clock.next_block(&control, 20_000, 48_000.0, BlockClock::default());
        assert_eq!(event.song_position_beats, 1.0);
        assert_eq!(event.song_position_seconds, 0.5);
        assert_eq!(frames, 20_000);
    }

    #[test]
    fn a_play_head_past_the_loop_end_plays_on() {
        let control = TransportControl::new(120.0, (4, 4), true);
        control.set_loop_region(0.0, 1.0);
        control.set_looping(true);
        control.jump(3.0);
        let mut clock = TransportClock::default();
        let (_, frames) = clock.next_block(&control, 4_800, 48_000.0, BlockClock::default());
        assert_eq!(frames, 4_800);
        assert_eq!(block(&mut clock, &control, 0).song_position_beats, 3.2);
    }

    #[test]
    fn the_loop_is_four_bars_until_a_region_is_set_and_bad_regions_are_ignored() {
        let control = TransportControl::new(120.0, (3, 4), false);
        assert_eq!(control.loop_region(), Some((0.0, 12.0)));
        control.set_loop_region(-1.0, 4.0);
        control.set_loop_region(0.0, MIN_LOOP_BEATS / 2.0);
        control.set_loop_region(f64::NAN, 4.0);
        control.set_loop_region(0.0, f64::INFINITY);
        assert_eq!(control.loop_region(), Some((0.0, 12.0)));
        control.set_loop_region(8.0, 4.0);
        assert_eq!(control.loop_region(), Some((8.0, 12.0)));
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
            block(&mut clock, &control, 48_000);
            let next = block(&mut clock, &control, 48_000);
            assert!(next.song_position_beats.is_finite());
            assert!(next.bar_start_beats.is_finite());
            assert_eq!(next.bar_number, 0);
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
