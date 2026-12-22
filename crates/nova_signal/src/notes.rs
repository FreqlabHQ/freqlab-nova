//! Lock-free active-note state for the `notes` signal.
//!
//! The audio thread records note on/off as it processes events. The analysis worker reads
//! a snapshot when the generation counter changes.

use std::sync::atomic::{AtomicU64, Ordering};

/// MIDI keys tracked: one slot each.
pub const NOTE_KEYS: usize = 128;
/// Values per active note in a `notes` frame: key, velocity, channel, note ID.
pub const NOTE_FIELDS: usize = 4;
/// The largest note ID a frame carries. Frame values are `f32`, which holds whole numbers
/// exactly up to 2^24; a larger ID would round to another note's.
const MAX_FRAME_NOTE_ID: i32 = 1 << 24;

/// A key's note packed into one atomic, so a reader never pairs one note's velocity with
/// another note's channel or ID: bits 0..16 velocity (0 = off, else 1..=65535 for
/// 0..=1, MIDI 2.0's resolution), bits 16..24 channel, bits 32..64 the CLAP note ID.
#[derive(Clone, Copy)]
struct Key(u64);

impl Key {
    const VELOCITY: u64 = 0xFFFF;
    const OFF: Self = Self::new(0, 0, -1);

    const fn new(velocity: u16, channel: u8, note_id: i32) -> Self {
        Self(velocity as u64 | (channel as u64) << 16 | (note_id as u32 as u64) << 32)
    }

    /// A zero velocity would read as "off"; it keeps the smallest positive value instead.
    fn on(velocity: f32, channel: u8, note_id: i32) -> Self {
        let velocity = (velocity.clamp(0.0, 1.0) * 65_535.0).round() as u16;
        Self::new(velocity.max(1), channel, note_id)
    }

    fn released(self) -> Self {
        Self(self.0 & !Self::VELOCITY)
    }

    fn is_on(self) -> bool {
        self.0 & Self::VELOCITY != 0
    }

    fn velocity(self) -> f32 {
        (self.0 & Self::VELOCITY) as f32 / 65_535.0
    }

    fn channel(self) -> u8 {
        (self.0 >> 16) as u8
    }

    fn note_id(self) -> i32 {
        (self.0 >> 32) as u32 as i32
    }

    /// The note ID as a frame value: exact, or -1 (no ID) when the host gave none or one
    /// too large for an `f32` to hold.
    fn frame_note_id(self) -> f32 {
        let id = self.note_id();
        if (0..=MAX_FRAME_NOTE_ID).contains(&id) {
            id as f32
        } else {
            -1.0
        }
    }
}

/// The notes an instance is playing, written by the audio thread and read by the analysis
/// worker without locks. One slot per MIDI key: a key held on two channels at once
/// reports the most recent one.
pub struct NoteState {
    generation: AtomicU64,
    sample_position: AtomicU64,
    keys: [AtomicU64; NOTE_KEYS],
}

impl std::fmt::Debug for NoteState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoteState")
            .field("generation", &self.generation)
            .field("sample_position", &self.sample_position)
            .finish_non_exhaustive()
    }
}

impl Default for NoteState {
    fn default() -> Self {
        Self::new()
    }
}

