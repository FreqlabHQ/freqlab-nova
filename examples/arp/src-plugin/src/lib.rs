//! An arpeggiator: plays the held notes one at a time, in time with the host's tempo (else
//! the `tempo` parameter). Notes in, notes out, no audio; controllers, pitch bend, pressure
//! and SysEx pass through. A program change picks the mode, and the step pattern is plugin
//! data that MIDI-CI devices can read and set as the `X-ArpPattern` property.

nova::include_generated!();

use nova::plugin::midi::{MidiCi, MidiCiHandler, MidiCiSupport, PropertyContext, PropertyStatus};
use nova::plugin::{ChoiceParam, Data};
use nova::prelude::{Block, DataMap, Dsp, DspContext, Event, EventKind};
use nova_generated::choice::Mode;
use nova_generated::param_index as p;

const MAX_HELD: usize = 32;
/// The longest pattern, in steps.
pub const MAX_STEPS: usize = 32;
/// The pattern's MIDI-CI property exchange resource.
pub const PATTERN_PROPERTY: &str = "X-ArpPattern";

/// A step pattern prepared on the main thread from the plugin data.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pattern {
    /// Each step's offset in semitones, or `None` for a rest.
    pub steps: [Option<i8>; MAX_STEPS],
    /// How many of `steps` the pattern uses.
    pub len: usize,
}

impl Default for Pattern {
    fn default() -> Self {
        // Root, fifth, octave, fifth.
        let mut steps = [None; MAX_STEPS];
        for (step, offset) in [0, 7, 12, 7].into_iter().enumerate() {
            steps[step] = Some(offset);
        }
        Self { steps, len: 4 }
    }
}

impl Pattern {
    /// Reads `data.pattern`: an array of semitone offsets (-48..=48) or nulls.
    pub fn from_data(data: &DataMap) -> Option<Self> {
        let list = data.get("pattern")?.as_array()?;
        let mut pattern = Self {
            steps: [None; MAX_STEPS],
            len: list.len().clamp(1, MAX_STEPS),
        };
        for (step, value) in list.iter().take(MAX_STEPS).enumerate() {
            pattern.steps[step] = value.as_i64().map(|offset| offset.clamp(-48, 48) as i8);
        }
        Some(pattern)
    }
}

/// The plugin.
#[derive(Debug)]
pub struct Arp {
    sample_rate: f64,
    held: [u8; MAX_HELD],
    held_count: usize,
    velocity: f32,
    pattern: Data,
    /// Samples until the next step.
    until_step: f64,
    /// Samples until the current note's off, if one is sounding.
    until_off: Option<f64>,
    playing: Option<u8>,
    step: usize,
    program_mode: Option<Mode>,
    last_mode_param: Mode,
    was_playing: bool,
}

impl Arp {
    fn mode(&self) -> Mode {
        self.program_mode.unwrap_or(self.last_mode_param)
    }

    fn hold(&mut self, key: u8, velocity: f32) {
        if self.held[..self.held_count].contains(&key) || self.held_count == MAX_HELD {
            return;
        }
        let at = self.held[..self.held_count].partition_point(|&held| held < key);
        self.held.copy_within(at..self.held_count, at + 1);
        self.held[at] = key;
        self.held_count += 1;
        self.velocity = velocity;
    }

    fn release(&mut self, key: u8) {
        if let Some(at) = self.held[..self.held_count]
            .iter()
            .position(|&held| held == key)
        {
            self.held.copy_within(at + 1..self.held_count, at);
            self.held_count -= 1;
        }
    }

