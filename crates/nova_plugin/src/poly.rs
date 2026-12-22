//! Polyphonic instruments without the event plumbing: implement [`Voice`] for one voice,
//! hand [`Polyphony`] the voices in `Dsp::new`, and render the active ones. Polyphony splits
//! the block at every note event (notes start on their sample), allocates and steals
//! voices, releases and chokes them, keeps per-voice expression (CLAP note expressions and
//! MPE), and tells the host when each note ends. It also does what a synth's voice
//! section does around that:
//!
//! - [`VoiceMode`]: polyphonic, mono (last-note priority, retriggering) or legato;
//! - unison: several voices per note, each told its place ([`NoteStart::unison_spread`])
//!   for detune and pan;
//! - glide: every start says the key played before it ([`NoteStart::previous_key`]);
//! - the sustain (CC 64), sostenuto (CC 66) and soft (CC 67, `NoteStart::soft`) pedals,
//!   per channel, and zone-wide from an MPE master channel; Reset All Controllers (CC 121);
//! - a [`NoteFilter`] (key range and channels) for splits and layers, note stealing on or
//!   off, a minimum render span, and per-voice controller, wheel, pressure and expression
//!   callbacks on [`Voice`].
//!
//! ```
//! use nova_plugin::{Block, Dsp, DspContext, NoteStart, Polyphony, Voice};
//!
//! /// A sine with a linear release.
//! struct Tone { phase: f32, key: u8, level: f32, releasing: bool }
//!
//! impl Voice for Tone {
//!     fn start(&mut self, note: NoteStart) {
//!         *self = Tone { phase: 0.0, key: note.key, level: note.velocity, releasing: false };
//!     }
//!     fn release(&mut self) { self.releasing = true; }
//!     fn stop(&mut self) { self.level = 0.0; }
//!     // Not just `level < 1e-4`: an attack from zero would end before it began.
//!     fn is_finished(&self) -> bool { self.releasing && self.level < 1e-4 }
//! }
//!
//! struct Synth { poly: Polyphony<Tone> }
//!
//! impl Dsp for Synth {
//!     type Sample = f32;
//!
//!     fn new(_: &DspContext, _: &[f32]) -> Self {
//!         let voices = (0..16).map(|_| Tone { phase: 0.0, key: 0, level: 0.0, releasing: false });
//!         Synth { poly: Polyphony::new(voices.collect()) }
//!     }
//!
//!     fn process(&mut self, block: &mut Block<'_>) {
//!         let rate = block.sample_rate() as f32;
//!         self.poly.process(block, |span, block| {
//!             let range = span.range();
//!             let Some(out) = block.channel_mut(0) else { return };
//!             span.for_each(|voice, expression, bend| {
//!                 let key = f32::from(voice.key) + bend + expression.tuning;
//!                 let step = nova_plugin::dsp::pitch::note_to_hz(key) / rate;
//!                 for sample in &mut out[range.clone()] {
//!                     *sample += voice.level * (voice.phase * std::f32::consts::TAU).sin();
//!                     voice.phase = (voice.phase + step).fract();
//!                     if voice.releasing {
//!                         voice.level = (voice.level - 1e-4).max(0.0);
//!                     }
//!                 }
//!             });
//!         }, |_other_event| {});
//!         block.duplicate_channel(0);
//!     }
//! }
//! ```

use std::ops::Range;

use crate::events::{Event, EventKind};
use crate::expression::{Expression, Mpe, NoteExpressions};
use crate::plugin_dsp::Block;
use crate::sample::Sample;
use crate::voices::{StealPolicy, VoiceAllocator, VoiceId};

mod notes;
#[cfg(test)]
mod tests;

/// What a voice is told when a note starts on it.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct NoteStart {
    /// The key, 0..=127.
    pub key: u8,
    /// 0..=1.
    pub velocity: f32,
    /// The MIDI channel, 0..=15.
    pub channel: u8,
    /// CLAP note ID, or -1.
    pub note_id: i32,
    /// The key of the note played before this one, on any voice: glide (portamento) from
    /// it when your glide time is above zero. `None` for the first note.
    pub previous_key: Option<u8>,
    /// The voice is already sounding and plays on into this note ([`VoiceMode::Legato`]):
    /// move to the new pitch, keep the envelope going.
    pub legato: bool,
    /// This voice's place among the voices playing the note (`0..unison_count`).
    pub unison_index: u8,
    /// Voices playing the note: 1 without unison.
    pub unison_count: u8,
    /// The voice was taken from another note that was still sounding. Polyphony doesn't
    /// call [`Voice::stop`] first, so the voice can fade the old note out (a few
    /// milliseconds) instead of clicking; a voice that doesn't care just starts.
    pub stolen: bool,
    /// The soft pedal (CC 67) is down on the note's channel: play it softer or darker.
    pub soft: bool,
}

