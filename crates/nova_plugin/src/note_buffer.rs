//! A time-ordered, fixed-capacity buffer of note events: for a MIDI effect that builds its
//! output from several sources, delays or quantises events, or keeps events that fall in a
//! later block.

use std::ops::Range;

use crate::events::Event;

/// Note events kept in time order (equal times in the order they were added), with range
/// operations (add shifted, clear, find by time). Allocates in
/// [`with_capacity`](Self::with_capacity) only: an event that doesn't fit is refused and
/// counted, so it is safe on the audio thread.
///
/// A MIDI delay: events wait in the buffer until their time comes round.
///
/// ```
/// use nova_plugin::{Block, Dsp, DspContext, NoteBuffer};
///
/// struct MidiDelay {
///     pending: NoteBuffer,
///     delay: i64,
/// }
///
/// impl Dsp for MidiDelay {
///     type Sample = f32;
///
///     fn new(context: &DspContext, _params: &[f32]) -> Self {
///         let delay = (context.sample_rate * 0.25) as i64; // a quarter of a second
///         MidiDelay { pending: NoteBuffer::with_capacity(1024), delay }
///     }
///
///     fn process(&mut self, block: &mut Block<'_>) {
///         for event in block.events() {
///             self.pending.insert(event.with_time_offset(self.delay));
///         }
///         let len = block.len() as u32;
///         for event in self.pending.range(0..len) {
///             block.send_note(*event);
///         }
///         self.pending.remove_range(0..len);
///         self.pending.shift(-i64::from(len));
///     }
/// }
/// ```
#[derive(Debug, Clone)]
pub struct NoteBuffer {
    events: Vec<Event>,
    dropped: usize,
}

impl NoteBuffer {
    /// Room for `capacity` events.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            events: Vec::with_capacity(capacity),
            dropped: 0,
        }
    }

    /// Events held.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// No events held.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// The most events the buffer holds.
    pub fn capacity(&self) -> usize {
        self.events.capacity()
    }

    /// Events refused because the buffer was full, since the last [`clear`](Self::clear).
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// Adds `event` after every event at or before its time. False when the buffer is full.
    pub fn insert(&mut self, event: Event) -> bool {
        if self.events.len() == self.events.capacity() {
            self.dropped += 1;
            return false;
        }
        let index = self
            .events
            .partition_point(|existing| existing.time <= event.time);
        self.events.insert(index, event);
        true
    }

    /// Adds the events of `events` whose time is in `window`, each moved by `offset`
    /// samples; events moved below 0 are dropped. Returns how many were added (fewer when
    /// the buffer fills).
    pub fn insert_from(&mut self, events: &[Event], window: Range<u32>, offset: i64) -> usize {
        let mut added = 0;
        for event in events {
            if !window.contains(&event.time) {
                continue;
            }
            let Ok(time) = u32::try_from(i64::from(event.time) + offset) else {
                continue;
            };
            if self.insert(Event { time, ..*event }) {
                added += 1;
            }
        }
        added
    }

    /// Removes every event.
    pub fn clear(&mut self) {
        self.events.clear();
        self.dropped = 0;
    }

    /// Removes the events whose time is in `range`.
    pub fn remove_range(&mut self, range: Range<u32>) {
        let (start, end) = self.bounds(range);
        self.events.drain(start..end);
    }

    /// Keeps only the events `keep` accepts.
    pub fn retain(&mut self, keep: impl FnMut(&Event) -> bool) {
        self.events.retain(keep);
    }

    /// Moves every event by `delta` samples; events that would go below 0 are removed.
    /// The order doesn't change.
    pub fn shift(&mut self, delta: i64) {
        self.events
            .retain_mut(|event| match u32::try_from(i64::from(event.time) + delta) {
                Ok(time) => {
                    event.time = time;
                    true
                }
                Err(_) => false,
            });
    }

    fn bounds(&self, range: Range<u32>) -> (usize, usize) {
        let start = self
            .events
            .partition_point(|event| event.time < range.start);
        let end = self
            .events
            .partition_point(|event| event.time < range.end)
            .max(start);
        (start, end)
    }

    /// The events whose time is in `range`, in order.
    pub fn range(&self, range: Range<u32>) -> &[Event] {
        let (start, end) = self.bounds(range);
        &self.events[start..end]
    }

    /// The events at or after `time`.
    pub fn from_time(&self, time: u32) -> &[Event] {
        let start = self.events.partition_point(|event| event.time < time);
        &self.events[start..]
    }

    /// The first event's time.
    pub fn first_time(&self) -> Option<u32> {
        self.events.first().map(|event| event.time)
    }

    /// The last event's time.
    pub fn last_time(&self) -> Option<u32> {
        self.events.last().map(|event| event.time)
    }

    /// Every event, in time order.
    pub fn as_slice(&self) -> &[Event] {
        &self.events
    }

    /// Iterates over the events in time order.
    pub fn iter(&self) -> std::slice::Iter<'_, Event> {
        self.events.iter()
    }
}

