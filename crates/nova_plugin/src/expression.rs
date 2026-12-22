//! Per-voice expression from CLAP note expressions and MIDI MPE, in one place.
//!
//! CLAP hosts (and VST3 hosts, through note expressions) aim expressions at a note. MPE
//! controllers (AU in Logic, anything sending MIDI) put each note on its own channel and
//! move that channel's pitch bend, pressure and CC 74. A synth wants the same thing from
//! both: a tuning, pressure and brightness per voice. [`NoteExpressions`] reads both and
//! keeps one [`Expression`] per voice slot.
//!
//! ```
//! use nova_plugin::{Event, EventKind, NoteExpressions, VoiceAllocator, VoiceId};
//!
//! fn handle(event: &Event, allocator: &mut VoiceAllocator, expressions: &mut NoteExpressions) {
//!     if let EventKind::NoteOn { key, channel, note_id, port, .. } = event.kind {
//!         let slot = allocator.note_on(VoiceId { key, channel, note_id, port }).slot;
//!         expressions.start(slot, channel);
//!     } else if expressions.handle(event, allocator) {
//!         // A per-voice expression: the voice reads it with `expressions.get(slot)`.
//!     }
//! }
//!
//! let (mut allocator, mut expressions) = (VoiceAllocator::new(8), NoteExpressions::new(8));
//! handle(&Event::note_on(0, 60, 1.0), &mut allocator, &mut expressions);
//! assert_eq!(expressions.get(0).tuning, 0.0);
//! ```
//!
//! Set `[midi] mpe = true` in plugin.toml so hosts send MPE. Both zones are handled: the
//! lower zone (master channel 1, members from channel 2 up) and the upper zone (master
//! channel 16, members from channel 15 down), configured by [`Mpe`] and by the MPE
//! Configuration Message (RPN 6) a controller sends. RPN 0 sets the pitch-bend ranges
//! (members, or the master when sent on the master channel). Master-channel pitch bend
//! adds to every note in its zone; master pressure and CC 74 set every note in its zone.

use crate::events::{Event, EventKind, NoteExpression};
use crate::voices::VoiceAllocator;

mod mpe;

use mpe::Zone;
pub use mpe::{LegacyMpe, Mpe, MpeZone};

/// One voice's expression.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Expression {
    /// Semitones, added to the note's pitch.
    pub tuning: f32,
    /// 0..=1.
    pub pressure: f32,
    /// 0..=1; 0.5 is neutral (MPE CC 74 centre).
    pub brightness: f32,
    /// Linear gain, 1 unchanged (CLAP allows 0..=4).
    pub volume: f32,
    /// -1 (left) ..= 1 (right).
    pub pan: f32,
    /// 0..=1.
    pub vibrato: f32,
    /// 0..=1.
    pub expression: f32,
}

impl Expression {
    /// No expression: in tune, centred, at unity gain (the default).
    pub const NEUTRAL: Self = Self {
        tuning: 0.0,
        pressure: 0.0,
        brightness: 0.5,
        volume: 1.0,
        pan: 0.0,
        vibrato: 0.0,
        expression: 0.0,
    };
}

impl Default for Expression {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

/// Which of the notes sharing a channel a channel-wide bend, pressure or CC 74 moves.
/// It matters when several notes play on one member channel (more notes than member
/// channels, or legacy mode). Held notes are chosen first; a channel with only releasing
/// notes moves the chosen one of those.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Tracking {
    /// Every note on the channel.
    #[default]
    AllNotes,
    /// The note played last.
    LastNote,
    /// The lowest note.
    LowestNote,
    /// The highest note.
    HighestNote,
}

/// A [`Tracking`] mode per MPE dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrackingModes {
    /// Channel pitch bend.
    pub pitch_bend: Tracking,
    /// Channel pressure.
    pub pressure: Tracking,
    /// CC 74.
    pub timbre: Tracking,
}

#[derive(Debug, Clone, Copy)]
struct ChannelState {
    bend: f32,
    pressure: f32,
    brightness: f32,
}

impl ChannelState {
    const NEUTRAL: Self = Self {
        bend: 0.0,
        pressure: 0.0,
        brightness: 0.5,
    };
}

