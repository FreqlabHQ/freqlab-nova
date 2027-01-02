//! An arpeggiator: the held notes played one at a time, in time with the host's beat.

/// The order an [`Arpeggiator`] plays the held notes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArpMode {
    /// Lowest to highest, then again.
    #[default]
    Up,
    /// Highest to lowest.
    Down,
    /// Up then down, the ends played once.
    UpDown,
    /// Down then up, the ends played once.
    DownUp,
    /// In the order the keys were pressed.
    AsPlayed,
    /// Any held note, at random.
    Random,
}

/// A note an [`Arpeggiator`] starts or stops.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArpNote {
    /// The frame in the block where it happens.
    pub offset: u32,
    /// The key, 0 to 127.
    pub key: u8,
    /// The velocity it was held with, 0 to 1 (0 for a note off).
    pub velocity: f32,
    /// True for a note on, false for a note off.
    pub on: bool,
}

/// The most keys held at once.
const MAX_HELD: usize = 32;

/// Plays the held notes one at a time, a step every [`set_rate`](Self::set_rate) beats, in
/// time with the host's transport: steps fall on multiples of the rate, so the pattern stays
/// on the beat whatever the block size. Feed it note ons and offs, and call
/// [`process`](Self::process) each block with the transport's position; it says which notes to
/// start and stop. Allocates nothing.
#[derive(Debug, Clone)]
pub struct Arpeggiator {
    /// Held keys and velocities, in the order pressed.
    held: [(u8, f32); MAX_HELD],
    count: usize,
    mode: ArpMode,
    octaves: u8,
    rate: f64,
    gate: f64,
    /// Where in the pattern the next step is, and which way an up-down pattern moves.
    step: usize,
    /// The sounding note, and the beat it stops at.
    sounding: Option<(u8, f64)>,
    /// The beat the last block ended at, to notice the transport jumping.
    last_beat: Option<f64>,
    /// The beat of the next step, carried from block to block so a step on a block boundary
    /// plays once; worked out again after a jump or a new rate.
    next_step: Option<f64>,
    rng: u32,
}

impl Default for Arpeggiator {
    fn default() -> Self {
        Self::new()
    }
}

impl Arpeggiator {
    /// Up, one octave, sixteenth notes (a quarter beat), gate 0.5.
    pub fn new() -> Self {
        Self {
            held: [(0, 0.0); MAX_HELD],
            count: 0,
            mode: ArpMode::Up,
            octaves: 1,
            rate: 0.25,
            gate: 0.5,
            step: 0,
            sounding: None,
            last_beat: None,
            next_step: None,
            rng: 0x2545_f491,
        }
    }

    /// The order notes play in.
    pub fn set_mode(&mut self, mode: ArpMode) {
        self.mode = mode;
    }

    /// How many octaves the pattern climbs through, 1 to 4.
    pub fn set_octaves(&mut self, octaves: u8) {
        self.octaves = octaves.clamp(1, 4);
    }

    /// Beats between steps: 0.25 for sixteenths, 0.5 for eighths, 1/3 for eighth triplets
    /// (1/64 to 4 beats).
    pub fn set_rate(&mut self, beats: f64) {
        if beats.is_finite() {
            self.rate = beats.clamp(1.0 / 64.0, 4.0);
            self.next_step = None;
        }
    }

    /// How much of each step a note lasts, 0.05 to 1 (legato).
    pub fn set_gate(&mut self, gate: f32) {
        if gate.is_finite() {
            self.gate = f64::from(gate.clamp(0.05, 1.0));
        }
    }

    /// A key pressed: it joins the pattern from the next step. Ignored past 32 keys.
    pub fn note_on(&mut self, key: u8, velocity: f32) {
        let key = key.min(127);
        if self.held[..self.count].iter().any(|(held, _)| *held == key) || self.count == MAX_HELD {
            return;
        }
        self.held[self.count] = (key, velocity.clamp(0.0, 1.0));
        self.count += 1;
    }

    /// A key released: it leaves the pattern (a note it's playing ends at its time).
    pub fn note_off(&mut self, key: u8) {
        if let Some(index) = self.held[..self.count]
            .iter()
            .position(|(held, _)| *held == key)
        {
            self.held.copy_within(index + 1..self.count, index);
            self.count -= 1;
        }
    }

