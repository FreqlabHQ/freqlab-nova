//! Fixed-capacity event storage for backends that translate events around the call
//! (VST3, AU, the standalone): sized at activation, never allocating on the audio thread.

use super::{InputEvent, MidiSysexEvent, OutputEvent};

/// Collects a call's output events for the backend to translate afterwards. SysEx bytes
/// are copied into a pool, so the events stay readable after the plugin's own buffers are
/// gone. Events or bytes beyond the capacity are refused and counted.
pub struct EventBuffer {
    events: Vec<Stored>,
    sysex: Vec<u8>,
    event_capacity: usize,
    sysex_capacity: usize,
    dropped: u32,
}

impl std::fmt::Debug for EventBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventBuffer")
            .field("len", &self.events.len())
            .field("event_capacity", &self.event_capacity)
            .field("sysex_capacity", &self.sysex_capacity)
            .field("dropped", &self.dropped)
            .finish_non_exhaustive()
    }
}

/// An output event with its SysEx bytes moved to the pool.
enum Stored {
    Event(OutputEvent<'static>),
    Sysex {
        time: u32,
        port_index: u16,
        start: usize,
        len: usize,
    },
}

impl EventBuffer {
    /// Room for `events` events and `sysex_bytes` bytes of SysEx. `[non-realtime]`
    pub fn with_capacity(events: usize, sysex_bytes: usize) -> Self {
        Self {
            events: Vec::with_capacity(events),
            sysex: Vec::with_capacity(sysex_bytes),
            event_capacity: events,
            sysex_capacity: sysex_bytes,
            dropped: 0,
        }
    }

    /// Empties the buffer and resets the dropped count. `[realtime-safe]`
    pub fn clear(&mut self) {
        self.events.clear();
        self.sysex.clear();
        self.dropped = 0;
    }

    /// Empties the events and resets the dropped count, keeping the SysEx pool: bytes
    /// already handed out stay where they are and later messages are stored after them.
    /// For a backend that renders one host call in several passes and gives the host
    /// pointers into the pool, which must outlive the call. `[realtime-safe]`
    pub fn clear_events(&mut self) {
        self.events.clear();
        self.dropped = 0;
    }

    /// False, and counted in [`EventBuffer::dropped`], when it doesn't fit. `[realtime-safe]`
    pub fn try_push(&mut self, event: OutputEvent<'_>) -> bool {
        if self.events.len() == self.event_capacity {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        let stored = match event {
            OutputEvent::MidiSysex(sysex) => {
                let start = self.sysex.len();
                if self.sysex_capacity - start < sysex.data.len() {
                    self.dropped = self.dropped.saturating_add(1);
                    return false;
                }
                self.sysex.extend_from_slice(sysex.data);
                Stored::Sysex {
                    time: sysex.time,
                    port_index: sysex.port_index,
                    start,
                    len: sysex.data.len(),
                }
            }
            OutputEvent::NoteOn(event) => Stored::Event(OutputEvent::NoteOn(event)),
            OutputEvent::NoteOff(event) => Stored::Event(OutputEvent::NoteOff(event)),
            OutputEvent::NoteChoke(event) => Stored::Event(OutputEvent::NoteChoke(event)),
            OutputEvent::NoteEnd(event) => Stored::Event(OutputEvent::NoteEnd(event)),
            OutputEvent::NoteExpression(event) => Stored::Event(OutputEvent::NoteExpression(event)),
            OutputEvent::Midi(event) => Stored::Event(OutputEvent::Midi(event)),
            OutputEvent::Midi2(event) => Stored::Event(OutputEvent::Midi2(event)),
            OutputEvent::ParamValue(event) => Stored::Event(OutputEvent::ParamValue(event)),
            OutputEvent::ParamMod(event) => Stored::Event(OutputEvent::ParamMod(event)),
            OutputEvent::ParamGestureBegin(event) => {
                Stored::Event(OutputEvent::ParamGestureBegin(event))
            }
            OutputEvent::ParamGestureEnd(event) => {
                Stored::Event(OutputEvent::ParamGestureEnd(event))
            }
        };
        self.events.push(stored);
        true
    }

    /// Events collected in this block.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether nothing was collected since the last clear; refused events don't count.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Events refused since the last [`EventBuffer::clear`].
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// The events in the order they were pushed. `[realtime-safe]`
    pub fn iter(&self) -> impl Iterator<Item = OutputEvent<'_>> + '_ {
        self.events.iter().map(|stored| match stored {
            Stored::Event(event) => event.clone(),
            &Stored::Sysex {
                time,
                port_index,
                start,
                len,
            } => OutputEvent::MidiSysex(MidiSysexEvent {
                time,
                port_index,
                data: &self.sysex[start..start + len],
            }),
        })
    }
}

/// Storage for one call's translated input events, reused every block.
///
/// Events may borrow the host's data for the call (SysEx bytes), so the queue is lent out
/// per block with [`InputEventQueue::begin`], whose borrow ends with the call.
pub struct InputEventQueue {
    // After a block ends this still holds that block's events, whose borrows are dead.
    // Nothing may read them except through an `InputEventBlock`; see `begin`.
    events: Vec<InputEvent<'static>>,
    dropped: u32,
}

// Written by hand: a derived `Debug` would print the last block's events, and their
// SysEx slices point into host memory that is gone once the block ends.
impl std::fmt::Debug for InputEventQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputEventQueue")
            .field("capacity", &self.events.capacity())
            .field("dropped", &self.dropped)
            .finish_non_exhaustive()
    }
}

