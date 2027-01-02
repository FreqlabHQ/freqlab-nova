//! `time:Position` objects: where a host's transport is, sent on an atom input that
//! supports them.
//!
//! Hosts differ in what they send: an `atom:Object` or the deprecated `atom:Blank`, any
//! numeric type for any field, and only the fields they know. [`Position::read`] takes all
//! of that; [`Position::write`] sends one fixed shape (the types the time ontology's own
//! examples use).
//!
//! Bars and beats within a bar count from 0. Beats are the metre's beat unit
//! (`time:beatUnit`, an eighth in 6/8), tempo too.

use crate::atom::{NumberTypes, object_class, properties, push_property, start_object};
use crate::uris;

/// The most bytes a position's body takes: the object's start, then eight properties of
/// at most 24 bytes each.
pub const POSITION_BYTES: usize = 8 + 8 * 24;

/// The URIDs a position is made of.
#[derive(Debug, Clone, Copy)]
pub struct Urids {
    /// `atom:Object`.
    pub object: u32,
    /// `atom:Blank`.
    pub blank: u32,
    /// `time:Position`.
    pub position: u32,
    /// `time:frame`.
    pub frame: u32,
    /// `time:speed`.
    pub speed: u32,
    /// `time:bar`.
    pub bar: u32,
    /// `time:barBeat`.
    pub bar_beat: u32,
    /// `time:beat`.
    pub beat: u32,
    /// `time:beatUnit`.
    pub beat_unit: u32,
    /// `time:beatsPerBar`.
    pub beats_per_bar: u32,
    /// `time:beatsPerMinute`.
    pub beats_per_minute: u32,
    /// The numeric atom types.
    pub numbers: NumberTypes,
}

impl Urids {
    /// Maps every URI a position uses with `map`.
    pub fn new(mut map: impl FnMut(&str) -> u32) -> Self {
        Self {
            object: map(uris::atom::OBJECT),
            blank: map(uris::atom::BLANK),
            position: map(uris::time::POSITION),
            frame: map(uris::time::FRAME),
            speed: map(uris::time::SPEED),
            bar: map(uris::time::BAR),
            bar_beat: map(uris::time::BAR_BEAT),
            beat: map(uris::time::BEAT),
            beat_unit: map(uris::time::BEAT_UNIT),
            beats_per_bar: map(uris::time::BEATS_PER_BAR),
            beats_per_minute: map(uris::time::BEATS_PER_MINUTE),
            numbers: NumberTypes {
                int: map(uris::atom::INT),
                long: map(uris::atom::LONG),
                float: map(uris::atom::FLOAT),
                double: map(uris::atom::DOUBLE),
                boolean: map(uris::atom::BOOL),
            },
        }
    }
}

/// A `time:Position`: the fields a host sent, `None` for those it left out.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Position {
    /// `time:frame`: frames since the song's start.
    pub frame: Option<i64>,
    /// `time:speed`: 1 playing, 0 stopped (other values are varispeed or scrubbing).
    pub speed: Option<f64>,
    /// `time:beatsPerMinute`, in beat units.
    pub beats_per_minute: Option<f64>,
    /// `time:beatsPerBar`.
    pub beats_per_bar: Option<f64>,
    /// `time:beatUnit`: 4 a quarter, 8 an eighth.
    pub beat_unit: Option<i64>,
    /// `time:beat`: beats since the song's start.
    pub beat: Option<f64>,
    /// `time:bar`: bars since the song's start.
    pub bar: Option<i64>,
    /// `time:barBeat`: beats since the bar's start.
    pub bar_beat: Option<f64>,
}

impl Position {
    /// The position an atom of type `kind` with `body` carries, if it is one: an object
    /// or blank of class `time:Position`. Fields of a type that isn't a number are left
    /// out. Doesn't allocate.
    pub fn read(urids: &Urids, kind: u32, body: &[u8]) -> Option<Self> {
        if kind != urids.object && kind != urids.blank {
            return None;
        }
        if object_class(body)? != urids.position {
            return None;
        }
        let mut position = Self::default();
        for (key, value_type, value) in properties(body) {
            let Some(number) = urids
                .numbers
                .read(value_type, value)
                .filter(|n| n.is_finite())
            else {
                continue;
            };
            if key == urids.frame {
                position.frame = Some(number as i64);
            } else if key == urids.speed {
                position.speed = Some(number);
            } else if key == urids.beats_per_minute {
                position.beats_per_minute = Some(number);
            } else if key == urids.beats_per_bar {
                position.beats_per_bar = Some(number);
            } else if key == urids.beat_unit {
                position.beat_unit = Some(number as i64);
            } else if key == urids.beat {
                position.beat = Some(number);
            } else if key == urids.bar {
                position.bar = Some(number as i64);
            } else if key == urids.bar_beat {
                position.bar_beat = Some(number);
            }
        }
        Some(position)
    }

