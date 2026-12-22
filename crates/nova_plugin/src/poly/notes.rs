//! Starting and ending notes: poly and mono (legato, retrigger) voice assignment, the
//! held-key stack, and the sustain, sostenuto and soft pedals.

use super::{HELD_KEYS, HeldKey, NoteRelease, NoteStart, Polyphony, Voice, VoiceMode};
use crate::plugin_dsp::Block;
use crate::sample::Sample;

impl<V: Voice> Polyphony<V> {
    /// Starts `note` on fresh voices (one per unison voice).
    fn start_note<S: Sample>(&mut self, note: HeldKey, time: u32, block: &mut Block<'_, S>) {
        let previous_key = self.previous_key.replace(note.id.key);
        let soft = self.pedal_down(&self.soft, note.id.channel);
        self.notes_started += 1;
        let count = self.unison.min(self.allocator.limit()).max(1);
        self.allocator.begin_note();
        for index in 0..count {
            let allocation = if self.stealing || self.mode != VoiceMode::Poly {
                self.allocator.note_on(note.id)
            } else {
                match self.allocator.try_note_on(note.id) {
                    Some(allocation) => allocation,
                    None => {
                        // No free voice and stealing is off: the note isn't played (or
                        // plays with the unison voices it got).
                        if index == 0 {
                            let _ = block.end_note(note.id.note_end(time));
                        }
                        break;
                    }
                }
            };
            let slot = allocation.slot;
            let stolen_voice = allocation.stolen.is_some();
            if let Some(stolen) = allocation.stolen {
                // Report the stolen note's end once its last voice is gone.
                let stolen_note = self.note_of[slot];
                self.note_of[slot] = 0;
                let still = (0..self.voices.len()).any(|other| {
                    self.allocator.is_active(other) && self.note_of[other] == stolen_note
                });
                if !still {
                    let _ = block.end_note(stolen.note_end(time));
                }
            }
            self.note_of[slot] = self.notes_started;
            self.unison_of[slot] = (index as u8, count as u8);
            self.release_velocity[slot] = 0.0;
            self.sustained[slot] = false;
            self.latched[slot] = false;
            self.expressions.start(slot, note.id.channel);
            if let Some(voice) = self.voices.get_mut(slot) {
                if !stolen_voice {
                    voice.stop();
                }
                voice.start(NoteStart {
                    key: note.id.key,
                    velocity: note.velocity,
                    channel: note.id.channel,
                    note_id: note.id.note_id,
                    previous_key,
                    legato: false,
                    unison_index: index as u8,
                    unison_count: count as u8,
                    stolen: stolen_voice,
                    soft,
                });
            }
        }
    }

    pub(super) fn poly_on<S: Sample>(
        &mut self,
        note: HeldKey,
        time: u32,
        block: &mut Block<'_, S>,
    ) {
        // The same key again while a pedal holds it: let the old one ring out.
        let id = note.id;
        self.collect(|allocator, this, slot| {
            this.sustained[slot]
                && allocator
                    .voice(slot)
                    .is_some_and(|held| held.key == id.key && held.channel == id.channel)
        });
        for index in 0..self.scratch.len() {
            let slot = self.scratch[index];
            self.release_slot(slot);
        }
        self.start_note(note, time, block);
    }

    /// A key went up: the oldest matching note's voices release (or stay, if a pedal
    /// holds them).
    pub(super) fn poly_off(
        &mut self,
        key: Option<u8>,
        channel: Option<u8>,
        note_id: i32,
        velocity: f32,
    ) {
        let note = (0..self.voices.len())
            .filter(|&slot| {
                !self.allocator.is_releasing(slot)
                    && !self.sustained[slot]
                    && self
                        .allocator
                        .voice(slot)
                        .is_some_and(|id| id.is_released_by(key, channel, note_id))
            })
            .map(|slot| self.note_of[slot])
            .min();
        let Some(note) = note else {
            return;
        };
        for slot in 0..self.voices.len() {
            if self.allocator.is_active(slot) && self.note_of[slot] == note {
                self.key_up(slot, velocity);
            }
        }
    }

    pub(super) fn mono_on<S: Sample>(
        &mut self,
        note: HeldKey,
        time: u32,
        block: &mut Block<'_, S>,
    ) {
        let same =
            |held: &HeldKey| held.id.key == note.id.key && held.id.channel == note.id.channel;
        self.drop_held(|held| !same(held), time, block);
        if self.held.len() == HELD_KEYS {
            let oldest = self.held[0].id;
            self.drop_held(|held| held.id != oldest, time, block);
        }
        // Legato needs a key still down: a voice the pedal holds after its key went up
        // starts the next note afresh.
        let key_down = !self.held.is_empty();
        self.held.push(note);
        // The mono voices: everything sounding that isn't releasing.
        self.collect(|allocator, _, slot| {
            allocator.is_active(slot) && !allocator.is_releasing(slot)
        });
        if self.scratch.is_empty() {
            self.start_note(note, time, block);
        } else {
            let legato = self.mode == VoiceMode::Legato && key_down;
            self.move_to(note, legato, time, block);
        }
    }

