//! The host's transport, as `time:Position` objects tell it, followed between them.
//!
//! A host sends a position when its transport does something other than play on (it
//! starts, stops, moves, or the tempo or metre changes), and some hosts send only the
//! fields that changed: each field keeps its last value until a position says otherwise,
//! and the clock plays on by itself between positions. Bars and beats in a bar count from
//! 0, as Nova's transport does; LV2's beats are the metre's beat unit, Nova's quarter
//! notes. Until a host says otherwise the transport is stopped at the start, at 120 beats
//! a minute in 4/4.

use nova_lv2_sys::time::Position;
use nova_plugin_api::{TransportEvent, TransportFlags};

/// The transport between the host's positions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Clock {
    sample_rate: f64,
    frame: f64,
    speed: f64,
    /// Beats (of the beat unit) a minute.
    beats_per_minute: f64,
    beats_per_bar: f64,
    beat_unit: f64,
    /// Beats since the song's start.
    beat: f64,
    bar: i64,
    /// Beats since the bar's start.
    bar_beat: f64,
}

impl Clock {
    pub(crate) fn new(sample_rate: f64) -> Self {
        Self {
            sample_rate,
            frame: 0.0,
            speed: 0.0,
            beats_per_minute: 120.0,
            beats_per_bar: 4.0,
            beat_unit: 4.0,
            beat: 0.0,
            bar: 0,
            bar_beat: 0.0,
        }
    }

    /// Takes what a position says; what it leaves out stays. `[realtime-safe]`
    pub(crate) fn apply(&mut self, position: &Position) {
        let positive = |value: Option<f64>| value.filter(|value| *value > 0.0);
        if let Some(frame) = position.frame {
            self.frame = frame as f64;
        }
        if let Some(speed) = position.speed {
            self.speed = speed;
        }
        if let Some(tempo) = positive(position.beats_per_minute) {
            self.beats_per_minute = tempo;
        }
        if let Some(per_bar) = positive(position.beats_per_bar) {
            self.beats_per_bar = per_bar;
        }
        if let Some(unit) = positive(position.beat_unit.map(|unit| unit as f64)) {
            self.beat_unit = unit;
        }
        match (position.beat, position.bar, position.bar_beat) {
            (Some(beat), bar, bar_beat) => {
                self.beat = beat;
                let whole = (beat / self.beats_per_bar).floor();
                self.bar = bar.unwrap_or(whole as i64);
                self.bar_beat = bar_beat.unwrap_or(beat - whole * self.beats_per_bar);
            }
            (None, Some(bar), bar_beat) => {
                self.bar = bar;
                self.bar_beat = bar_beat.unwrap_or(0.0);
                self.beat = bar as f64 * self.beats_per_bar + self.bar_beat;
            }
            (None, None, Some(bar_beat)) => {
                self.beat += bar_beat - self.bar_beat;
                self.bar_beat = bar_beat;
            }
            (None, None, None) => {}
        }
    }

    /// The transport now, as the core takes it. `[realtime-safe]`
    pub(crate) fn event(&self) -> TransportEvent {
        let to_quarters = 4.0 / self.beat_unit;
        let mut flags = TransportFlags::HAS_TEMPO
            | TransportFlags::HAS_TIME_SIGNATURE
            | TransportFlags::HAS_BEATS_TIMELINE
            | TransportFlags::HAS_SECONDS_TIMELINE;
        if self.speed > 0.0 {
            flags |= TransportFlags::IS_PLAYING;
        }
        TransportEvent {
            flags,
            tempo: self.beats_per_minute * to_quarters,
            song_position_beats: self.beat * to_quarters,
            song_position_seconds: self.frame / self.sample_rate,
            bar_start_beats: (self.beat - self.bar_beat) * to_quarters,
            bar_number: self.bar.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            tsig_num: self.beats_per_bar.round().clamp(1.0, f64::from(u16::MAX)) as u16,
            tsig_denom: self.beat_unit.round().clamp(1.0, f64::from(u16::MAX)) as u16,
            ..TransportEvent::default()
        }
    }

    /// Plays on `frames` at the current speed and tempo. `[realtime-safe]`
    pub(crate) fn advance(&mut self, frames: u32) {
        if self.speed == 0.0 || !self.speed.is_finite() {
            return;
        }
        let frames = f64::from(frames) * self.speed;
        self.frame += frames;
        let beats = frames / self.sample_rate * self.beats_per_minute / 60.0;
        self.beat += beats;
        self.bar_beat += beats;
        // In one step, whatever the host's figures: no loop on the audio thread.
        if self.bar_beat.is_finite() && self.bar_beat >= self.beats_per_bar {
            let bars = (self.bar_beat / self.beats_per_bar).floor();
            self.bar_beat -= bars * self.beats_per_bar;
            self.bar = self.bar.saturating_add(bars as i64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;

    #[test]
    fn a_position_in_eighths_reads_in_quarter_notes_and_plays_on() {
        let mut clock = Clock::new(RATE);
        let stopped = clock.event();
        assert!(!stopped.flags.is_playing());
        assert_eq!(
            (stopped.tempo, stopped.tsig_num, stopped.tsig_denom),
            (120.0, 4, 4)
        );
        // 6/8 at 240 eighths a minute, three eighths into bar 2 (counting from 0).
        clock.apply(&Position {
            frame: Some(48_000),
            speed: Some(1.0),
            beats_per_minute: Some(240.0),
            beats_per_bar: Some(6.0),
            beat_unit: Some(8),
            beat: Some(15.0),
            bar: Some(2),
            bar_beat: Some(3.0),
        });
        let event = clock.event();
        assert!(event.flags.is_playing());
        assert_eq!(event.tempo, 120.0);
        assert_eq!(event.song_position_beats, 7.5);
        assert_eq!(event.bar_start_beats, 6.0);
        assert_eq!(event.bar_number, 2);
        assert_eq!(event.song_position_seconds, 1.0);
        // Three more eighths (half a second at 240 a minute... 0.75 s) ends the bar.
        clock.advance(36_000);
        let event = clock.event();
        assert_eq!(event.bar_number, 3);
        assert_eq!(event.bar_start_beats, 9.0);
    }

    #[test]
    fn a_host_that_sends_only_what_changed_keeps_the_rest() {
        let mut clock = Clock::new(RATE);
        clock.apply(&Position {
            speed: Some(1.0),
            beats_per_minute: Some(90.0),
            bar: Some(4),
            bar_beat: Some(1.5),
            ..Position::default()
        });
        clock.apply(&Position {
            speed: Some(0.0),
            ..Position::default()
        });
        let event = clock.event();
        assert!(!event.flags.is_playing());
        assert_eq!(event.tempo, 90.0);
        assert_eq!(event.bar_number, 4);
        assert_eq!(event.song_position_beats, 17.5);
        // Stopped: it stays.
        clock.advance(48_000);
        assert_eq!(clock.event(), event);
    }
}