/// Per-voice expression for every slot of a [`VoiceAllocator`]. Allocates once, in
/// [`NoteExpressions::new`]; everything else is real-time safe.
#[derive(Debug)]
pub struct NoteExpressions {
    slots: Vec<Expression>,
    /// Per slot: the member-channel bend (-1..=1) the voice follows; with a tracking mode
    /// other than all notes, voices on one channel can differ.
    bends: Vec<f32>,
    /// Per slot: the expression last reported by [`take_changes`](Self::take_changes).
    reported: Vec<Expression>,
    reported_mpe: Option<Mpe>,
    tracking: TrackingModes,
    channels: [ChannelState; 16],
    /// RPN selections and data entry, per channel.
    numbers: crate::midi::ParameterNumbers,
    mpe: Option<Mpe>,
    /// The zones as configured at construction, restored by `reset`.
    initial_mpe: Option<Mpe>,
}

impl NoteExpressions {
    /// One slot per voice: pass the allocator's capacity.
    pub fn new(voices: usize) -> Self {
        Self {
            slots: vec![Expression::NEUTRAL; voices],
            bends: vec![0.0; voices],
            reported: vec![Expression::NEUTRAL; voices],
            reported_mpe: None,
            tracking: TrackingModes::default(),
            channels: [ChannelState::NEUTRAL; 16],
            numbers: crate::midi::ParameterNumbers::new(),
            mpe: None,
            initial_mpe: None,
        }
    }

    /// Read MIDI MPE as well as CLAP note expressions.
    pub fn with_mpe(mut self, mpe: Mpe) -> Self {
        self.mpe = Some(mpe);
        self.initial_mpe = Some(mpe);
        self
    }

    /// Reads MPE with zones `mpe`, or stops reading it (`None`). Also the configuration
    /// [`reset_zones`](Self::reset_zones) goes back to.
    pub fn set_mpe(&mut self, mpe: Option<Mpe>) {
        self.mpe = mpe;
        self.initial_mpe = mpe;
    }

    /// The MPE zones in force, including changes a controller made with an MPE
    /// Configuration Message; `None` when MPE is off.
    pub fn mpe(&self) -> Option<Mpe> {
        self.mpe
    }

    /// Which notes on a shared channel each MPE dimension moves (every note by default).
    pub fn set_tracking(&mut self, tracking: TrackingModes) {
        self.tracking = tracking;
    }

    /// The current [`TrackingModes`].
    pub fn tracking(&self) -> TrackingModes {
        self.tracking
    }

    /// Calls `changed` with each slot whose expression changed since the last call
    /// (pressure, pitch bend and timbre, polled). Handled events and zone changes count; a
    /// voice's [`start`](Self::start) doesn't. Compares every slot without allocating. Call
    /// it after handling a block's events, or after each event for per-event callbacks.
    pub fn take_changes(&mut self, mut changed: impl FnMut(usize, &Expression)) {
        for (slot, (now, reported)) in self.slots.iter().zip(&mut self.reported).enumerate() {
            if now != reported {
                *reported = *now;
                changed(slot, now);
            }
        }
    }

    /// Whether the MPE zones (or legacy mode) changed since the last call: a
    /// configuration message arrived, or [`set_mpe`](Self::set_mpe) or
    /// [`reset_zones`](Self::reset_zones) ran.
    pub fn take_zone_change(&mut self) -> bool {
        let changed = self.reported_mpe != self.mpe;
        self.reported_mpe = self.mpe;
        changed
    }

    /// Call when a voice starts in `slot`. With MPE, the voice picks up its channel's
    /// current bend, pressure and brightness (controllers send them before the note).
    pub fn start(&mut self, slot: usize, channel: u8) {
        let Some(expression) = self.slots.get_mut(slot) else {
            return;
        };
        *expression = Expression::NEUTRAL;
        self.bends[slot] = 0.0;
        let channel = channel & 15;
        if let Some(mpe) = self.mpe
            && let Some((zone, master)) = mpe.zone_of(channel)
        {
            let state = self.channels[channel as usize];
            // A note on the master channel itself follows the master bend only.
            expression.tuning = if master {
                state.bend * mpe.zone(zone).master_bend_range
            } else {
                self.bends[slot] = state.bend;
                tuning(&mpe, zone, &self.channels, state.bend)
            };
            expression.pressure = state.pressure;
            expression.brightness = state.brightness;
        }
        // A new voice isn't a change to report.
        self.reported[slot] = *expression;
    }

    /// The voice in `slot`'s expression.
    pub fn get(&self, slot: usize) -> Expression {
        self.slots.get(slot).copied().unwrap_or(Expression::NEUTRAL)
    }