impl InputEventQueue {
    /// Room for `events` events per block. `[non-realtime]`
    pub fn with_capacity(events: usize) -> Self {
        Self {
            events: Vec::with_capacity(events),
            dropped: 0,
        }
    }

    /// The most events one block can hold.
    pub fn capacity(&self) -> usize {
        self.events.capacity()
    }

    /// An empty block to fill. `[realtime-safe]`
    pub fn begin<'a>(&'a mut self) -> InputEventBlock<'a> {
        self.events.clear();
        self.dropped = 0;
        // SAFETY: the vector is empty, so no event of the old lifetime remains, and
        // `InputEvent` has no drop glue. Events pushed through the block live for `'a`;
        // the next `begin` clears them before anything reads the vector again. Nothing
        // else reads its elements: the queue has no accessor for them, and its `Debug`
        // is written by hand to print none.
        let events = unsafe {
            &mut *(&mut self.events as *mut Vec<InputEvent<'static>>).cast::<Vec<InputEvent<'a>>>()
        };
        InputEventBlock {
            events,
            dropped: &mut self.dropped,
        }
    }
}

/// One block's input events, kept sorted by time as they are pushed.
#[derive(Debug)]
pub struct InputEventBlock<'a> {
    events: &'a mut Vec<InputEvent<'a>>,
    dropped: &'a mut u32,
}

impl<'a> InputEventBlock<'a> {
    /// Inserts `event` after every event at or before its time, so events at the same
    /// time keep their push order. Pushing in time order (a merge of the format's sorted
    /// queues) costs O(1) per event. False, and counted, when the queue is full.
    /// `[realtime-safe]`
    pub fn push(&mut self, event: InputEvent<'a>) -> bool {
        if self.events.len() == self.events.capacity() {
            *self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        let time = event.time();
        let at = self
            .events
            .iter()
            .rposition(|earlier| earlier.time() <= time)
            .map_or(0, |index| index + 1);
        self.events.insert(at, event);
        true
    }

    /// Events refused in this block.
    pub fn dropped(&self) -> u32 {
        *self.dropped
    }

    /// The block's events, sorted by time.
    pub fn as_slice(&self) -> &[InputEvent<'a>] {
        self.events
    }

    /// The block's events, for [`super::InputEvents::from_slice`].
    pub fn events(self) -> &'a [InputEvent<'a>] {
        self.events
    }
}

#[cfg(test)]
mod tests {
    use super::{EventBuffer, InputEventQueue};
    use crate::{InputEvent, MidiEvent, MidiSysexEvent, OutputEvent, ParamValueEvent};