impl<'a> IntoIterator for &'a NoteBuffer {
    type Item = &'a Event;
    type IntoIter = std::slice::Iter<'a, Event>;

    fn into_iter(self) -> Self::IntoIter {
        self.events.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn times(buffer: &NoteBuffer) -> Vec<u32> {
        buffer.iter().map(|event| event.time).collect()
    }

    #[test]
    fn events_stay_in_time_order_without_allocating() {
        let mut buffer = NoteBuffer::with_capacity(8);
        nova_alloc_check::assert_no_alloc(|| {
            assert!(buffer.insert(Event::note_on(10, 60, 1.0)));
            assert!(buffer.insert(Event::note_on(0, 61, 1.0)));
            assert!(buffer.insert(Event::note_off(10, 62)));
            assert!(buffer.insert(Event::note_on(5, 63, 1.0)));
        });
        assert_eq!(times(&buffer), [0, 5, 10, 10]);
        // Equal times keep the order they were added in.
        assert!(matches!(
            buffer.as_slice()[2].kind,
            crate::EventKind::NoteOn { key: 60, .. }
        ));
        assert!(matches!(
            buffer.as_slice()[3].kind,
            crate::EventKind::NoteOff { key: Some(62), .. }
        ));
        assert_eq!(buffer.first_time(), Some(0));
        assert_eq!(buffer.last_time(), Some(10));
        assert_eq!(buffer.range(5..10).len(), 1);
        assert_eq!(buffer.from_time(6).len(), 2);
        #[expect(
            clippy::reversed_empty_ranges,
            reason = "a backwards range is the case under test"
        )]
        let backwards = 9..2;
        assert!(buffer.range(backwards).is_empty());
    }

    #[test]
    fn range_operations() {
        let mut source = NoteBuffer::with_capacity(16);
        for time in [0, 4, 8, 12] {
            source.insert(Event::note_on(time, 60, 1.0));
        }
        let mut buffer = NoteBuffer::with_capacity(5);
        // 4 and 8 fall in the window and move by -2; nothing goes below 0.
        assert_eq!(buffer.insert_from(source.as_slice(), 4..12, -2), 2);
        assert_eq!(times(&buffer), [2, 6]);
        assert_eq!(
            buffer.insert_from(source.as_slice(), 0..100, -3),
            3,
            "0 goes below 0"
        );
        assert_eq!(times(&buffer), [1, 2, 5, 6, 9]);
        // Full: refused and counted.
        assert!(!buffer.insert(Event::note_on(3, 1, 1.0)));
        assert_eq!(buffer.dropped(), 1);
        buffer.remove_range(2..6);
        assert_eq!(times(&buffer), [1, 6, 9]);
        buffer.shift(-5);
        assert_eq!(times(&buffer), [1, 4], "the event at 1 went below 0");
        buffer.retain(|event| event.time > 2);
        assert_eq!(times(&buffer), [4]);
        assert_eq!(Event::note_on(3, 60, 1.0).with_time_offset(-10).time, 0);
        buffer.clear();
        assert!(buffer.is_empty() && buffer.dropped() == 0);
        assert_eq!(buffer.first_time(), None);
    }
}
