//! Voice allocation for instruments.
//!
//! [`VoiceAllocator`] only tracks which slot plays which note; your voices live in your own
//! array, indexed by the slot it returns. It never allocates after [`VoiceAllocator::new`],
//! so it is safe on the audio thread.
//!
//! Stealing order when every allowed voice is busy: the oldest releasing voice, then a
//! held voice chosen by the [`StealPolicy`] (the oldest, by default). Every voice that
//! stops (finished, stolen or choked) should be reported to the host with
//! [`Block::end_note`](crate::Block::end_note); the allocator hands back the [`VoiceId`]
//! to report.
//!
//! [`Polyphony`](crate::Polyphony) builds on this and does the reporting itself; use the
//! allocator directly for voice handling Polyphony doesn't cover.

use crate::plugin_dsp::NoteEnd;

/// The note a voice is playing, as the host identified it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceId {
    /// The key, 0..=127.
    pub key: u8,
    /// The MIDI channel, 0..=15.
    pub channel: u8,
    /// CLAP note ID, or -1.
    pub note_id: i32,
    /// The note port the note arrived on.
    pub port: i16,
}

impl VoiceId {
    /// The host notification for this voice ending at `time` (samples into the block).
    pub fn note_end(&self, time: u32) -> NoteEnd {
        NoteEnd {
            time,
            key: self.key as i16,
            channel: self.channel as i16,
            port: self.port,
            note_id: self.note_id,
        }
    }

    /// Whether an event aimed at a note means this voice: by note ID when the host sends
    /// one and the voice has one (it identifies the voice on its own), else by key and
    /// channel, where `None` matches any.
    pub(crate) fn matches(&self, key: Option<u8>, channel: Option<u8>, note_id: i32) -> bool {
        if note_id >= 0 && self.note_id >= 0 {
            self.note_id == note_id
        } else {
            key.is_none_or(|key| key == self.key)
                && channel.is_none_or(|channel| channel == self.channel)
        }
    }