impl NoteState {
    /// No key held.
    pub fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            sample_position: AtomicU64::new(0),
            keys: std::array::from_fn(|_| AtomicU64::new(Key::OFF.0)),
        }
    }

    fn key(&self, slot: usize) -> Key {
        Key(self.keys[slot].load(Ordering::Relaxed))
    }

    fn set(&self, slot: usize, key: Key) {
        self.keys[slot].store(key.0, Ordering::Relaxed);
    }

    /// `[audio-thread]`
    pub fn note_on(&self, key: u8, channel: u8, note_id: i32, velocity: f32, position: u64) {
        let slot = key as usize;
        if slot >= NOTE_KEYS {
            return;
        }
        self.set(slot, Key::on(velocity, channel, note_id));
        self.publish(position);
    }

    /// `[audio-thread]`
    pub fn note_off(&self, key: u8, position: u64) {
        let slot = key as usize;
        if slot < NOTE_KEYS {
            self.set(slot, self.key(slot).released());
            self.publish(position);
        }
    }

    /// `[audio-thread]` A release identified by CLAP note ID only (wildcard key).
    pub fn note_off_by_id(&self, note_id: i32, position: u64) {
        if note_id < 0 {
            return;
        }
        let mut changed = false;
        for slot in 0..NOTE_KEYS {
            let key = self.key(slot);
            if key.is_on() && key.note_id() == note_id {
                self.set(slot, key.released());
                changed = true;
            }
        }
        if changed {
            self.publish(position);
        }
    }

    /// `[audio-thread]` Releases the keys held on `channel`.
    pub fn channel_off(&self, channel: u8, position: u64) {
        for slot in 0..NOTE_KEYS {
            let key = self.key(slot);
            if key.channel() == channel {
                self.set(slot, key.released());
            }
        }
        self.publish(position);
    }

    /// `[audio-thread]` Choke, all-notes-off or reset.
    pub fn all_off(&self, position: u64) {
        for slot in 0..NOTE_KEYS {
            self.set(slot, self.key(slot).released());
        }
        self.publish(position);
    }

    fn publish(&self, position: u64) {
        self.sample_position.store(position, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Counts the changes so far: a reader takes a new snapshot when it moves.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// The sample position of the last change.
    pub fn sample_position(&self) -> u64 {
        self.sample_position.load(Ordering::Relaxed)
    }

    /// How many keys are held.
    pub fn active_count(&self) -> usize {
        (0..NOTE_KEYS)
            .filter(|&slot| self.key(slot).is_on())
            .count()
    }

    /// Appends `[key, velocity, channel, note_id]` for each active key, lowest key first.
    /// `note_id` is -1 for a note without an ID, and for an ID above 2^24, which a frame
    /// value can't hold exactly.
    pub fn write_active(&self, out: &mut Vec<f32>) {
        for slot in 0..NOTE_KEYS {
            let key = self.key(slot);
            if key.is_on() {
                out.extend([
                    slot as f32,
                    key.velocity(),
                    f32::from(key.channel()),
                    key.frame_note_id(),
                ]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_active_notes() {
        let notes = NoteState::new();
        let g0 = notes.generation();
        notes.note_on(60, 0, 7, 0.8, 100);
        notes.note_on(64, 1, -1, 0.5, 120);
        assert!(notes.generation() > g0);
        let mut out = Vec::new();
        notes.write_active(&mut out);
        // Velocities keep 16 bits: 0.8 is exact, 0.5 lands within 1/65535.
        assert_eq!(out[..5], [60.0, 0.8, 0.0, 7.0, 64.0]);
        assert!((out[5] - 0.5).abs() <= 1.0 / 65_535.0);
        assert_eq!(out[6..], [1.0, -1.0]);
        notes.note_off(60, 200);
        out.clear();
        notes.write_active(&mut out);
        assert_eq!((out.len(), out[0], out[2], out[3]), (4, 64.0, 1.0, -1.0));
        assert_eq!(notes.sample_position(), 200);
        notes.all_off(300);
        assert_eq!(notes.active_count(), 0);
    }

    #[test]
    fn ignores_out_of_range_keys_and_zero_velocity_stays_on() {
        let notes = NoteState::new();
        notes.note_on(200, 0, 0, 1.0, 0);
        assert_eq!(notes.active_count(), 0);
        notes.note_on(10, 0, 0, 0.0, 0);
        assert_eq!(notes.active_count(), 1);
    }

    #[test]
    fn a_key_keeps_its_channel_and_id_through_release_and_ids_release_their_key() {
        let notes = NoteState::new();
        notes.note_on(60, 15, i32::MAX, 1.0, 0);
        notes.note_on(61, 3, 42, 0.25, 0);
        notes.note_off_by_id(42, 1);
        notes.channel_off(3, 2);
        let mut out = Vec::new();
        notes.write_active(&mut out);
        assert_eq!(out, vec![60.0, 1.0, 15.0, -1.0]);
        // A wildcard ID or a negative one releases nothing.
        notes.note_off_by_id(-1, 3);
        assert_eq!(notes.active_count(), 1);
        notes.note_on(62, 0, -1, f32::NAN, 4);
        assert_eq!(
            notes.active_count(),
            2,
            "a NaN velocity still turns the key on"
        );
    }

    #[test]
    fn a_note_id_is_reported_exactly_or_not_at_all() {
        // Frame values are f32, which holds whole numbers exactly up to 2^24. One past
        // that would round to its neighbour's ID.
        let notes = NoteState::new();
        notes.note_on(60, 0, 1 << 24, 1.0, 0);
        notes.note_on(61, 0, (1 << 24) + 1, 1.0, 0);
        notes.note_on(62, 0, i32::MAX, 1.0, 0);
        let mut out = Vec::new();
        notes.write_active(&mut out);
        let ids: Vec<f32> = out.chunks(NOTE_FIELDS).map(|note| note[3]).collect();
        assert_eq!(ids, [16_777_216.0, -1.0, -1.0]);
        // The ID itself is kept whole: a release by ID still finds its key.
        notes.note_off_by_id((1 << 24) + 1, 1);
        assert_eq!(notes.active_count(), 2);
    }

    #[test]
    fn audio_thread_calls_do_not_allocate() {
        let notes = NoteState::new();
        nova_alloc_check::assert_no_alloc(|| {
            notes.note_on(60, 0, 1, 1.0, 0);
            notes.note_off(60, 10);
            notes.all_off(20);
        });
    }
}