    /// The key the arpeggio plays at the current step (`None` for a rest).
    fn key_for_step(&self, octaves: usize) -> Option<u8> {
        let held = &self.held[..self.held_count];
        let span = held.len() * octaves;
        if span == 0 {
            return None;
        }
        let note_at =
            |index: usize| held[index % held.len()] as i32 + 12 * (index / held.len()) as i32;
        let key = match self.mode() {
            Mode::Up => note_at(self.step % span),
            Mode::Down => note_at(span - 1 - self.step % span),
            Mode::UpDown => {
                // Up then down without repeating the ends.
                let cycle = (2 * span).saturating_sub(2).max(1);
                let position = self.step % cycle;
                let index = if position < span {
                    position
                } else {
                    cycle - position
                };
                note_at(index)
            }
            Mode::Pattern => {
                let pattern = self.pattern.get::<Pattern>().copied().unwrap_or_default();
                let offset = pattern.steps[self.step % pattern.len]?;
                held[0] as i32 + offset as i32
            }
        };
        (0..=127).contains(&key).then_some(key as u8)
    }

    fn note_off(&mut self, block: &mut Block<'_>, time: u32) {
        if let Some(key) = self.playing.take() {
            block.send_note(Event::note_off(time, key));
        }
        self.until_off = None;
    }

    fn handle(&mut self, event: Event, block: &mut Block<'_>) {
        match event.kind {
            EventKind::NoteOn { key, velocity, .. } => {
                let was_empty = self.held_count == 0;
                self.hold(key, velocity);
                if was_empty {
                    // Start on this sample, from the first step.
                    self.step = 0;
                    self.until_step = 0.0;
                }
            }
            EventKind::NoteOff { key: Some(key), .. } => self.release(key),
            EventKind::NoteOff { key: None, .. } => {}
            EventKind::AllNotesOff { .. } | EventKind::Choke { .. } => {
                self.held_count = 0;
                self.note_off(block, event.time);
            }
            EventKind::ProgramChange { program, .. } => {
                // Takes effect now, and becomes the Mode parameter's value (the host records
                // it as an edit, the editor shows it) from the next block.
                let mode = program % 4;
                self.program_mode = Some(Mode::from_index(usize::from(mode)));
                block.set_param(p::MODE, f32::from(mode));
            }
            // Everything else passes through unchanged.
            _ => {
                block.send_note(event);
            }
        }
    }
}

impl Dsp for Arp {
    type Sample = f32;

    // A sequencer: a rate or gate change must apply from its own sample, or a step boundary
    // inside the default 32-sample window would move a note.
    const MIN_SEGMENT: u32 = 1;

    // 0x7D is MIDI's non-commercial manufacturer ID, right for an example; a plugin you
    // ship uses its own SysEx manufacturer ID.
    const MIDI_CI: Option<MidiCiSupport<Self>> = Some(MidiCiSupport::new(
        MidiCi::new(nova::plugin::midi::ci::DeviceInfo {
            manufacturer: [0x7d, 0, 0],
            family: 0,
            model: 1,
            revision: [0, 1, 0, 0],
        })
        .with_properties(&[PATTERN_PROPERTY]),
    ));

    fn new(context: &DspContext, params: &[f32]) -> Self {
        Self {
            sample_rate: context.sample_rate,
            held: [0; MAX_HELD],
            held_count: 0,
            velocity: 0.8,
            pattern: Data::new(Pattern::default()),
            until_step: 0.0,
            until_off: None,
            playing: None,
            step: 0,
            program_mode: None,
            last_mode_param: Mode::from_plain(params[p::MODE]),
            was_playing: false,
        }
    }

    fn prepare_data(data: &DataMap, _sample_rate: Option<f64>) -> Option<Data> {
        Pattern::from_data(data).map(Data::new)
    }

    fn receive_data(&mut self, data: Data) -> Option<Data> {
        Some(std::mem::replace(&mut self.pattern, data))
    }

    fn param_changed(&mut self, index: usize, value: f32) {
        // A new Mode value (an edit, automation, or the program change coming back as
        // one) replaces whatever a program change chose.
        if index == p::MODE {
            self.last_mode_param = Mode::from_plain(value);
            self.program_mode = None;
        }
    }