    pub(super) fn mono_off<S: Sample>(
        &mut self,
        key: Option<u8>,
        channel: Option<u8>,
        note_id: i32,
        velocity: f32,
        time: u32,
        block: &mut Block<'_, S>,
    ) {
        let Some(index) = self
            .held
            .iter()
            .position(|held| held.id.is_released_by(key, channel, note_id))
        else {
            return;
        };
        let lifted = self.held.remove(index);
        self.collect(|allocator, _, slot| {
            allocator.is_active(slot) && !allocator.is_releasing(slot)
        });
        let sounding = self
            .scratch
            .first()
            .and_then(|&slot| self.allocator.voice(slot));
        if sounding != Some(lifted.id) {
            // An older key went up: nothing sounding changes, and that note is over.
            let _ = block.end_note(lifted.id.note_end(time));
            return;
        }
        match self.held.last().copied() {
            // Back to the latest key still down.
            Some(back) => {
                let legato = self.mode == VoiceMode::Legato;
                self.move_to(back, legato, time, block);
            }
            None => {
                for index in 0..self.scratch.len() {
                    let slot = self.scratch[index];
                    self.key_up(slot, velocity);
                }
            }
        }
    }

    /// Moves the voices in `scratch` (the mono voices) to `note` without freeing them.
    fn move_to<S: Sample>(
        &mut self,
        note: HeldKey,
        legato: bool,
        time: u32,
        block: &mut Block<'_, S>,
    ) {
        let previous_key = self.previous_key.replace(note.id.key);
        let soft = self.pedal_down(&self.soft, note.id.channel);
        self.notes_started += 1;
        let count = self.scratch.len();
        for index in 0..count {
            let slot = self.scratch[index];
            let Some(old) = self.allocator.retarget(slot, note.id) else {
                continue;
            };
            // The old note ends now unless its key is still down. Then it stays alive (the
            // voice may come back to it) and ends when the key goes up.
            if index == 0 && old != note.id && !self.held.iter().any(|held| held.id == old) {
                let _ = block.end_note(old.note_end(time));
            }
            self.note_of[slot] = self.notes_started;
            self.release_velocity[slot] = 0.0;
            self.sustained[slot] = false;
            self.latched[slot] = false;
            self.expressions.start(slot, note.id.channel);
            if let Some(voice) = self.voices.get_mut(slot) {
                voice.start(NoteStart {
                    key: note.id.key,
                    velocity: note.velocity,
                    channel: note.id.channel,
                    note_id: note.id.note_id,
                    previous_key,
                    legato,
                    unison_index: self.unison_of[slot].0,
                    unison_count: self.unison_of[slot].1,
                    stolen: false,
                    soft,
                });
            }
        }
    }

    /// Removes the held keys `keep` rejects, ending the notes of those not sounding (a
    /// sounding one ends when its voice does).
    pub(super) fn drop_held<S: Sample>(
        &mut self,
        keep: impl Fn(&HeldKey) -> bool,
        time: u32,
        block: &mut Block<'_, S>,
    ) {
        let mut index = 0;
        while index < self.held.len() {
            if keep(&self.held[index]) {
                index += 1;
                continue;
            }
            let id = self.held.remove(index).id;
            let sounding =
                (0..self.voices.len()).any(|slot| self.allocator.voice(slot) == Some(id));
            if !sounding {
                let _ = block.end_note(id.note_end(time));
            }
        }
    }

    /// The key for `slot` went up with release `velocity`: release it, or leave it to a
    /// pedal.
    fn key_up(&mut self, slot: usize, velocity: f32) {
        let Some(id) = self.allocator.voice(slot) else {
            return;
        };
        self.release_velocity[slot] = velocity;
        let held = self.pedal_down(&self.sustain, id.channel)
            || (self.latched[slot] && self.pedal_down(&self.sostenuto, id.channel));
        if held {
            self.sustained[slot] = true;
        } else {
            self.release_slot(slot);
        }
    }

    pub(super) fn release_slot(&mut self, slot: usize) {
        if self.allocator.release(slot)
            && let Some(voice) = self.voices.get_mut(slot)
        {
            voice.release_with(NoteRelease {
                velocity: self.release_velocity[slot],
            });
        }
        self.sustained[slot] = false;
        self.latched[slot] = false;
    }

    /// A pedal on `channel`, or on the MPE master of its zone.
    fn pedal_down(&self, pedal: &[bool; 16], channel: u8) -> bool {
        pedal[channel as usize & 15]
            || self
                .expressions
                .mpe()
                .and_then(|mpe| mpe.master_of(channel))
                .is_some_and(|master| pedal[master as usize])
    }

    /// Whether a pedal on `pedal_channel` reaches a voice on `channel`.
    fn pedal_reaches(&self, pedal_channel: u8, channel: u8) -> bool {
        channel == pedal_channel
            || self
                .expressions
                .mpe()
                .and_then(|mpe| mpe.master_of(channel))
                .is_some_and(|master| master == pedal_channel)
    }

    pub(super) fn pedal(&mut self, channel: u8, sustain: bool, down: bool) {
        let index = channel as usize;
        if sustain {
            self.sustain[index] = down;
        } else {
            if down == self.sostenuto[index] {
                return;
            }
            self.sostenuto[index] = down;
        }
        for slot in 0..self.voices.len() {
            let Some(id) = self.allocator.voice(slot) else {
                continue;
            };
            if self.allocator.is_releasing(slot) || !self.pedal_reaches(channel, id.channel) {
                continue;
            }
            if !sustain && down {
                // Sostenuto catches the notes held right now (keys down, not pedalled).
                if !self.sustained[slot] {
                    self.latched[slot] = true;
                }
                continue;
            }
            if !sustain {
                // Sostenuto up: its notes are free again.
                let latched = std::mem::replace(&mut self.latched[slot], false);
                if !latched {
                    continue;
                }
            }
            if self.sustained[slot]
                && !self.pedal_down(&self.sustain, id.channel)
                && !(self.latched[slot] && self.pedal_down(&self.sostenuto, id.channel))
            {
                self.release_slot(slot);
            }
        }
    }
}