impl NoteStart {
    /// This voice's position in the unison stack, -1..=1, evenly spread (0 without
    /// unison): scale detune and pan by it.
    pub fn unison_spread(&self) -> f32 {
        if self.unison_count <= 1 {
            0.0
        } else {
            self.unison_index as f32 / (self.unison_count - 1) as f32 * 2.0 - 1.0
        }
    }
}

/// What a voice is told when its note is released ([`Voice::release_with`]).
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct NoteRelease {
    /// The note-off's release velocity, 0..=1: how fast the key came up (CLAP and MIDI
    /// note-off velocity; FL Studio sends it with "Send note release velocity" on). 0 when
    /// the host sends none, and for a voice released while its key is still down (All
    /// Notes Off). A voice a pedal held gets its key's release velocity when the pedal
    /// lets it go.
    pub velocity: f32,
}

/// How notes map to voices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum VoiceMode {
    /// A voice (or one per unison voice) for each note.
    #[default]
    Poly,
    /// One note at a time, the last played: a new note restarts the voice
    /// (`NoteStart::legato` false); lifting it goes back to the latest key still held.
    Mono,
    /// As [`Mono`](Self::Mono), but a note played while another is held carries on the
    /// same voice (`NoteStart::legato` true): the classic legato glide.
    Legato,
}

/// One voice of a polyphonic instrument.
pub trait Voice {
    /// A note starts on this voice: a fresh note (after [`stop`](Voice::stop)), a stolen
    /// voice (`note.stolen`, without `stop`), or, in the mono modes, the next note on a
    /// voice that is still sounding. With `note.legato`, keep the envelope and change pitch;
    /// without it, restart the envelope (from the current level, to avoid a click).
    fn start(&mut self, note: NoteStart);
    /// The note was released: start the release, and keep sounding until
    /// [`Voice::is_finished`].
    fn release(&mut self);
    /// [`release`](Voice::release) with the note-off's details: implement this instead to
    /// shape the release by its velocity. Polyphony calls this one; by default it calls
    /// `release`.
    fn release_with(&mut self, _release: NoteRelease) {
        self.release();
    }
    /// Stop at once (a choke, or the voice is taken for a new note). The next block's
    /// `is_finished` should be true unless `start` follows.
    fn stop(&mut self);
    /// The voice has gone quiet after its release (or a one-shot reached its end);
    /// Polyphony frees it and tells the host the note ended. Checked after every span, so
    /// it must be false for a voice still in an attack from silence: check a released
    /// flag as well as the level.
    fn is_finished(&self) -> bool;
    /// Polyphonic modulation of parameter `param` (an index, `param_index::*`) for this
    /// voice's note, in host units: turn it into a value with
    /// [`ParamSpec::offset_host`](crate::params::ParamSpec::offset_host). It holds until the
    /// next one for the same parameter; a new note starts unmodulated. Needs
    /// `polyphonic = true` on the parameter in plugin.toml.
    fn modulate(&mut self, _param: usize, _amount: f64) {}
    /// A controller moved on this voice's channel: `value` 0..=1. Not called for the pedals
    /// and MPE controllers Polyphony handles itself; the event still reaches the `other`
    /// closure.
    fn controller(&mut self, _controller: u8, _value: f32) {}
    /// The pitch wheel moved on this voice's channel, -1..=1 of the bend range.
    /// Outside MPE only: MPE bends arrive in the expression.
    fn pitch_wheel(&mut self, _value: f32) {}
    /// Channel pressure on this voice's channel, 0..=1.
    /// Outside MPE only: MPE pressure arrives in the expression.
    fn channel_pressure(&mut self, _value: f32) {}
    /// This voice's expression (tuning, pressure, brightness, CLAP note expressions)
    /// changed. The expression also comes with every render span; this is for voices that
    /// recompute something when it moves.
    fn expression_changed(&mut self, _expression: &Expression) {}
}