    /// Forget everything (deactivation, reset).
    pub fn reset(&mut self) {
        // Voices' expressions and half-entered RPNs go; the zones, bend ranges and each
        // channel's bend, pressure and CC 74 stay. They're the controller's settings and
        // positions, sent once (an MCM at connection): VST3 hosts reset on every
        // transport stop, and a preset load resets too.
        self.slots.fill(Expression::NEUTRAL);
        self.reported.fill(Expression::NEUTRAL);
        self.bends.fill(0.0);
        self.numbers.reset();
    }

    /// Back to the zones the expressions were built with (`with_mpe`), and neutral
    /// channels: for a new controller, or a panic button.
    pub fn reset_zones(&mut self) {
        self.channels = [ChannelState::NEUTRAL; 16];
        self.mpe = self.initial_mpe;
    }

    /// Applies `event` if it is a per-voice expression (or, with MPE, a zone's master
    /// bend, pressure or CC 74, or an RPN configuring the zones) and returns true; returns
    /// false for anything else, which the plugin handles itself.
    pub fn handle(&mut self, event: &Event, voices: &VoiceAllocator) -> bool {
        match event.kind {
            EventKind::Expression {
                key,
                channel,
                note_id,
                expression,
                value,
            } => {
                let value = value as f32;
                let slots = &mut self.slots;
                voices.for_each_matching(key, channel, note_id, |slot| {
                    if let Some(target) = slots.get_mut(slot) {
                        apply(target, expression, value);
                    }
                });
                true
            }
            // Polyphonic aftertouch is per note with or without MPE.
            EventKind::Pressure {
                channel,
                key: Some(key),
                value,
            } => {
                let slots = &mut self.slots;
                voices.for_each_matching(Some(key), Some(channel), -1, |slot| {
                    if let Some(target) = slots.get_mut(slot) {
                        target.pressure = value;
                    }
                });
                true
            }
            EventKind::PitchBend { channel, value } => {
                let channel = channel & 15;
                let Some(mpe) = self.mpe else {
                    return false;
                };
                let Some((zone, master)) = mpe.zone_of(channel) else {
                    return false;
                };
                // Member or master: store it, then retune the zone's voices (a master bend
                // moves every note in the zone; a member bend the notes it tracks).
                self.channels[channel as usize].bend = value;
                if !master {
                    let bends = &mut self.bends;
                    tracked(voices, channel, self.tracking.pitch_bend, |slot| {
                        if let Some(bend) = bends.get_mut(slot) {
                            *bend = value;
                        }
                    });
                }
                self.retune(zone, voices);
                true
            }
            EventKind::Pressure {
                channel,
                key: None,
                value,
            } => self.channel_event(channel, voices, self.tracking.pressure, |state, target| {
                if let Some(state) = state {
                    state.pressure = value;
                }
                if let Some(target) = target {
                    target.pressure = value;
                }
            }),
            EventKind::Control {
                channel,
                controller: 74,
                value,
            } => self.channel_event(channel, voices, self.tracking.timbre, |state, target| {
                if let Some(state) = state {
                    state.brightness = value;
                }
                if let Some(target) = target {
                    target.brightness = value;
                }
            }),
            // Reset All Controllers (RP-015): bend, pressure and CC 74 back to neutral, on
            // the channel (a master: its whole zone). The plugin sees it too (pedals).
            EventKind::Control {
                channel,
                controller: 121,
                ..
            } => {
                self.reset_controllers(channel & 15, voices);
                false
            }
            EventKind::Control {
                channel,
                controller: controller @ (101 | 100 | 99 | 98 | 6 | 38),
                value,
            } if self.mpe.is_some() => {
                // Only MPE's own RPNs are used up; selections and other (N)RPN data reach
                // the plugin too.
                self.registered_parameter(channel & 15, controller, value, voices)
            }
            EventKind::RegisteredParameter {
                channel,
                bank,
                index,
                value,
            } if self.mpe.is_some() => {
                // MIDI 2.0 sends the whole value at once: semitones in the top 7 bits,
                // cents in the next 7 (RPN 0); members in the top 7 bits (RPN 6).
                self.apply_registered(
                    channel & 15,
                    (bank, index),
                    (value >> 25) as u8,
                    ((value >> 18) & 0x7f) as u8,
                    voices,
                )
            }
            _ => false,
        }
    }