    fn param(time: u32, param_id: u32) -> InputEvent<'static> {
        InputEvent::ParamValue(ParamValueEvent {
            time,
            param_id,
            value: 0.0,
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
        })
    }

    #[test]
    fn the_buffer_keeps_sysex_bytes_and_counts_what_it_refuses() {
        let mut buffer = EventBuffer::with_capacity(3, 4);
        let bytes = vec![0xf0, 0x7e, 0xf7];
        assert!(buffer.try_push(OutputEvent::MidiSysex(MidiSysexEvent {
            time: 1,
            port_index: 0,
            data: &bytes,
        })));
        drop(bytes);
        // Too many bytes for what is left of the pool.
        assert!(!buffer.try_push(OutputEvent::MidiSysex(MidiSysexEvent {
            time: 2,
            port_index: 0,
            data: &[0xf0, 0xf7],
        })));
        let midi = |time| {
            OutputEvent::Midi(MidiEvent {
                time,
                port_index: 0,
                data: [0x90, 60, 100],
            })
        };
        assert!(buffer.try_push(midi(3)) && buffer.try_push(midi(4)));
        assert!(!buffer.try_push(midi(5)));
        assert_eq!(buffer.dropped(), 2);
        let events: Vec<_> = buffer.iter().collect();
        assert!(matches!(
            events[0],
            OutputEvent::MidiSysex(MidiSysexEvent {
                time: 1,
                data: [0xf0, 0x7e, 0xf7],
                ..
            })
        ));
        assert_eq!(events.len(), 3);
        buffer.clear();
        assert!(buffer.is_empty() && buffer.dropped() == 0);
    }

    #[test]
    fn clearing_the_events_keeps_the_sysex_bytes_handed_out() {
        let sysex = |data| {
            OutputEvent::MidiSysex(MidiSysexEvent {
                time: 0,
                port_index: 0,
                data,
            })
        };
        let bytes_of = |buffer: &EventBuffer| match buffer.iter().next() {
            Some(OutputEvent::MidiSysex(event)) => event.data.as_ptr_range(),
            _ => panic!("one SysEx event"),
        };
        let mut buffer = EventBuffer::with_capacity(2, 6);
        assert!(buffer.try_push(sysex(&[0xf0, 1, 0xf7])));
        let first = bytes_of(&buffer);

        buffer.clear_events();
        assert!(buffer.is_empty());
        assert!(buffer.try_push(sysex(&[0xf0, 2, 0xf7])));
        assert_eq!(bytes_of(&buffer).start, first.end, "stored after the first");
        assert!(
            !buffer.try_push(sysex(&[0xf0, 0xf7])),
            "the pool is one call's"
        );

        buffer.clear();
        assert!(buffer.try_push(sysex(&[0xf0, 3, 0xf7])));
        assert_eq!(bytes_of(&buffer).start, first.start);
    }

    #[test]
    fn a_block_stays_sorted_by_time_and_stable_at_equal_times() {
        let mut queue = InputEventQueue::with_capacity(4);
        let capacity = queue.capacity();
        let mut block = queue.begin();
        for (time, id) in [(5, 1), (0, 2), (5, 3), (2, 4), (9, 5)] {
            block.push(param(time, id));
        }
        assert_eq!(block.dropped(), 1);
        let order: Vec<_> = block
            .events()
            .iter()
            .map(|event| match event {
                InputEvent::ParamValue(event) => (event.time, event.param_id),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(order, [(0, 2), (2, 4), (5, 1), (5, 3)]);
        // The next block starts empty, in the same storage.
        assert!(queue.begin().as_slice().is_empty());
        assert_eq!(queue.capacity(), capacity);
    }

    #[test]
    fn formatting_a_queue_prints_no_event_of_a_finished_block() {
        let mut queue = InputEventQueue::with_capacity(2);
        {
            let bytes = vec![0xf0, 0x7e, 0xf7];
            let mut block = queue.begin();
            assert!(block.push(InputEvent::MidiSysex(MidiSysexEvent {
                time: 0,
                port_index: 0,
                data: &bytes,
            })));
        }
        assert_eq!(
            format!("{queue:?}"),
            "InputEventQueue { capacity: 2, dropped: 0, .. }"
        );
    }
}