    /// As [`matches`](Self::matches), for a note off: one that isn't matched by note ID
    /// must name its key, so a missing key is no wildcard here.
    pub(crate) fn is_released_by(
        &self,
        key: Option<u8>,
        channel: Option<u8>,
        note_id: i32,
    ) -> bool {
        let by_note_id = note_id >= 0 && self.note_id >= 0;
        (by_note_id || key.is_some()) && self.matches(key, channel, note_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotState {
    Free,
    Held,
    Releasing,
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    state: SlotState,
    id: VoiceId,
    /// Order of the note-on; smaller is older.
    started: u64,
}

/// Where a new note goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allocation {
    /// The slot the new note plays in: the index into your voices.
    pub slot: usize,
    /// The voice that was playing in `slot` and was cut off, if any. Report it ended.
    pub stolen: Option<VoiceId>,
}

/// Which held voice a new note takes when every allowed voice is busy. A releasing voice is
/// always taken first (the oldest), whatever the policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum StealPolicy {
    /// The oldest held note.
    #[default]
    Oldest,
    /// The oldest held note that isn't the lowest or highest held key, so a bass note and
    /// the top of a melody keep sounding under a held chord. The outer keys go only when
    /// nothing else is left.
    ProtectOuter,
    /// The lowest held key (the oldest of equals).
    Lowest,
    /// The highest held key (the oldest of equals).
    Highest,
}

/// Tracks which voice slot plays which note: allocation, release and stealing.
#[derive(Debug, Clone)]
pub struct VoiceAllocator {
    slots: Vec<Slot>,
    limit: usize,
    counter: u64,
    policy: StealPolicy,
    /// Voices started at or after this count belong to the note being started now
    /// ([`begin_note`](Self::begin_note)) and aren't stolen for it.
    note_start: u64,
}

impl VoiceAllocator {
    /// `capacity` is the most voices that can ever sound; allocate your voices to match.
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            slots: vec![
                Slot {
                    state: SlotState::Free,
                    id: VoiceId {
                        key: 0,
                        channel: 0,
                        note_id: -1,
                        port: 0
                    },
                    started: 0,
                };
                capacity
            ],
            limit: capacity,
            counter: 0,
            policy: StealPolicy::Oldest,
            note_start: u64::MAX,
        }
    }

    /// Sets which held voice a new note takes when every allowed voice is busy.
    pub fn set_steal_policy(&mut self, policy: StealPolicy) {
        self.policy = policy;
    }

    /// The current [`StealPolicy`].
    pub fn steal_policy(&self) -> StealPolicy {
        self.policy
    }

    /// Call before starting the voices of one note when it takes several (unison): until
    /// the next `begin_note`, the voices started for it aren't stolen by its own later
    /// voices. Not needed for one voice per note.
    pub fn begin_note(&mut self) {
        self.note_start = self.counter + 1;
    }

    /// The most voices that can ever sound (`new`'s `capacity`).
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// How many voices may sound at once (1..=capacity). Lowering it doesn't cut voices
    /// that are already playing; new notes steal until the count fits.
    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit.clamp(1, self.slots.len());
    }

    /// How many voices may sound at once ([`set_limit`](Self::set_limit)).
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Voices that are held or releasing.
    pub fn active_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.state != SlotState::Free)
            .count()
    }

    /// Slots that are sounding, held or releasing.
    pub fn active(&self) -> impl Iterator<Item = usize> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.state != SlotState::Free)
            .map(|(index, _)| index)
    }

    /// The voice in `slot` is sounding, held or releasing.
    pub fn is_active(&self, slot: usize) -> bool {
        self.slots
            .get(slot)
            .is_some_and(|slot| slot.state != SlotState::Free)
    }

    /// The voice in `slot` was released and is still sounding.
    pub fn is_releasing(&self, slot: usize) -> bool {
        self.slots
            .get(slot)
            .is_some_and(|slot| slot.state == SlotState::Releasing)
    }

    /// The note the voice in `slot` plays; `None` for a free slot.
    pub fn voice(&self, slot: usize) -> Option<VoiceId> {
        self.slots
            .get(slot)
            .filter(|slot| slot.state != SlotState::Free)
            .map(|slot| slot.id)
    }

    /// When the voice in `slot` started, as a count that grows with every note (larger is
    /// newer); `None` for a free slot. For "last note played" choices.
    pub fn start_order(&self, slot: usize) -> Option<u64> {
        self.slots
            .get(slot)
            .filter(|slot| slot.state != SlotState::Free)
            .map(|slot| slot.started)
    }

    /// Picks a free slot for a new note without stealing: `None` when every allowed voice
    /// is busy, releasing ones included.
    pub fn try_note_on(&mut self, id: VoiceId) -> Option<Allocation> {
        if self.active_count() >= self.limit {
            return None;
        }
        let slot = self
            .slots
            .iter()
            .position(|slot| slot.state == SlotState::Free)?;
        self.counter += 1;
        self.slots[slot] = Slot {
            state: SlotState::Held,
            id,
            started: self.counter,
        };
        Some(Allocation { slot, stolen: None })
    }

    /// Picks a slot for a new note. Start your voice there.
    pub fn note_on(&mut self, id: VoiceId) -> Allocation {
        self.counter += 1;
        let started = self.counter;
        // Over the limit (it was lowered): steal before taking a free slot.
        let slot = if self.active_count() < self.limit {
            self.slots
                .iter()
                .position(|slot| slot.state == SlotState::Free)
        } else {
            None
        }
        .unwrap_or_else(|| self.steal_candidate());
        let previous = self.slots[slot];
        let stolen = (previous.state != SlotState::Free).then_some(previous.id);
        self.slots[slot] = Slot {
            state: SlotState::Held,
            id,
            started,
        };
        Allocation { slot, stolen }
    }

    fn steal_candidate(&self) -> usize {
        self.steal_from(|slot| slot.started < self.note_start)
            // Every busy voice belongs to the note being started: take its oldest.
            .or_else(|| self.steal_from(|_| true))
            .unwrap_or(0)
    }

    /// The slot to steal among those `allowed`, by the policy.
    fn steal_from(&self, allowed: impl Fn(&Slot) -> bool) -> Option<usize> {
        let allowed = &allowed;
        let candidates = |state: SlotState| {
            self.slots
                .iter()
                .enumerate()
                .filter(move |(_, slot)| slot.state == state && allowed(slot))
        };
        if let Some((index, _)) =
            candidates(SlotState::Releasing).min_by_key(|(_, slot)| slot.started)
        {
            return Some(index);
        }
        let held = candidates(SlotState::Held);
        let pick = match self.policy {
            StealPolicy::Oldest => held.min_by_key(|(_, slot)| slot.started),
            StealPolicy::Lowest => held.min_by_key(|(_, slot)| (slot.id.key, slot.started)),
            StealPolicy::Highest => {
                held.min_by_key(|(_, slot)| (std::cmp::Reverse(slot.id.key), slot.started))
            }
            StealPolicy::ProtectOuter => {
                let keys = || candidates(SlotState::Held).map(|(_, slot)| slot.id.key);
                let (low, high) = (keys().min()?, keys().max()?);
                candidates(SlotState::Held)
                    .filter(|(_, slot)| slot.id.key != low && slot.id.key != high)
                    .min_by_key(|(_, slot)| slot.started)
                    .or_else(|| held.min_by_key(|(_, slot)| slot.started))
            }
        };
        pick.map(|(index, _)| index)
    }

    /// Marks the held voice for this note as releasing and returns its slot. Start the
    /// voice's release there; call [`finish`](Self::finish) when it falls silent. `key` is
    /// `None` when the host sent only a note ID.
    pub fn note_off(
        &mut self,
        key: Option<u8>,
        channel: Option<u8>,
        note_id: i32,
    ) -> Option<usize> {
        let slot = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| {
                slot.state == SlotState::Held && slot.id.is_released_by(key, channel, note_id)
            })
            .min_by_key(|(_, slot)| slot.started)
            .map(|(index, _)| index)?;
        self.slots[slot].state = SlotState::Releasing;
        Some(slot)
    }

    /// Releases every held voice (sustain-off / all-notes-off), on `channel` or on all
    /// channels for `None`. Calls `f` with each slot.
    pub fn release_all(&mut self, channel: Option<u8>, mut f: impl FnMut(usize)) {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if slot.state == SlotState::Held
                && channel.is_none_or(|channel| channel == slot.id.channel)
            {
                slot.state = SlotState::Releasing;
                f(index);
            }
        }
    }

    /// Marks one held voice as releasing (the key went up, or a pedal let go). False if it
    /// wasn't held.
    pub fn release(&mut self, slot: usize) -> bool {
        match self.slots.get_mut(slot) {
            Some(entry) if entry.state == SlotState::Held => {
                entry.state = SlotState::Releasing;
                true
            }
            _ => false,
        }
    }

    /// Gives a sounding voice a new note without freeing it (mono and legato playing):
    /// it is held again, as the newest voice. Returns the note it was playing, to report
    /// with `end_note`; `None` if the slot was free.
    pub fn retarget(&mut self, slot: usize, id: VoiceId) -> Option<VoiceId> {
        self.counter += 1;
        let started = self.counter;
        let entry = self.slots.get_mut(slot)?;
        if entry.state == SlotState::Free {
            return None;
        }
        let previous = entry.id;
        *entry = Slot {
            state: SlotState::Held,
            id,
            started,
        };
        Some(previous)
    }

    /// Frees a voice now. Returns what it was playing, to report with `end_note`.
    pub fn finish(&mut self, slot: usize) -> Option<VoiceId> {
        let entry = self.slots.get_mut(slot)?;
        if entry.state == SlotState::Free {
            return None;
        }
        entry.state = SlotState::Free;
        Some(entry.id)
    }

    /// Stops matching voices immediately (CLAP choke). `None` matches anything. Calls `f`
    /// with each freed slot and its voice.
    pub fn choke(
        &mut self,
        key: Option<u8>,
        channel: Option<u8>,
        note_id: i32,
        mut f: impl FnMut(usize, VoiceId),
    ) {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if slot.state == SlotState::Free {
                continue;
            }
            if slot.id.matches(key, channel, note_id) {
                slot.state = SlotState::Free;
                f(index, slot.id);
            }
        }
    }

    /// Calls `f` with every sounding voice an event aimed at a note matches: by note ID
    /// when the host gives one, else by key and channel (`None` matches any), as CLAP
    /// per-note expressions and modulation do.
    pub fn for_each_matching(
        &self,
        key: Option<u8>,
        channel: Option<u8>,
        note_id: i32,
        mut f: impl FnMut(usize),
    ) {
        for (index, slot) in self.slots.iter().enumerate() {
            if slot.state == SlotState::Free {
                continue;
            }
            if slot.id.matches(key, channel, note_id) {
                f(index);
            }
        }
    }

    /// Frees everything without reporting (deactivation, reset).
    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            slot.state = SlotState::Free;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(key: u8) -> VoiceId {
        VoiceId {
            key,
            channel: 0,
            note_id: -1,
            port: 0,
        }
    }

    #[test]
    fn fills_free_slots_then_steals_the_oldest_releasing_voice() {
        let mut voices = VoiceAllocator::new(3);
        let a = voices.note_on(id(60));
        let b = voices.note_on(id(62));
        let c = voices.note_on(id(64));
        assert_eq!([a.slot, b.slot, c.slot], [0, 1, 2]);
        assert!(a.stolen.is_none() && c.stolen.is_none());
        // Release the newest first; the oldest *releasing* voice is still stolen first.
        assert_eq!(voices.note_off(Some(64), Some(0), -1), Some(2));
        assert_eq!(voices.note_off(Some(62), Some(0), -1), Some(1));
        let d = voices.note_on(id(65));
        assert_eq!(d.slot, 1);
        assert_eq!(d.stolen, Some(id(62)));
    }

    #[test]
    fn steals_the_oldest_held_voice_when_nothing_is_releasing() {
        let mut voices = VoiceAllocator::new(2);
        voices.note_on(id(60));
        voices.note_on(id(62));
        let c = voices.note_on(id(64));
        assert_eq!(
            c,
            Allocation {
                slot: 0,
                stolen: Some(id(60))
            }
        );
        // The stolen note's off finds nothing.
        assert_eq!(voices.note_off(Some(60), Some(0), -1), None);
    }

    #[test]
    fn steal_policies_pick_the_held_voice() {
        let chord = |policy: StealPolicy| {
            let mut voices = VoiceAllocator::new(4);
            voices.set_steal_policy(policy);
            // Oldest first: the bass, the top, then two inner notes.
            for key in [40, 72, 60, 64] {
                voices.note_on(id(key));
            }
            voices.note_on(id(67)).stolen.map(|voice| voice.key)
        };
        assert_eq!(chord(StealPolicy::Oldest), Some(40));
        assert_eq!(chord(StealPolicy::ProtectOuter), Some(60));
        assert_eq!(chord(StealPolicy::Lowest), Some(40));
        assert_eq!(chord(StealPolicy::Highest), Some(72));

        // Only the outer keys left: ProtectOuter takes the oldest of them.
        let mut voices = VoiceAllocator::new(2);
        voices.set_steal_policy(StealPolicy::ProtectOuter);
        voices.note_on(id(40));
        voices.note_on(id(72));
        assert_eq!(voices.note_on(id(60)).stolen, Some(id(40)));

        // A releasing voice goes first whatever the policy.
        let mut voices = VoiceAllocator::new(2);
        voices.set_steal_policy(StealPolicy::Highest);
        voices.note_on(id(40));
        voices.note_on(id(72));
        voices.note_off(Some(40), Some(0), -1);
        assert_eq!(voices.note_on(id(60)).stolen, Some(id(40)));
    }

    #[test]
    fn a_notes_own_unison_voices_are_not_stolen_for_it() {
        let mut voices = VoiceAllocator::new(3);
        voices.set_steal_policy(StealPolicy::Lowest);
        voices.begin_note();
        voices.note_on(id(60));
        voices.begin_note();
        voices.note_on(id(62));
        voices.note_on(id(62));
        // Two voices for key 30: the second must not steal the first (the lowest key).
        voices.begin_note();
        let first = voices.note_on(id(30));
        let second = voices.note_on(id(30));
        assert_eq!(first.stolen, Some(id(60)));
        assert_eq!(second.stolen, Some(id(62)));
        // More voices than the limit: the note's own oldest voice goes last.
        let third = voices.note_on(id(30));
        assert_eq!(third.stolen, Some(id(62)));
        let fourth = voices.note_on(id(30));
        assert_eq!(fourth.stolen, Some(id(30)));
        assert_eq!(fourth.slot, first.slot);
    }

    #[test]
    fn a_lower_limit_steals_before_using_free_slots() {
        let mut voices = VoiceAllocator::new(4);
        voices.note_on(id(60));
        voices.note_on(id(62));
        voices.set_limit(1);
        let c = voices.note_on(id(64));
        assert_eq!(c.stolen, Some(id(60)));
        assert_eq!(
            voices.active_count(),
            2,
            "lowering the limit doesn't cut playing voices"
        );
    }

    #[test]
    fn note_ids_identify_voices_when_present() {
        let mut voices = VoiceAllocator::new(4);
        voices.note_on(VoiceId {
            note_id: 7,
            ..id(60)
        });
        voices.note_on(VoiceId {
            note_id: 8,
            ..id(60)
        });
        assert_eq!(voices.note_off(Some(60), Some(0), 8), Some(1));
        assert_eq!(voices.note_off(Some(60), Some(0), 8), None);
        assert_eq!(voices.note_off(Some(60), Some(0), 7), Some(0));
        // A key-less release (CLAP wildcard key) finds the voice by its note ID.
        let slot = voices
            .note_on(VoiceId {
                note_id: 9,
                ..id(64)
            })
            .slot;
        assert_eq!(voices.note_off(None, Some(0), 9), Some(slot));
        // A wildcard channel (CLAP channel -1) matches the key on any channel.
        let slot = voices
            .note_on(VoiceId {
                channel: 5,
                ..id(67)
            })
            .slot;
        assert_eq!(voices.note_off(Some(67), None, -1), Some(slot));
    }

    #[test]
    fn finish_and_choke_free_voices_and_report_them() {
        let mut voices = VoiceAllocator::new(4);
        voices.note_on(id(60));
        voices.note_on(VoiceId {
            channel: 1,
            ..id(62)
        });
        voices.note_on(id(64));
        assert_eq!(voices.finish(0), Some(id(60)));
        assert_eq!(voices.finish(0), None);
        let mut choked = Vec::new();
        voices.choke(None, Some(1), -1, |slot, voice| {
            choked.push((slot, voice.key))
        });
        assert_eq!(choked, vec![(1, 62)]);
        assert_eq!(voices.active().collect::<Vec<_>>(), vec![2]);
        assert_eq!(voices.voice(2).unwrap().note_end(5).key, 64);
    }

    #[test]
    fn release_all_releases_only_held_voices() {
        let mut voices = VoiceAllocator::new(3);
        voices.note_on(id(60));
        voices.note_on(id(62));
        voices.note_off(Some(60), Some(0), -1);
        let mut released = Vec::new();
        voices.release_all(None, |slot| released.push(slot));
        assert_eq!(released, vec![1]);
        assert!(voices.is_releasing(0) && voices.is_releasing(1));
    }
}