/// Which notes a [`Polyphony`] plays, by key and channel: notes outside go to the `other`
/// closure, so a plugin can split or layer sounds with one `Polyphony` per sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteFilter {
    /// Lowest key played.
    pub low_key: u8,
    /// Highest key played.
    pub high_key: u8,
    /// Channels played, one bit per channel (bit 0 is channel 1).
    pub channels: u16,
}

impl NoteFilter {
    /// Every key on every channel.
    pub const ALL: Self = Self {
        low_key: 0,
        high_key: 127,
        channels: u16::MAX,
    };

    /// Keys `low..=high` on every channel.
    pub const fn keys(low: u8, high: u8) -> Self {
        Self {
            low_key: low,
            high_key: high,
            channels: u16::MAX,
        }
    }

    /// Whether a note with `key` on `channel` (0..=15) is played.
    pub fn accepts(&self, key: u8, channel: u8) -> bool {
        (self.low_key..=self.high_key).contains(&key) && self.channels & (1 << (channel & 15)) != 0
    }
}

impl Default for NoteFilter {
    fn default() -> Self {
        Self::ALL
    }
}

/// The voices active during one span of the block, for the render closure.
pub struct Span<'a, V> {
    voices: &'a mut [V],
    allocator: &'a VoiceAllocator,
    expressions: &'a NoteExpressions,
    range: Range<usize>,
    /// -1..=1 per channel.
    bend: &'a [f32; 16],
    bend_range: f32,
}

impl<V> std::fmt::Debug for Span<'_, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Span")
            .field("frames", &self.range)
            .finish_non_exhaustive()
    }
}

impl<V> Span<'_, V> {
    /// The frames to render, within the block.
    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }

    /// Each sounding voice with its expression (tuning, pressure, brightness, ...) and
    /// its channel's pitch bend in semitones (outside MPE, which bends each voice through
    /// its expression's `tuning`).
    pub fn for_each(&mut self, mut render: impl FnMut(&mut V, &Expression, f32)) {
        for slot in self.allocator.active() {
            let expression = self.expressions.get(slot);
            let bend = self
                .allocator
                .voice(slot)
                .map_or(0.0, |id| self.bend[usize::from(id.channel & 15)]);
            if let Some(voice) = self.voices.get_mut(slot) {
                render(voice, &expression, bend * self.bend_range);
            }
        }
    }
}

/// A key held down in the mono modes.
#[derive(Debug, Clone, Copy)]
struct HeldKey {
    id: VoiceId,
    velocity: f32,
}

/// Most keys the mono modes remember (all 128 can be held).
const HELD_KEYS: usize = 128;

/// Expressions kept for notes starting at the same time (one per key of a chord).
const EARLY_EXPRESSIONS: usize = 16;

/// Voice management for an instrument. Allocates in [`Polyphony::new`] only.
pub struct Polyphony<V: Voice> {
    voices: Vec<V>,
    allocator: VoiceAllocator,
    expressions: NoteExpressions,
    /// -1..=1 from each channel's pitch bend.
    bend: [f32; 16],
    bend_range: f32,
    mode: VoiceMode,
    unison: usize,
    /// Per channel.
    sustain: [bool; 16],
    sostenuto: [bool; 16],
    soft: [bool; 16],
    /// Per slot: the key is up, a pedal holds the voice.
    sustained: Vec<bool>,
    /// Per slot: held when the sostenuto pedal went down, so it keeps it.
    latched: Vec<bool>,
    /// Per slot: the release velocity of the note-off that lifted its key (0 until one
    /// does), for when the voice releases (at once, or when a pedal lets it go).
    release_velocity: Vec<f32>,
    /// Polyphonic pressure and note expressions for a key that wasn't sounding yet, kept
    /// until the events at their time are handled: a note-on at the same time picks them up
    /// whichever came first (FL Studio sends Mod X as polyphonic pressure with the note).
    early: [Option<Event>; EARLY_EXPRESSIONS],
    /// Per slot: which note-on started it (unison voices share one), so a note's end is
    /// reported once.
    note_of: Vec<u64>,
    notes_started: u64,
    /// Keys held in the mono modes, oldest first. Each is a live note for the host until
    /// its key goes up (and it isn't sounding) or its voice finishes.
    held: Vec<HeldKey>,
    /// Per slot: `(unison_index, unison_count)` from the note-on, kept through mono and
    /// legato moves so a voice's detune and pan don't change sides.
    unison_of: Vec<(u8, u8)>,
    previous_key: Option<u8>,
    /// Slots, for collecting before acting (capacity: the voice count).
    scratch: Vec<usize>,
    /// Notes a reset or a change of mode ended, reported to the host at the start of the
    /// next block.
    reset_ends: Vec<crate::NoteEnd>,
    filter: NoteFilter,
    /// New notes take a busy voice when none is free (poly mode).
    stealing: bool,
    /// The shortest span rendered between events, and whether the block's first span
    /// may be shorter.
    min_subdivision: usize,
    strict_subdivision: bool,
}