    /// Every key released.
    pub fn clear(&mut self) {
        self.count = 0;
    }

    /// The keys held, in the order pressed.
    pub fn held(&self) -> impl Iterator<Item = u8> + '_ {
        self.held[..self.count].iter().map(|(key, _)| *key)
    }

    /// Runs a block of `frames` samples starting at `beat` (the transport's position, in
    /// quarter notes) at `tempo` beats a minute, calling `emit` with each note to start or
    /// stop, in time order. A transport that jumped (looped, or was moved) ends the sounding
    /// note and starts the pattern again. While the host's transport is stopped, pass a beat
    /// of the plugin's own that keeps counting, to arpeggiate anyway.
    pub fn process(
        &mut self,
        beat: f64,
        tempo: f64,
        sample_rate: f64,
        frames: u32,
        mut emit: impl FnMut(ArpNote),
    ) {
        if !(beat.is_finite() && tempo > 0.0 && sample_rate > 0.0) || frames == 0 {
            return;
        }
        let per_frame = tempo / 60.0 / sample_rate;
        let end = beat + per_frame * f64::from(frames);
        let at = |when: f64| (((when - beat) / per_frame).round() as u32).min(frames - 1);
        let jumped = self
            .last_beat
            .is_some_and(|last| (beat - last).abs() > per_frame * 2.0);
        if jumped {
            self.stop(0, &mut emit);
            self.step = 0;
            self.next_step = None;
        }
        self.last_beat = Some(end);
        // The first step on or after `beat` (a hair before counts: rounding).
        let mut next = self
            .next_step
            .unwrap_or_else(|| (beat / self.rate - 1e-9).ceil() * self.rate);
        loop {
            // A sounding note that ends before the next step (or the block's end) ends.
            if let Some((_, off)) = self.sounding
                && off < end
                && off <= next
            {
                self.stop(at(off.max(beat)), &mut emit);
            }
            if next >= end {
                break;
            }
            self.stop(at(next), &mut emit);
            if let Some((key, velocity)) = self.next_note() {
                emit(ArpNote {
                    offset: at(next),
                    key,
                    velocity,
                    on: true,
                });
                self.sounding = Some((key, next + self.rate * self.gate));
            }
            next += self.rate;
        }
        self.next_step = Some(next);
    }

    /// Ends the sounding note at `offset`, if there is one.
    fn stop(&mut self, offset: u32, emit: &mut impl FnMut(ArpNote)) {
        if let Some((key, _)) = self.sounding.take() {
            emit(ArpNote {
                offset,
                key,
                velocity: 0.0,
                on: false,
            });
        }
    }

    /// The pattern's next key and its velocity, or `None` with nothing held.
    fn next_note(&mut self) -> Option<(u8, f32)> {
        if self.count == 0 {
            self.step = 0;
            return None;
        }
        let mut sorted = self.held;
        sorted[..self.count].sort_unstable_by_key(|(key, _)| *key);
        let notes = self.count * usize::from(self.octaves);
        // Index `i` of the pattern climbing through the octaves, lowest first.
        let climbing = |i: usize| {
            let (key, velocity) = sorted[i % self.count];
            (
                (key as usize + 12 * (i / self.count)).min(127) as u8,
                velocity,
            )
        };
        let bounce = (2 * notes).saturating_sub(2).max(1);
        let note = match self.mode {
            ArpMode::Up => climbing(self.step % notes),
            ArpMode::Down => climbing(notes - 1 - self.step % notes),
            ArpMode::UpDown | ArpMode::DownUp => {
                let along = self.step % bounce;
                let index = if along < notes { along } else { bounce - along };
                let index = index.min(notes - 1);
                climbing(if self.mode == ArpMode::UpDown {
                    index
                } else {
                    notes - 1 - index
                })
            }
            ArpMode::AsPlayed => {
                let i = self.step % notes;
                let (key, velocity) = self.held[i % self.count];
                (
                    (key as usize + 12 * (i / self.count)).min(127) as u8,
                    velocity,
                )
            }
            ArpMode::Random => {
                self.rng ^= self.rng << 13;
                self.rng ^= self.rng >> 17;
                self.rng ^= self.rng << 5;
                climbing(self.rng as usize % notes)
            }
        };
        self.step = self.step.wrapping_add(1);
        Some(note)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The note ons over `blocks` blocks of 480 frames at 120 BPM, 48 kHz (a sixteenth is
    /// 6000 frames).
    fn ons(arp: &mut Arpeggiator, blocks: u32) -> Vec<(u64, u8)> {
        let mut heard = Vec::new();
        let per_frame = 120.0 / 60.0 / 48_000.0;
        for block in 0..blocks {
            let start = u64::from(block) * 480;
            arp.process(start as f64 * per_frame, 120.0, 48_000.0, 480, |note| {
                if note.on {
                    heard.push((start + u64::from(note.offset), note.key));
                }
            });
        }
        heard
    }

    #[test]
    fn up_plays_the_held_notes_lowest_first_on_each_sixteenth() {
        let mut arp = Arpeggiator::new();
        for key in [64, 60, 67] {
            arp.note_on(key, 0.8);
        }
        let heard = ons(&mut arp, 50);
        assert_eq!(
            heard,
            [(0, 60), (6000, 64), (12000, 67), (18000, 60)],
            "on the beat grid, whatever the block size"
        );
    }

    #[test]
    fn a_step_on_a_block_boundary_plays_once() {
        // Blocks of 6000 frames: every sixteenth falls exactly on a block's first frame.
        let mut arp = Arpeggiator::new();
        arp.note_on(60, 1.0);
        let per_frame = 120.0 / 60.0 / 48_000.0;
        let mut ons = Vec::new();
        for block in 0..8u64 {
            let start = block * 6000;
            arp.process(start as f64 * per_frame, 120.0, 48_000.0, 6000, |note| {
                if note.on {
                    ons.push(start + u64::from(note.offset));
                }
            });
        }
        assert_eq!(ons, (0..8).map(|step| step * 6000).collect::<Vec<_>>());
    }

    #[test]
    fn the_modes_order_the_notes_through_the_octaves() {
        let play = |mode, octaves| {
            let mut arp = Arpeggiator::new();
            arp.set_mode(mode);
            arp.set_octaves(octaves);
            arp.set_rate(1.0 / 64.0);
            for key in [62, 60] {
                arp.note_on(key, 1.0);
            }
            ons(&mut arp, 40)
                .into_iter()
                .map(|(_, key)| key)
                .take(6)
                .collect::<Vec<_>>()
        };
        assert_eq!(play(ArpMode::Up, 2), [60, 62, 72, 74, 60, 62]);
        assert_eq!(play(ArpMode::Down, 1), [62, 60, 62, 60, 62, 60]);
        assert_eq!(play(ArpMode::UpDown, 2), [60, 62, 72, 74, 72, 62]);
        assert_eq!(play(ArpMode::DownUp, 2), [74, 72, 62, 60, 62, 72]);
        assert_eq!(play(ArpMode::AsPlayed, 1), [62, 60, 62, 60, 62, 60]);
        assert!(
            play(ArpMode::Random, 1)
                .iter()
                .all(|key| [60, 62].contains(key))
        );
    }

    #[test]
    fn every_note_on_has_its_note_off_and_releasing_all_keys_stops_the_pattern() {
        let mut arp = Arpeggiator::new();
        arp.set_gate(0.5);
        arp.note_on(60, 1.0);
        let mut events = Vec::new();
        let per_frame = 120.0 / 60.0 / 48_000.0;
        for block in 0..30u32 {
            if block == 20 {
                arp.note_off(60);
            }
            let start = u64::from(block) * 480;
            arp.process(start as f64 * per_frame, 120.0, 48_000.0, 480, |note| {
                events.push((start + u64::from(note.offset), note.on));
            });
        }
        // On at 0, off half a step later (3000 frames), on at 6000, off at 9000.
        assert_eq!(
            events,
            [(0, true), (3000, false), (6000, true), (9000, false)]
        );
    }

    #[test]
    fn a_transport_jump_ends_the_sounding_note() {
        let mut arp = Arpeggiator::new();
        arp.set_gate(1.0);
        arp.note_on(60, 1.0);
        let mut events = Vec::new();
        arp.process(0.0, 120.0, 48_000.0, 480, |note| events.push(note.on));
        arp.process(8.0, 120.0, 48_000.0, 480, |note| events.push(note.on));
        assert_eq!(events, [true, false, true]);
        assert_eq!(arp.held().collect::<Vec<_>>(), [60]);
    }
}