    /// A member channel's event reaches its own voices; a master channel's reaches every
    /// voice in the zone. False when MPE is off or the channel is in no zone.
    fn channel_event(
        &mut self,
        channel: u8,
        voices: &VoiceAllocator,
        tracking: Tracking,
        mut apply: impl FnMut(Option<&mut ChannelState>, Option<&mut Expression>),
    ) -> bool {
        let channel = channel & 15;
        let Some(mpe) = self.mpe else {
            return false;
        };
        let Some((zone, master)) = mpe.zone_of(channel) else {
            return false;
        };
        let slots = &mut self.slots;
        if master {
            // The master channel's own state (for notes played on it) and its voices...
            apply(Some(&mut self.channels[channel as usize]), None);
            voices.for_each_matching(None, Some(channel), -1, |slot| {
                if let Some(target) = slots.get_mut(slot) {
                    apply(None, Some(target));
                }
            });
            // ...and every member's voices.
            for member in mpe.members(zone) {
                voices.for_each_matching(None, Some(member), -1, |slot| {
                    if let Some(target) = slots.get_mut(slot) {
                        apply(None, Some(target));
                    }
                });
            }
        } else {
            apply(Some(&mut self.channels[channel as usize]), None);
            tracked(voices, channel, tracking, |slot| {
                if let Some(target) = slots.get_mut(slot) {
                    apply(None, Some(target));
                }
            });
        }
        true
    }

    /// CC 121 on `channel`: its bend, pressure and CC 74 (with MPE, a master's whole
    /// zone) back to neutral, and the voices there with them; polyphonic pressure too.
    fn reset_controllers(&mut self, channel: u8, voices: &VoiceAllocator) {
        let zone = self.mpe.and_then(|mpe| mpe.zone_of(channel));
        let reset = |this: &mut Self, channel: u8| {
            this.channels[channel as usize] = ChannelState::NEUTRAL;
            let (slots, bends) = (&mut this.slots, &mut this.bends);
            voices.for_each_matching(None, Some(channel), -1, |slot| {
                if let Some(target) = slots.get_mut(slot) {
                    target.pressure = 0.0;
                    if zone.is_some() {
                        target.brightness = 0.5;
                        bends[slot] = 0.0;
                    }
                }
            });
        };
        match (self.mpe, zone) {
            (Some(mpe), Some((zone, true))) => {
                reset(self, channel);
                for member in mpe.members(zone) {
                    reset(self, member);
                }
                self.retune(zone, voices);
            }
            (_, Some((zone, false))) => {
                reset(self, channel);
                self.retune(zone, voices);
            }
            _ => reset(self, channel),
        }
    }

    /// Recomputes the tuning of every voice in `zone` (member bend plus master bend).
    fn retune(&mut self, zone: Zone, voices: &VoiceAllocator) {
        let Some(mpe) = self.mpe else {
            return;
        };
        let slots = &mut self.slots;
        let bends = &self.bends;
        let channels = &self.channels;
        for member in mpe.members(zone) {
            voices.for_each_matching(None, Some(member), -1, |slot| {
                if let (Some(target), Some(&bend)) = (slots.get_mut(slot), bends.get(slot)) {
                    target.tuning = tuning(&mpe, zone, channels, bend);
                }
            });
        }
        // Notes played on the master channel itself.
        let Some(master) = zone.master() else {
            return;
        };
        let master_tuning = channels[master as usize].bend * mpe.zone(zone).master_bend_range;
        voices.for_each_matching(None, Some(master), -1, |slot| {
            if let Some(target) = slots.get_mut(slot) {
                target.tuning = master_tuning;
            }
        });
    }

    /// CC 101/100 select a registered parameter, CC 6 and then CC 38 set its value: RPN 6
    /// on a master channel is the MPE Configuration Message, RPN 0 a pitch-bend range.
    fn registered_parameter(
        &mut self,
        channel: u8,
        controller: u8,
        value: f32,
        voices: &VoiceAllocator,
    ) -> bool {
        let raw = crate::midi::to_7bit(value);
        match self.numbers.feed(channel, controller, raw) {
            Some(change) if change.registered => {
                let number = ((change.number >> 7) as u8, (change.number & 0x7f) as u8);
                let lsb = change.value_lsb.unwrap_or(0);
                self.apply_registered(channel, number, change.value_msb, lsb, voices)
            }
            _ => false,
        }
    }