impl<V: Voice> std::fmt::Debug for Polyphony<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Polyphony")
            .field("voices", &self.voices.len())
            .field("mode", &self.mode)
            .field("unison", &self.unison)
            .finish_non_exhaustive()
    }
}

impl<V: Voice> Polyphony<V> {
    /// One slot per voice in `voices` (build them in `Dsp::new`). With no voices it plays
    /// nothing, and every note goes to [`process`](Self::process)'s `other` callback.
    pub fn new(voices: Vec<V>) -> Self {
        let count = voices.len().max(1);
        Self {
            allocator: VoiceAllocator::new(count),
            expressions: NoteExpressions::new(count),
            voices,
            bend: [0.0; 16],
            bend_range: 2.0,
            mode: VoiceMode::Poly,
            unison: 1,
            sustain: [false; 16],
            sostenuto: [false; 16],
            soft: [false; 16],
            sustained: vec![false; count],
            latched: vec![false; count],
            release_velocity: vec![0.0; count],
            early: [None; EARLY_EXPRESSIONS],
            note_of: vec![0; count],
            notes_started: 0,
            held: Vec::with_capacity(HELD_KEYS),
            unison_of: vec![(0, 1); count],
            previous_key: None,
            scratch: Vec::with_capacity(count),
            reset_ends: Vec::with_capacity(count + HELD_KEYS),
            filter: NoteFilter::ALL,
            stealing: true,
            min_subdivision: 1,
            strict_subdivision: false,
        }
    }

    /// Which notes this Polyphony plays; the rest go to the `other` closure (a key split,
    /// or one sound per channel). Every note by default.
    pub fn set_note_filter(&mut self, filter: NoteFilter) {
        self.filter = filter;
    }

    /// The current [`NoteFilter`].
    pub fn note_filter(&self) -> NoteFilter {
        self.filter
    }

    /// Whether a new note may take a voice that is still sounding when none is free.
    /// On by default. Off, a note that finds no free voice isn't played (the host is told
    /// it ended at once). The mono modes always move their voice to the new note.
    pub fn set_stealing(&mut self, enabled: bool) {
        self.stealing = enabled;
    }

    /// Whether note stealing is on ([`set_stealing`](Self::set_stealing)).
    pub fn stealing(&self) -> bool {
        self.stealing
    }

    /// The shortest span `render` is called for: an event closer than `samples` to the last
    /// split is handled at that split instead of splitting again, trading timing for
    /// fewer, longer spans. 1 (the default) splits at every event. With `strict` false the
    /// block's first span may still be shorter, so its first event stays on time.
    pub fn set_min_subdivision(&mut self, samples: usize, strict: bool) {
        self.min_subdivision = samples.max(1);
        self.strict_subdivision = strict;
    }

    /// The per-voice expressions: set MPE tracking modes here
    /// ([`NoteExpressions::set_tracking`]).
    pub fn expressions_mut(&mut self) -> &mut NoteExpressions {
        &mut self.expressions
    }

    /// The per-voice expressions, by voice slot.
    pub fn expressions(&self) -> &NoteExpressions {
        &self.expressions
    }

    /// Read MPE (set `[midi] mpe = true` in plugin.toml too).
    pub fn with_mpe(mut self, mpe: Mpe) -> Self {
        self.expressions = NoteExpressions::new(self.voices.len().max(1)).with_mpe(mpe);
        self
    }

    /// The channel pitch-bend range in semitones (default 2). MPE notes use the MPE zones'
    /// ranges instead.
    pub fn with_bend_range(mut self, semitones: f32) -> Self {
        self.bend_range = semitones;
        self
    }

    /// How many voices may sound at once (a "voices" parameter); at most the number given
    /// to `new`. Extra voices are stolen as new notes arrive.
    pub fn set_limit(&mut self, limit: usize) {
        self.allocator.set_limit(limit);
    }