    /// Writes this position's object body into `body`: `time:frame` and `time:bar` as
    /// `atom:Long`, `time:beatUnit` as `atom:Int`, `time:beat` as `atom:Double`, the rest as
    /// `atom:Float`. Allocates only beyond `body`'s capacity, which [`POSITION_BYTES`] is
    /// enough for.
    pub fn write(&self, urids: &Urids, body: &mut Vec<u8>) {
        let numbers = urids.numbers;
        let float = |body: &mut Vec<u8>, key, value: f64| {
            push_property(body, key, numbers.float, &(value as f32).to_ne_bytes());
        };
        start_object(body, urids.position);
        if let Some(frame) = self.frame {
            push_property(body, urids.frame, numbers.long, &frame.to_ne_bytes());
        }
        if let Some(speed) = self.speed {
            float(body, urids.speed, speed);
        }
        if let Some(tempo) = self.beats_per_minute {
            float(body, urids.beats_per_minute, tempo);
        }
        if let Some(per_bar) = self.beats_per_bar {
            float(body, urids.beats_per_bar, per_bar);
        }
        if let Some(unit) = self.beat_unit {
            let unit = i32::try_from(unit).unwrap_or(i32::MAX);
            push_property(body, urids.beat_unit, numbers.int, &unit.to_ne_bytes());
        }
        if let Some(beat) = self.beat {
            push_property(body, urids.beat, numbers.double, &beat.to_ne_bytes());
        }
        if let Some(bar) = self.bar {
            push_property(body, urids.bar, numbers.long, &bar.to_ne_bytes());
        }
        if let Some(bar_beat) = self.bar_beat {
            float(body, urids.bar_beat, bar_beat);
        }
    }

    /// `newer` over this one: the fields `newer` has replace these, the others stay (a host
    /// may send only what changed).
    pub fn updated(self, newer: &Self) -> Self {
        Self {
            frame: newer.frame.or(self.frame),
            speed: newer.speed.or(self.speed),
            beats_per_minute: newer.beats_per_minute.or(self.beats_per_minute),
            beats_per_bar: newer.beats_per_bar.or(self.beats_per_bar),
            beat_unit: newer.beat_unit.or(self.beat_unit),
            beat: newer.beat.or(self.beat),
            bar: newer.bar.or(self.bar),
            bar_beat: newer.bar_beat.or(self.bar_beat),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urids() -> Urids {
        let mut next = 0;
        let mut known: Vec<String> = Vec::new();
        Urids::new(|uri| {
            if let Some(index) = known.iter().position(|seen| seen == uri) {
                return index as u32 + 1;
            }
            known.push(uri.to_owned());
            next += 1;
            next
        })
    }

    #[test]
    fn a_written_position_reads_back_whole() {
        let urids = urids();
        let position = Position {
            frame: Some(48_000),
            speed: Some(1.0),
            beats_per_minute: Some(240.0),
            beats_per_bar: Some(6.0),
            beat_unit: Some(8),
            beat: Some(3.25),
            bar: Some(2),
            bar_beat: Some(1.5),
        };
        let mut body = Vec::with_capacity(POSITION_BYTES);
        position.write(&urids, &mut body);
        assert!(body.len() <= POSITION_BYTES);
        assert_eq!(Position::read(&urids, urids.object, &body), Some(position));
        assert_eq!(Position::read(&urids, urids.blank, &body), Some(position));
        assert_eq!(Position::read(&urids, urids.numbers.int, &body), None);
    }

    #[test]
    fn numbers_of_any_type_are_read_and_missing_fields_keep_the_last_value() {
        let urids = urids();
        let mut body = Vec::new();
        start_object(&mut body, urids.position);
        // Carla's shape: bar and beat unit as Long and Int, tempo as a Float, the beat in
        // the bar as a Double.
        push_property(
            &mut body,
            urids.bar,
            urids.numbers.long,
            &3_i64.to_ne_bytes(),
        );
        push_property(
            &mut body,
            urids.beat_unit,
            urids.numbers.int,
            &4_i32.to_ne_bytes(),
        );
        push_property(
            &mut body,
            urids.bar_beat,
            urids.numbers.double,
            &2.5_f64.to_ne_bytes(),
        );
        push_property(
            &mut body,
            urids.beats_per_minute,
            urids.numbers.int,
            &90_i32.to_ne_bytes(),
        );
        push_property(
            &mut body,
            urids.speed,
            urids.numbers.float,
            &f32::NAN.to_ne_bytes(),
        );
        let read = Position::read(&urids, urids.blank, &body).unwrap();
        assert_eq!(read.bar, Some(3));
        assert_eq!(read.bar_beat, Some(2.5));
        assert_eq!(read.beats_per_minute, Some(90.0));
        assert_eq!(read.speed, None, "not a finite number");
        let before = Position {
            speed: Some(1.0),
            frame: Some(10),
            ..Position::default()
        };
        let after = before.updated(&read);
        assert_eq!(
            (after.speed, after.frame, after.bar),
            (Some(1.0), Some(10), Some(3))
        );
    }

    #[test]
    fn another_class_or_a_short_body_is_no_position() {
        let urids = urids();
        let mut body = Vec::new();
        start_object(&mut body, urids.frame);
        assert_eq!(Position::read(&urids, urids.object, &body), None);
        assert_eq!(Position::read(&urids, urids.object, &[0, 0]), None);
    }
}
