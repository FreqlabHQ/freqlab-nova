//! The host's transport for LV2 plugins: a `time:Position` object on each atom input that
//! takes one (`atom:supports time:Position`), at the start of a block whenever the
//! transport did something other than play on: it started, stopped, moved or looped, or
//! the tempo or metre changed. A plugin works the frames in between out for itself.
//!
//! Beats are the metre's beat unit (`time:beatUnit`, an eighth in 6/8), as LV2 counts
//! them: the tempo too, which the host gives in quarter notes.

use nova_graph::Transport;

use super::features::map;

const ATOM: &str = "http://lv2plug.in/ns/ext/atom#";
const TIME: &str = "http://lv2plug.in/ns/ext/time#";
/// `time:Position`, the class an atom port supports to be sent positions.
pub(crate) const POSITION: &str = "http://lv2plug.in/ns/ext/time#Position";

/// The most bytes a position's body takes: the object's start, then eight properties of
/// at most 24 bytes each.
pub(crate) const POSITION_BYTES: usize = 8 + 8 * 24;

/// How far a beat may stray from where playing on put it (rounding in the host's
/// figures) and still count as playing on: about two frames at 120 beats a minute.
const BEAT_SLACK: f64 = 1e-4;

/// The URIDs a position is made of.
#[derive(Debug, Clone, Copy)]
struct Urids {
    object: u32,
    position: u32,
    frame: u32,
    speed: u32,
    bar: u32,
    bar_beat: u32,
    beat: u32,
    beat_unit: u32,
    beats_per_bar: u32,
    beats_per_minute: u32,
    int: u32,
    long: u32,
    float: u32,
    double: u32,
}

impl Urids {
    fn new() -> Self {
        let atom = |name: &str| map(&format!("{ATOM}{name}"));
        let time = |name: &str| map(&format!("{TIME}{name}"));
        Self {
            object: atom("Object"),
            position: map(POSITION),
            frame: time("frame"),
            speed: time("speed"),
            bar: time("bar"),
            bar_beat: time("barBeat"),
            beat: time("beat"),
            beat_unit: time("beatUnit"),
            beats_per_bar: time("beatsPerBar"),
            beats_per_minute: time("beatsPerMinute"),
            int: atom("Int"),
            long: atom("Long"),
            float: atom("Float"),
            double: atom("Double"),
        }
    }
}

/// Where the song is in bars and beats.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Beats {
    /// Since the song's start.
    beat: f64,
    bar: i64,
    /// Since the bar's start.
    bar_beat: f64,
}

/// What the host's transport says, as a position tells it: the parts the host knows.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Position {
    frame: Option<i64>,
    /// 1 playing, 0 stopped.
    speed: f32,
    /// Beats (of the beat unit) a minute.
    tempo: Option<f64>,
    /// Beats a bar and the beat unit (4 a quarter, 8 an eighth).
    metre: Option<(u16, u16)>,
    beats: Option<Beats>,
}

impl Position {
    fn of(transport: &Transport, sample_rate: f64) -> Self {
        let metre = transport
            .time_signature
            .filter(|(numerator, denominator)| *numerator > 0 && *denominator > 0);
        let (per_bar, unit) = metre.map_or((4.0, 4.0), |(numerator, denominator)| {
            (f64::from(numerator), f64::from(denominator))
        });
        // Quarter notes to the metre's beats.
        let to_beats = unit / 4.0;
        let quarters_a_minute = transport
            .tempo
            .filter(|tempo| tempo.is_finite() && *tempo > 0.0);
        let quarters = transport.position_beats.filter(|beats| beats.is_finite());
        let seconds = transport
            .position_seconds
            .filter(|seconds| seconds.is_finite())
            .or_else(|| Some(quarters? * 60.0 / quarters_a_minute?));
        let beats = quarters.map(|quarters| {
            let beat = quarters * to_beats;
            match (transport.bar_start_beats, transport.bar_number) {
                (Some(start), Some(bar)) if start.is_finite() => Beats {
                    beat,
                    bar: i64::from(bar),
                    bar_beat: ((quarters - start) * to_beats).max(0.0),
                },
                _ => {
                    let bar = (beat / per_bar).floor();
                    Beats {
                        beat,
                        bar: bar as i64,
                        bar_beat: beat - bar * per_bar,
                    }
                }
            }
        });
        Self {
            frame: seconds.map(|seconds| (seconds * sample_rate).round() as i64),
            speed: if transport.playing { 1.0 } else { 0.0 },
            tempo: quarters_a_minute.map(|tempo| tempo * to_beats),
            metre,
            beats,
        }
    }