    /// Which held voice a new note takes when every voice is busy (releasing voices always
    /// go first). [`StealPolicy::Oldest`] by default.
    pub fn set_steal_policy(&mut self, policy: StealPolicy) {
        self.allocator.set_steal_policy(policy);
    }

    /// Poly, mono or legato. Changing it releases the notes playing.
    pub fn set_mode(&mut self, mode: VoiceMode) {
        if mode == self.mode {
            return;
        }
        self.mode = mode;
        self.end_held();
        for slot in 0..self.voices.len() {
            self.release_slot(slot);
        }
    }

    /// The current [`VoiceMode`].
    pub fn mode(&self) -> VoiceMode {
        self.mode
    }

    /// Voices per note (1 is no unison), at most the voice limit. Applies from the next
    /// note.
    pub fn set_unison(&mut self, voices: usize) {
        self.unison = voices.clamp(1, self.voices.len().max(1));
    }

    /// Voices per note ([`set_unison`](Self::set_unison)).
    pub fn unison(&self) -> usize {
        self.unison
    }

    /// Whether the sustain pedal is down on `channel`.
    pub fn is_sustain_down(&self, channel: u8) -> bool {
        self.sustain[channel as usize & 15]
    }

    /// Which slot plays which note.
    pub fn allocator(&self) -> &VoiceAllocator {
        &self.allocator
    }

    /// Every voice, by slot (active or not).
    pub fn voices(&self) -> &[V] {
        &self.voices
    }

    /// Every voice, by slot, to change settings on all of them (a new sample rate's
    /// coefficients, say).
    pub fn voices_mut(&mut self) -> &mut [V] {
        &mut self.voices
    }

    /// Voices sounding now.
    pub fn active_count(&self) -> usize {
        self.allocator.active_count()
    }

    /// Stops everything at once (`Dsp::reset`); the next `process` reports the cut-off
    /// notes as ended. Pedal and pitch-wheel positions, MPE zones and bend ranges are kept:
    /// they're the controller's, not the sound's (VST3 hosts reset on every transport stop).
    pub fn reset(&mut self) {
        for voice in &mut self.voices {
            voice.stop();
        }
        // The host still thinks these notes play (and keeps their modulation): tell it
        // they ended, at the start of the next block, once per note.
        for slot in 0..self.voices.len() {
            if let Some(id) = self.allocator.voice(slot)
                && !(0..slot).any(|earlier| {
                    self.allocator.is_active(earlier) && self.note_of[earlier] == self.note_of[slot]
                })
                && self.reset_ends.len() < self.reset_ends.capacity()
            {
                self.reset_ends.push(id.note_end(0));
            }
        }
        self.end_held();
        self.allocator.clear();
        self.expressions.reset();
        self.sustained.fill(false);
        self.latched.fill(false);
        self.early = [None; EARLY_EXPRESSIONS];
    }

    /// Forgets the keys held in the mono modes. One that isn't sounding is a note the host
    /// still tracks with no voice left to end it, so its end is queued for the next block
    /// (a sounding one ends with its voice).
    fn end_held(&mut self) {
        for index in 0..self.held.len() {
            let id = self.held[index].id;
            let sounding =
                (0..self.voices.len()).any(|slot| self.allocator.voice(slot) == Some(id));
            if !sounding && self.reset_ends.len() < self.reset_ends.capacity() {
                self.reset_ends.push(id.note_end(0));
            }
        }
        self.held.clear();
    }

    /// Renders the block: `render` runs for each stretch between note events with the
    /// voices active in it, and `other` gets the events Polyphony doesn't handle itself
    /// (controllers other than the pedals and MPE's, program changes, SysEx-free MIDI).
    /// Note on/off, choke, all-notes-off, pitch bend, the sustain and sostenuto pedals,
    /// expressions and per-voice modulation ([`Voice::modulate`]) are handled here.
    pub fn process<S: Sample>(
        &mut self,
        block: &mut Block<'_, S>,
        mut render: impl FnMut(&mut Span<'_, V>, &mut Block<'_, S>),
        mut other: impl FnMut(&Event),
    ) {
        for end in self.reset_ends.drain(..) {
            let _ = block.end_note(end);
        }
        // Event times restart every block.
        self.early = [None; EARLY_EXPRESSIONS];
        let len = block.len();
        let mut cursor = 0;
        let count = block.events().len();
        for index in 0..=count {
            let next = block
                .events()
                .get(index)
                .map_or(len, |event| (event.time as usize).min(len));
            let min = if cursor == 0 && !self.strict_subdivision {
                1
            } else {
                self.min_subdivision
            };
            // An event too close to the last split is handled there instead.
            if next > cursor && (next - cursor >= min || next == len) {
                let mut span = Span {
                    voices: &mut self.voices,
                    allocator: &self.allocator,
                    expressions: &self.expressions,
                    range: cursor..next,
                    bend: &self.bend,
                    bend_range: self.bend_range,
                };
                render(&mut span, block);
                self.retire_finished(block, next as u32);
                cursor = next;
            }
            if let Some(&event) = block.events().get(index) {
                self.handle(&event, block, &mut other);
            }
        }
    }