    /// Applies RPN 6 (MPE Configuration Message, on a master channel) or RPN 0 (pitch-bend
    /// range: `msb` semitones and `lsb` cents) from MIDI 1.0 data entry or a MIDI 2.0
    /// registered controller.
    fn apply_registered(
        &mut self,
        channel: u8,
        rpn: (u8, u8),
        msb: u8,
        lsb: u8,
        voices: &VoiceAllocator,
    ) -> bool {
        let Some(mpe) = self.mpe.as_mut() else {
            return false;
        };
        match rpn {
            // Legacy mode has no zones to configure.
            (0, 6) if mpe.legacy.is_some() => false,
            (0, 6) => {
                let zone = match channel {
                    0 => Zone::Lower,
                    15 => Zone::Upper,
                    _ => return false,
                };
                let before = *mpe;
                mpe.configure(zone, msb);
                let after = *mpe;
                // Reset only the channels whose role changed: the other zone's notes keep
                // their bend and pressure unless the new layout took their channel.
                let slots = &mut self.slots;
                for channel in 0..16u8 {
                    if before.zone_of(channel) != after.zone_of(channel) {
                        self.channels[channel as usize] = ChannelState::NEUTRAL;
                        voices.for_each_matching(None, Some(channel), -1, |slot| {
                            if let Some(target) = slots.get_mut(slot) {
                                *target = Expression::NEUTRAL;
                            }
                        });
                    }
                }
                true
            }
            (0, 0) => {
                let Some((zone, master)) = mpe.zone_of(channel) else {
                    return false;
                };
                let semitones = msb as f32 + lsb.min(99) as f32 / 100.0;
                match mpe.zone_mut(zone) {
                    Some(zone_settings) if master => zone_settings.master_bend_range = semitones,
                    Some(zone_settings) => zone_settings.bend_range = semitones,
                    None => {
                        if let Some(legacy) = mpe.legacy.as_mut() {
                            legacy.bend_range = semitones;
                        }
                    }
                }
                self.retune(zone, voices);
                true
            }
            _ => false,
        }
    }
}

/// A member note's tuning: its channel's bend times the member range, plus the zone
/// master's bend times the master range.
fn tuning(mpe: &Mpe, zone: Zone, channels: &[ChannelState; 16], member_bend: f32) -> f32 {
    let settings = mpe.zone(zone);
    let master = zone
        .master()
        .map_or(0.0, |master| channels[master as usize].bend);
    member_bend * settings.bend_range + master * settings.master_bend_range
}

/// Calls `f` with the voices on `channel` a channel-wide change reaches under `tracking`.
fn tracked(voices: &VoiceAllocator, channel: u8, tracking: Tracking, mut f: impl FnMut(usize)) {
    if tracking == Tracking::AllNotes {
        voices.for_each_matching(None, Some(channel), -1, f);
        return;
    }
    // Held voices first; only releasing ones if none is held.
    let mut best: Option<(bool, usize, u8, u64)> = None;
    voices.for_each_matching(None, Some(channel), -1, |slot| {
        let (Some(id), Some(order)) = (voices.voice(slot), voices.start_order(slot)) else {
            return;
        };
        let held = !voices.is_releasing(slot);
        let better = match best {
            None => true,
            Some((best_held, _, key, best_order)) if held == best_held => match tracking {
                Tracking::LastNote => order > best_order,
                Tracking::LowestNote => id.key < key || (id.key == key && order > best_order),
                Tracking::HighestNote => id.key > key || (id.key == key && order > best_order),
                Tracking::AllNotes => false,
            },
            Some((best_held, ..)) => held && !best_held,
        };
        if better {
            best = Some((held, slot, id.key, order));
        }
    });
    if let Some((_, slot, _, _)) = best {
        f(slot);
    }
}

/// Sets the field of `target` that `expression` names, from the event's units to the
/// field's.
fn apply(target: &mut Expression, expression: NoteExpression, value: f32) {
    match expression {
        NoteExpression::Volume => target.volume = value.clamp(0.0, 4.0),
        NoteExpression::Pan => target.pan = (value * 2.0 - 1.0).clamp(-1.0, 1.0),
        NoteExpression::Tuning => target.tuning = value.clamp(-120.0, 120.0),
        NoteExpression::Vibrato => target.vibrato = value.clamp(0.0, 1.0),
        NoteExpression::Expression => target.expression = value.clamp(0.0, 1.0),
        NoteExpression::Brightness => target.brightness = value.clamp(0.0, 1.0),
        NoteExpression::Pressure => target.pressure = value.clamp(0.0, 1.0),
    }
}

#[cfg(test)]
mod tests;