    /// Where this position is `frames` later, played on at its speed and tempo.
    fn played_on(mut self, frames: u32, sample_rate: f64) -> Self {
        let speed = f64::from(self.speed);
        if let Some(frame) = &mut self.frame {
            *frame = frame.saturating_add((f64::from(frames) * speed) as i64);
        }
        if let (Some(beats), Some(tempo)) = (&mut self.beats, self.tempo) {
            let gone = f64::from(frames) / sample_rate * tempo / 60.0 * speed;
            let per_bar = self
                .metre
                .map_or(4.0, |(numerator, _)| f64::from(numerator));
            beats.beat += gone;
            beats.bar_beat += gone;
            // In one step, whatever the host's figures: no loop on the audio thread.
            if beats.bar_beat.is_finite() && beats.bar_beat >= per_bar {
                let bars = (beats.bar_beat / per_bar).floor();
                beats.bar_beat = beats.bar_beat.rem_euclid(per_bar);
                beats.bar = beats.bar.saturating_add(bars as i64);
            }
        }
        self
    }

    /// Whether `now` is where playing on from this one got to.
    fn continues_to(&self, now: &Self) -> bool {
        let frames_match = match (self.frame, now.frame) {
            (Some(expected), Some(frame)) => expected.abs_diff(frame) <= 1,
            (expected, frame) => expected.is_none() && frame.is_none(),
        };
        let beats_match = match (self.beats, now.beats) {
            (Some(expected), Some(beats)) => {
                expected.bar == beats.bar
                    && (expected.beat - beats.beat).abs() <= BEAT_SLACK
                    && (expected.bar_beat - beats.bar_beat).abs() <= BEAT_SLACK
            }
            (expected, beats) => expected.is_none() && beats.is_none(),
        };
        self.speed == now.speed
            && self.tempo == now.tempo
            && self.metre == now.metre
            && frames_match
            && beats_match
    }

    /// Writes this position's object body into `body`, which has room for it.
    fn write(&self, urids: &Urids, body: &mut Vec<u8>) {
        body.extend_from_slice(&0_u32.to_ne_bytes());
        body.extend_from_slice(&urids.position.to_ne_bytes());
        if let Some(frame) = self.frame {
            property(body, urids.frame, urids.long, &frame.to_ne_bytes());
        }
        property(body, urids.speed, urids.float, &self.speed.to_ne_bytes());
        if let Some(tempo) = self.tempo {
            let tempo = tempo as f32;
            property(
                body,
                urids.beats_per_minute,
                urids.float,
                &tempo.to_ne_bytes(),
            );
        }
        if let Some((per_bar, unit)) = self.metre {
            let per_bar = f32::from(per_bar);
            property(
                body,
                urids.beats_per_bar,
                urids.float,
                &per_bar.to_ne_bytes(),
            );
            let unit = i32::from(unit);
            property(body, urids.beat_unit, urids.int, &unit.to_ne_bytes());
        }
        if let Some(beats) = self.beats {
            property(body, urids.beat, urids.double, &beats.beat.to_ne_bytes());
            property(body, urids.bar, urids.long, &beats.bar.to_ne_bytes());
            let bar_beat = beats.bar_beat as f32;
            property(body, urids.bar_beat, urids.float, &bar_beat.to_ne_bytes());
        }
    }
}

/// Appends a property (its key, no context, an atom of type `kind`) to an object body,
/// padded to 8 bytes.
fn property(body: &mut Vec<u8>, key: u32, kind: u32, value: &[u8]) {
    body.extend_from_slice(&key.to_ne_bytes());
    body.extend_from_slice(&0_u32.to_ne_bytes());
    body.extend_from_slice(&(value.len() as u32).to_ne_bytes());
    body.extend_from_slice(&kind.to_ne_bytes());
    body.extend_from_slice(value);
    body.resize(body.len().next_multiple_of(8), 0);
}

/// Follows the host's transport for one running instance and says when its plugin is to
/// be told where it is.
#[derive(Debug)]
pub(crate) struct Clock {
    urids: Urids,
    sample_rate: f64,
    /// Where the last block's transport played on to: the start of this block, if nothing
    /// but playing on happened.
    expected: Option<Position>,
    /// The position to send, made once with room for any.
    body: Vec<u8>,
}