    /// Whether another active slot still plays `slot`'s note.
    fn note_sounds_elsewhere(&self, slot: usize) -> bool {
        (0..self.voices.len()).any(|other| {
            other != slot
                && self.allocator.is_active(other)
                && self.note_of[other] == self.note_of[slot]
        })
    }

    /// Frees voices that finished their release and reports their notes' end.
    fn retire_finished<S: Sample>(&mut self, block: &mut Block<'_, S>, time: u32) {
        for slot in 0..self.voices.len() {
            if self.allocator.is_active(slot)
                && self.voices[slot].is_finished()
                && let Some(id) = self.allocator.finish(slot)
            {
                self.sustained[slot] = false;
                self.latched[slot] = false;
                // Its key may still be down (mono): the note ends here, not again when
                // the key goes up.
                self.held.retain(|held| held.id != id);
                if !self.note_sounds_elsewhere(slot) {
                    let _ = block.end_note(id.note_end(time.saturating_sub(1)));
                }
            }
        }
    }

    fn handle<S: Sample>(
        &mut self,
        event: &Event,
        block: &mut Block<'_, S>,
        other: &mut impl FnMut(&Event),
    ) {
        let time = event.time;
        for early in &mut self.early {
            if early.is_some_and(|kept| kept.time < time) {
                *early = None;
            }
        }
        if self.keep_early(event) {
            return;
        }
        let expression = self.expressions.handle(event, &self.allocator);
        let voices = &mut self.voices;
        self.expressions.take_changes(|slot, expression| {
            if let Some(voice) = voices.get_mut(slot) {
                voice.expression_changed(expression);
            }
        });
        if expression {
            return;
        }
        match event.kind {
            // Notes this Polyphony doesn't play: filtered out, or it has no voice to give.
            EventKind::NoteOn { key, channel, .. }
                if self.voices.is_empty() || !self.filter.accepts(key, channel) =>
            {
                other(event)
            }
            EventKind::NoteOff {
                key: Some(key),
                channel: Some(channel),
                ..
            } if !self.filter.accepts(key, channel) => other(event),
            EventKind::NoteOn {
                key,
                channel,
                velocity,
                note_id,
                port,
            } => {
                let note = HeldKey {
                    id: VoiceId {
                        key,
                        channel,
                        note_id,
                        port,
                    },
                    velocity,
                };
                match self.mode {
                    VoiceMode::Poly => self.poly_on(note, time, block),
                    VoiceMode::Mono | VoiceMode::Legato => self.mono_on(note, time, block),
                }
                self.apply_early(key, channel, time);
            }
            EventKind::NoteOff {
                key,
                channel,
                note_id,
                velocity,
                ..
            } => match self.mode {
                VoiceMode::Poly => self.poly_off(key, channel, note_id, velocity),
                VoiceMode::Mono | VoiceMode::Legato => {
                    self.mono_off(key, channel, note_id, velocity, time, block)
                }
            },
            EventKind::Control {
                channel,
                controller: controller @ (64 | 66),
                value,
            } => self.pedal(channel & 15, controller == 64, value >= 0.5),
            EventKind::Control {
                channel,
                controller: 67,
                value,
            } => self.soft[channel as usize & 15] = value >= 0.5,
            // Reset All Controllers (RP-015): the pedals come up and the wheel centres.
            EventKind::Control {
                channel,
                controller: 121,
                ..
            } => {
                let channel = channel & 15;
                self.pedal(channel, true, false);
                self.pedal(channel, false, false);
                self.soft[channel as usize] = false;
                self.bend[channel as usize] = 0.0;
                self.for_channel(channel, |voice| voice.pitch_wheel(0.0));
                other(event);
            }
            EventKind::Control {
                channel,
                controller,
                value,
            } => {
                self.for_channel(channel & 15, |voice| voice.controller(controller, value));
                other(event);
            }
            EventKind::Pressure {
                channel,
                key: None,
                value,
            } => {
                self.for_channel(channel & 15, |voice| voice.channel_pressure(value));
                other(event);
            }
            EventKind::AllNotesOff { channel } => {
                self.drop_held(
                    |held| channel.is_some_and(|channel| channel != held.id.channel),
                    time,
                    block,
                );
                for slot in 0..self.voices.len() {
                    if self
                        .allocator
                        .voice(slot)
                        .is_some_and(|id| channel.is_none_or(|channel| channel == id.channel))
                    {
                        self.release_slot(slot);
                    }
                }
            }
            EventKind::Choke {
                key,
                channel,
                note_id,
            } => {
                self.drop_held(|held| !held.id.matches(key, channel, note_id), time, block);
                self.collect(|allocator, _, slot| {
                    allocator
                        .voice(slot)
                        .is_some_and(|id| id.matches(key, channel, note_id))
                });
                for index in 0..self.scratch.len() {
                    let slot = self.scratch[index];
                    if let Some(id) = self.allocator.finish(slot) {
                        self.voices[slot].stop();
                        self.sustained[slot] = false;
                        self.latched[slot] = false;
                        if !self.note_sounds_elsewhere(slot) {
                            let _ = block.end_note(id.note_end(time));
                        }
                    }
                }
            }
            EventKind::PitchBend { channel, value } => {
                let channel = channel & 15;
                self.bend[channel as usize] = value;
                self.for_channel(channel, |voice| voice.pitch_wheel(value));
            }
            EventKind::ParamMod {
                param,
                note_id,
                key,
                channel,
                amount,
            } => {
                let voices = &mut self.voices;
                self.allocator
                    .for_each_matching(key, channel, note_id, |slot| {
                        if let Some(voice) = voices.get_mut(slot) {
                            voice.modulate(param, amount);
                        }
                    });
            }
            _ => other(event),
        }
    }