    fn process(&mut self, block: &mut Block<'_>) {
        let beats_per_step = [1.0, 0.5, 0.25, 0.125][(block.int(p::RATE).max(0) as usize).min(3)];
        let transport = block.transport().copied();
        let tempo = transport
            .and_then(|t| t.tempo)
            .filter(|t| *t > 0.0)
            .unwrap_or(block.param(p::TEMPO) as f64);
        let step_samples = self.sample_rate * 60.0 / tempo * beats_per_step;
        let gate = block.param(p::GATE) as f64 * step_samples;
        let octaves = block.int(p::OCTAVES).max(1) as usize;

        // When the host starts playing, line the first step up with its beat grid.
        let playing = transport.is_some_and(|t| t.playing);
        if playing
            && !self.was_playing
            && let Some(beats) = transport.and_then(|t| t.position_beats)
        {
            let into_step = (beats / beats_per_step).fract();
            self.until_step = if into_step == 0.0 {
                0.0
            } else {
                (1.0 - into_step) * step_samples
            };
            self.step = 0;
        }
        self.was_playing = playing;

        // Pass SysEx through, each message whole.
        for (time, data) in block.sysex() {
            block.send_sysex(time, data);
        }

        let mut next_event = 0;
        for frame in 0..block.len() as u32 {
            while let Some(&event) = block.events().get(next_event)
                && event.time <= frame
            {
                next_event += 1;
                self.handle(event, block);
            }
            if let Some(off) = self.until_off.as_mut() {
                *off -= 1.0;
                if *off <= 0.0 {
                    self.note_off(block, frame);
                }
            }
            if self.held_count == 0 {
                if self.playing.is_some() {
                    self.note_off(block, frame);
                }
                continue;
            }
            if self.until_step <= 0.0 {
                self.note_off(block, frame);
                if let Some(key) = self.key_for_step(octaves) {
                    block.send_note(Event::note_on(frame, key, self.velocity));
                    self.playing = Some(key);
                    self.until_off = Some(gate.max(1.0));
                }
                self.step += 1;
                self.until_step += step_samples;
            }
            self.until_step -= 1.0;
        }
    }

    fn reset(&mut self) {
        // `playing` stays: the next block's first frame sends the sounding note's off, which
        // a reset (a state or preset load included) would otherwise leave hanging downstream.
        self.held_count = 0;
        self.until_off = None;
        self.step = 0;
        self.until_step = 0.0;
    }
}

impl MidiCiHandler for Arp {
    /// MIDI-CI property exchange: the pattern, as the JSON array the plugin data holds.
    fn property(resource: &str, context: &PropertyContext<'_>) -> Result<Vec<u8>, PropertyStatus> {
        if resource != PATTERN_PROPERTY {
            return Err(PropertyStatus::NOT_FOUND);
        }
        let pattern = match context.data.get("pattern") {
            Some(pattern) => pattern.clone(),
            None => {
                let default = Pattern::default();
                serde_json::Value::Array(
                    default.steps[..default.len]
                        .iter()
                        .map(|step| step.map_or(serde_json::Value::Null, |offset| offset.into()))
                        .collect(),
                )
            }
        };
        serde_json::to_vec(&pattern).map_err(|_| PropertyStatus::INTERNAL_ERROR)
    }

    /// A device sets the pattern: an array of up to 32 semitone offsets or nulls.
    fn set_property(
        resource: &str,
        value: &[u8],
        data: &mut DataMap,
    ) -> Result<(), PropertyStatus> {
        if resource != PATTERN_PROPERTY {
            return Err(PropertyStatus::NOT_FOUND);
        }
        let value: serde_json::Value =
            serde_json::from_slice(value).map_err(|_| PropertyStatus::BAD_REQUEST)?;
        let valid = value.as_array().is_some_and(|steps| {
            !steps.is_empty()
                && steps.len() <= MAX_STEPS
                && steps.iter().all(|step| step.is_null() || step.is_i64())
        });
        if !valid {
            return Err(PropertyStatus::BAD_REQUEST);
        }
        data.insert("pattern".into(), value);
        Ok(())
    }
}

nova::export_plugin!(Arp);