impl Clock {
    pub(crate) fn new(sample_rate: f64) -> Self {
        Self {
            urids: Urids::new(),
            sample_rate,
            expected: None,
            body: Vec::with_capacity(POSITION_BYTES),
        }
    }

    /// The position for a block of `frames` under `transport`, as an atom's type and
    /// body, when the plugin has to be told it (the first block with a transport, and
    /// each after one that didn't just play on). Doesn't allocate.
    pub(crate) fn tell(
        &mut self,
        transport: Option<&Transport>,
        frames: u32,
    ) -> Option<(u32, &[u8])> {
        let Some(transport) = transport else {
            self.expected = None;
            return None;
        };
        let now = Position::of(transport, self.sample_rate);
        let told = !self
            .expected
            .is_some_and(|expected| expected.continues_to(&now));
        self.expected = Some(now.played_on(frames, self.sample_rate));
        if !told {
            return None;
        }
        self.body.clear();
        now.write(&self.urids, &mut self.body);
        Some((self.urids.object, &self.body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;

    fn playing_at(quarters: f64) -> Transport {
        Transport {
            playing: true,
            tempo: Some(120.0),
            position_beats: Some(quarters),
            position_seconds: Some(quarters / 2.0),
            time_signature: Some((6, 8)),
            ..Transport::default()
        }
    }

    /// A property's value in a body `Position::write` made.
    fn value(body: &[u8], key: u32) -> Option<&[u8]> {
        let word = |at: usize| u32::from_ne_bytes(body[at..at + 4].try_into().unwrap());
        let mut at = 8;
        while at + 16 <= body.len() {
            let size = word(at + 8) as usize;
            if word(at) == key {
                return Some(&body[at + 16..at + 16 + size]);
            }
            at = (at + 16 + size).next_multiple_of(8);
        }
        None
    }

    #[test]
    fn the_plugin_is_told_when_the_transport_does_more_than_play_on() {
        let mut clock = Clock::new(RATE);
        let urids = clock.urids;
        // 1.5 quarters in, at 120 quarters a minute in 6/8.
        let (kind, body) = clock.tell(Some(&playing_at(1.5)), 480).unwrap();
        assert_eq!(kind, urids.object);
        assert!(body.len() <= POSITION_BYTES);
        let float = |key| f32::from_ne_bytes(value(body, key).unwrap().try_into().unwrap());
        assert_eq!(float(urids.beats_per_minute), 240.0, "eighths a minute");
        assert_eq!(float(urids.bar_beat), 3.0, "three eighths into the bar");
        assert_eq!(float(urids.speed), 1.0);
        assert_eq!(
            i64::from_ne_bytes(value(body, urids.frame).unwrap().try_into().unwrap()),
            36_000
        );
        // 480 frames later: 0.02 quarters on, nothing to tell.
        assert!(clock.tell(Some(&playing_at(1.52)), 480).is_none());
        // Moved, stopped, a new tempo: told each time.
        assert!(clock.tell(Some(&playing_at(8.0)), 480).is_some());
        let mut stopped = playing_at(8.02);
        stopped.playing = false;
        assert!(clock.tell(Some(&stopped), 480).is_some());
        assert!(clock.tell(Some(&stopped), 480).is_none(), "stays stopped");
        let mut faster = stopped;
        faster.tempo = Some(140.0);
        assert!(clock.tell(Some(&faster), 480).is_some());
        // No transport, then one again: told afresh.
        assert!(clock.tell(None, 480).is_none());
        assert!(clock.tell(Some(&faster), 480).is_some());
    }

    #[test]
    fn wild_figures_from_the_host_take_no_time() {
        let mut clock = Clock::new(RATE);
        let mut wild = playing_at(1e300);
        wild.bar_start_beats = Some(-1e300);
        wild.bar_number = Some(i32::MAX);
        wild.position_seconds = Some(1e300);
        // Told, and the next block compared with where it played on to, at once.
        assert!(clock.tell(Some(&wild), 480).is_some());
        clock.tell(Some(&wild), 480);
    }

    #[test]
    fn playing_on_crosses_into_the_next_bar() {
        let near_the_end = Position::of(&playing_at(2.99), RATE);
        let later = near_the_end.played_on(480, RATE);
        let beats = later.beats.unwrap();
        assert_eq!(beats.bar, 1);
        assert!(beats.bar_beat < 0.1, "{beats:?}");
        assert!(later.continues_to(&Position::of(&playing_at(3.01), RATE)));
    }
}