    /// Keeps a polyphonic pressure or key-addressed note expression that reaches no
    /// voice, in case its note starts at the same time (see `early`). True when kept.
    fn keep_early(&mut self, event: &Event) -> bool {
        let (key, channel, note_id) = match event.kind {
            EventKind::Pressure {
                key: Some(key),
                channel,
                ..
            } => (key, Some(channel), -1),
            EventKind::Expression {
                key: Some(key),
                channel,
                note_id,
                ..
            } => (key, channel, note_id),
            _ => return false,
        };
        let mut sounding = false;
        self.allocator
            .for_each_matching(Some(key), channel, note_id, |_| sounding = true);
        if sounding {
            return false;
        }
        // The oldest is dropped when every place is taken.
        self.early.rotate_left(1);
        self.early[EARLY_EXPRESSIONS - 1] = Some(*event);
        true
    }

    /// Hands the note that just started on `key` and `channel` the expressions kept for it
    /// at `time`.
    fn apply_early(&mut self, key: u8, channel: u8, time: u32) {
        for index in 0..EARLY_EXPRESSIONS {
            let Some(event) = self.early[index] else {
                continue;
            };
            let matches = match event.kind {
                EventKind::Pressure {
                    key: Some(k),
                    channel: c,
                    ..
                } => k == key && c == channel,
                EventKind::Expression {
                    key: Some(k),
                    channel: c,
                    ..
                } => k == key && c.is_none_or(|c| c == channel),
                _ => false,
            };
            if matches && event.time == time {
                self.early[index] = None;
                self.expressions.handle(&event, &self.allocator);
            }
        }
    }

    /// Calls `f` with each sounding voice on `channel`.
    fn for_channel(&mut self, channel: u8, mut f: impl FnMut(&mut V)) {
        let voices = &mut self.voices;
        self.allocator
            .for_each_matching(None, Some(channel), -1, |slot| {
                if let Some(voice) = voices.get_mut(slot) {
                    f(voice);
                }
            });
    }

    /// Fills `scratch` with the slots `keep` accepts.
    fn collect(&mut self, keep: impl Fn(&VoiceAllocator, &Self, usize) -> bool) {
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear();
        scratch.extend((0..self.voices.len()).filter(|&slot| keep(&self.allocator, self, slot)));
        self.scratch = scratch;
    }
}
