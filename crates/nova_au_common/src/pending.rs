//! What the host hands the unit between renders, from any thread: parameter values
//! (`SetParameter`, `ScheduleParameters`), MIDI (`MusicDeviceMIDIEvent`, `SysEx`,
//! `MIDIEventList`) and notes (`StartNote`, `StopNote`). Held in storage reserved at
//! creation, behind a spin lock ([`SpinLock`](crate::spin::SpinLock)) every writer and the
//! render hold only to copy events in or out, until a render or a parameter flush takes them.
//!
//! A state restore holds the parameter values queued before it back: they must not reach the
//! plugin before the load finishes (the load would overwrite them), and once it has loaded
//! they are dropped, because the restored state replaces them. Values queued while it loads
//! survive it (the `au_state_recall` regression host checks this rule). Values a render or
//! flush had already taken when the restore began are on their way to the plugin outside
//! this queue, so the backends wait for that render or flush (their processor lock) before
//! loading.

/// Events queued between two renders: two blocks' worth, since hosts set values from
/// their own threads while a render is late.
pub const EVENTS: usize = 2 * nova_format_runtime::MAX_BLOCK_EVENTS;
/// SysEx bytes queued between two renders: room for one message of the longest size a
/// backend takes.
pub const SYSEX_BYTES: usize = nova_format_runtime::MAX_SYSEX_BYTES;

/// One thing a host handed the unit, held until a render or flush. Every `offset` is in
/// samples from the start of the next block (clamped to the block when delivered).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HostEvent {
    /// A parameter set to a value (`SetParameter`, or an immediate scheduled one).
    Param {
        /// The parameter's ID.
        id: u32,
        /// The new value, in the parameter's plain range.
        value: f32,
        /// Sample offset into the block.
        offset: u32,
    },
    /// A ramp from `ScheduleParameters`: points are made once the block's length is known.
    Ramp {
        /// The parameter's ID.
        id: u32,
        /// Sample offset into the block where the ramp starts; negative for one that began
        /// in an earlier block.
        start_offset: i32,
        /// The ramp's length in samples.
        duration: u32,
        /// The value at `start_offset`.
        start: f32,
        /// The value `duration` samples later.
        end: f32,
    },
    /// A short MIDI 1.0 message (`MusicDeviceMIDIEvent`, an AUv3 MIDI event, or a UMP
    /// MIDI 1.0 packet).
    Midi {
        /// The status byte and up to two data bytes.
        data: [u8; 3],
        /// Sample offset into the block.
        offset: u32,
    },
    /// A MIDI 2.0 Universal MIDI Packet, passed on as it came.
    Midi2 {
        /// The packet's words; a shorter packet leaves the rest 0.
        words: [u32; 4],
        /// Sample offset into the block.
        offset: u32,
    },
    /// `len` bytes at `start` of the SysEx pool, framed with F0 and F7.
    Sysex {
        /// Byte index of the message in the pool.
        start: u32,
        /// The message's length in bytes, framing included.
        len: u32,
        /// Sample offset into the block.
        offset: u32,
    },
    /// `MusicDeviceStartNote`: a note with an ID the host stops it by.
    StartNote {
        /// The note's ID; its low 7 bits are the key.
        note_id: i32,
        /// MIDI channel, 0 to 15.
        channel: i16,
        /// The note number, fractional for a tuned note.
        pitch: f32,
        /// Velocity, 0 to 127.
        velocity: f32,
        /// Sample offset into the block.
        offset: u32,
    },
    /// `MusicDeviceStopNote`: ends the note `note_id` started.
    StopNote {
        /// The ID `StartNote` returned.
        note_id: i32,
        /// MIDI channel, 0 to 15.
        channel: i16,
        /// Sample offset into the block.
        offset: u32,
    },
}

impl HostEvent {
    /// Whether it is a parameter value or ramp, which a state restore holds back.
    pub fn is_param(&self) -> bool {
        matches!(self, Self::Param { .. } | Self::Ramp { .. })
    }
}

/// The queue of host events between renders, with its SysEx pool. Reserves its storage at
/// creation and never grows it: what doesn't fit is dropped and counted.
pub struct Pending {
    events: Vec<HostEvent>,
    sysex: Vec<u8>,
    /// While a state restore runs: how many of the queued events it found.
    recall: Option<usize>,
    /// A UMP SysEx7 message being assembled.
    sysex7: Vec<u8>,
    /// The message being assembled outgrew the buffer: it is dropped whole at its end.
    sysex7_overflowed: bool,
    dropped: u32,
}

impl std::fmt::Debug for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pending")
            .field("events", &self.events.len())
            .field("sysex_bytes", &self.sysex.len())
            .field("recall", &self.recall)
            .field("sysex7_bytes", &self.sysex7.len())
            .field("sysex7_overflowed", &self.sysex7_overflowed)
            .field("dropped", &self.dropped)
            .finish()
    }
}

/// Where a render or flush copies the events it takes.
#[derive(Debug)]
pub struct Taken {
    /// The events taken, in the order the host sent them.
    pub events: Vec<HostEvent>,
    /// The SysEx pool their [`HostEvent::Sysex`] events index.
    pub sysex: Vec<u8>,
}

impl Default for Taken {
    fn default() -> Self {
        Self::new()
    }
}

impl Taken {
    /// Room for everything a [`Pending`] can hold, so taking never allocates.
    pub fn new() -> Self {
        Self {
            events: Vec::with_capacity(EVENTS),
            sysex: Vec::with_capacity(SYSEX_BYTES),
        }
    }

    /// Empties both, keeping their capacity. `[realtime-safe]`
    pub fn clear(&mut self) {
        self.events.clear();
        self.sysex.clear();
    }

    /// The pool bytes of a [`HostEvent::Sysex`]; empty when the range is out of bounds.
    pub fn sysex_bytes(&self, start: u32, len: u32) -> &[u8] {
        self.sysex
            .get(start as usize..start as usize + len as usize)
            .unwrap_or_default()
    }
}

impl Default for Pending {
    fn default() -> Self {
        Self::new()
    }
}

impl Pending {
    /// An empty queue with room for [`EVENTS`] events and [`SYSEX_BYTES`] of SysEx.
    /// Allocates; make it off the render thread.
    pub fn new() -> Self {
        Self {
            events: Vec::with_capacity(EVENTS),
            sysex: Vec::with_capacity(SYSEX_BYTES),
            recall: None,
            sysex7: Vec::with_capacity(SYSEX_BYTES),
            sysex7_overflowed: false,
            dropped: 0,
        }
    }

    /// Queues `event`; false (and counted as dropped) when the queue is full.
    /// `[realtime-safe]`
    pub fn push(&mut self, event: HostEvent) -> bool {
        if self.events.len() == self.events.capacity() {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        self.events.push(event);
        true
    }

    /// Queues a SysEx message (with its F0/F7 framing); false when it is empty, or (counted
    /// as dropped) when the pool or the queue is full. `[realtime-safe]`
    pub fn push_sysex(&mut self, bytes: &[u8], offset: u32) -> bool {
        if bytes.is_empty() {
            return false;
        }
        if self.sysex.capacity() - self.sysex.len() < bytes.len()
            || self.events.len() == self.events.capacity()
        {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        let start = self.sysex.len() as u32;
        self.sysex.extend_from_slice(bytes);
        self.push(HostEvent::Sysex {
            start,
            len: bytes.len() as u32,
            offset,
        })
    }

    /// Feeds one UMP SysEx7 packet (two words); queues the message once its last packet
    /// arrives, framed with F0 and F7. A message longer than the buffer is dropped whole
    /// and counted, never queued cut short: a truncated dump is well-framed and wrong.
    /// `[realtime-safe]`
    pub fn push_sysex7(&mut self, w0: u32, w1: u32, offset: u32) {
        let status = (w0 >> 20) & 0xf;
        let count = ((w0 >> 16) & 0xf).min(6) as usize;
        let bytes = [
            (w0 >> 8) as u8,
            w0 as u8,
            (w1 >> 24) as u8,
            (w1 >> 16) as u8,
            (w1 >> 8) as u8,
            w1 as u8,
        ];
        let (starts, ends) = (status == 0 || status == 1, status == 0 || status == 3);
        if starts {
            self.sysex7.clear();
            self.sysex7.push(0xf0);
            self.sysex7_overflowed = false;
        }
        if self.sysex7.is_empty() {
            // A continuation without a start.
            return;
        }
        // Room for these bytes and the closing F7.
        if self.sysex7.capacity() - self.sysex7.len() > count {
            self.sysex7.extend_from_slice(&bytes[..count]);
        } else {
            self.sysex7_overflowed = true;
        }
        if !ends {
            return;
        }
        if std::mem::take(&mut self.sysex7_overflowed) {
            self.dropped = self.dropped.saturating_add(1);
        } else {
            self.sysex7.push(0xf7);
            let message = std::mem::take(&mut self.sysex7);
            self.push_sysex(&message, offset);
            self.sysex7 = message;
        }
        self.sysex7.clear();
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Moves everything `other` holds to the end of this queue, counting what doesn't fit
    /// as dropped. `[realtime-safe]`
    pub fn append(&mut self, other: &mut Pending) {
        for event in &other.events {
            match *event {
                HostEvent::Sysex { start, len, offset } => {
                    let bytes = other
                        .sysex
                        .get(start as usize..start as usize + len as usize)
                        .unwrap_or_default();
                    self.push_sysex(bytes, offset);
                }
                event => {
                    self.push(event);
                }
            }
        }
        other.events.clear();
        other.sysex.clear();
        self.dropped = self.dropped.saturating_add(other.take_dropped());
    }

    /// Moves what a render delivers into `taken`: everything, or with a restore running,
    /// everything but the parameter values. `[realtime-safe]`
    pub fn take_for_render(&mut self, taken: &mut Taken) {
        taken.clear();
        match self.recall {
            None => {
                taken.events.extend_from_slice(&self.events);
                self.events.clear();
            }
            Some(boundary) => {
                let held_before = self.events[..boundary.min(self.events.len())]
                    .iter()
                    .filter(|event| event.is_param())
                    .count();
                for event in self.events.iter().filter(|event| !event.is_param()) {
                    taken.events.push(*event);
                }
                self.events.retain(HostEvent::is_param);
                self.recall = Some(held_before);
            }
        }
        taken.sysex.extend_from_slice(&self.sysex);
        self.sysex.clear();
    }

    /// Moves the parameter values a flush delivers into `taken` (none while a restore
    /// runs); the rest wait for a render. `[realtime-safe]`
    pub fn take_params(&mut self, taken: &mut Taken) {
        taken.clear();
        if self.recall.is_some() {
            return;
        }
        taken
            .events
            .extend(self.events.iter().filter(|event| event.is_param()));
        self.events.retain(|event| !event.is_param());
    }

    /// Whether a parameter value or ramp is queued.
    pub fn has_params(&self) -> bool {
        self.events.iter().any(HostEvent::is_param)
    }

    /// A restore begins; `false` when one is already running (a nested restore can't
    /// own the outer one's queue).
    pub fn begin_recall(&mut self) -> bool {
        if self.recall.is_some() {
            return false;
        }
        self.recall = Some(self.events.len());
        true
    }

    /// Whether a state restore is running.
    pub fn is_recalling(&self) -> bool {
        self.recall.is_some()
    }

    /// A restore ended: when it loaded, the values queued before it are gone.
    pub fn end_recall(&mut self, loaded: bool) {
        if let Some(boundary) = self.recall.take()
            && loaded
        {
            let boundary = boundary.min(self.events.len());
            let mut index = 0;
            self.events.retain(|event| {
                let keep = index >= boundary || !event.is_param();
                index += 1;
                keep
            });
        }
    }

    /// `AudioUnitReset`: MIDI and notes in flight are dropped, parameter values kept.
    pub fn drop_midi(&mut self) {
        self.events.retain(HostEvent::is_param);
        self.sysex.clear();
        self.sysex7.clear();
        self.sysex7_overflowed = false;
    }

    /// Events dropped for want of room since the last call. `[realtime-safe]`
    pub fn take_dropped(&mut self) -> u32 {
        std::mem::take(&mut self.dropped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn param(id: u32) -> HostEvent {
        HostEvent::Param {
            id,
            value: 1.0,
            offset: 0,
        }
    }

    fn midi() -> HostEvent {
        HostEvent::Midi {
            data: [0x90, 60, 100],
            offset: 0,
        }
    }

    #[test]
    fn a_restore_holds_values_back_and_drops_those_queued_before_it() {
        let mut pending = Pending::new();
        let mut taken = Taken::new();
        pending.push(param(1));
        pending.push(midi());
        assert!(pending.begin_recall());
        assert!(!pending.begin_recall(), "nested");
        pending.push(param(2));
        pending.take_for_render(&mut taken);
        assert_eq!(taken.events, [midi()], "MIDI keeps its timeline");
        pending.take_params(&mut taken);
        assert!(taken.events.is_empty(), "no values during the restore");
        pending.end_recall(true);
        pending.take_for_render(&mut taken);
        assert_eq!(taken.events, [param(2)]);
    }

    #[test]
    fn a_failed_restore_keeps_every_queued_value() {
        let mut pending = Pending::new();
        let mut taken = Taken::new();
        pending.push(param(1));
        assert!(pending.begin_recall());
        pending.end_recall(false);
        pending.take_params(&mut taken);
        assert_eq!(taken.events, [param(1)]);
    }

    #[test]
    fn sysex7_packets_are_assembled_and_framed() {
        let mut pending = Pending::new();
        let mut taken = Taken::new();
        // Start with 6 bytes, end with 2: 1 2 3 4 5 6 7 8.
        pending.push_sysex7(0x3016_0102, 0x0304_0506, 3);
        pending.push_sysex7(0x3032_0708, 0, 3);
        pending.take_for_render(&mut taken);
        let [HostEvent::Sysex { start, len, offset }] = taken.events[..] else {
            panic!("{:?}", taken.events);
        };
        assert_eq!(offset, 3);
        assert_eq!(
            taken.sysex_bytes(start, len),
            [0xf0, 1, 2, 3, 4, 5, 6, 7, 8, 0xf7]
        );
    }

    /// One SysEx7 packet of six data bytes: `status` 1 starts, 2 continues, 3 ends.
    fn sysex7_packet(pending: &mut Pending, status: u32) {
        pending.push_sysex7(0x3006_0102 | (status << 20), 0x0304_0506, 0);
    }

    #[test]
    fn a_sysex7_message_longer_than_the_buffer_is_dropped_whole() {
        let mut pending = Pending::new();
        let mut taken = Taken::new();
        sysex7_packet(&mut pending, 1);
        for _ in 0..SYSEX_BYTES / 6 + 1 {
            sysex7_packet(&mut pending, 2);
        }
        // A short last packet would fit what is left of the buffer: the message is
        // still not delivered.
        pending.push_sysex7(0x3031_0700, 0, 0);
        pending.take_for_render(&mut taken);
        assert!(taken.events.is_empty(), "{:?}", taken.events);
        assert_eq!(pending.take_dropped(), 1);

        // The next message is whole again.
        pending.push_sysex7(0x3002_0102, 0, 0);
        pending.take_for_render(&mut taken);
        let [HostEvent::Sysex { start, len, .. }] = taken.events[..] else {
            panic!("{:?}", taken.events);
        };
        assert_eq!(taken.sysex_bytes(start, len), [0xf0, 1, 2, 0xf7]);
    }

    #[test]
    fn the_longest_sysex_message_fits() {
        let mut pending = Pending::new();
        let mut taken = Taken::new();
        let message = vec![0x11; SYSEX_BYTES];
        assert!(pending.push_sysex(&message, 0));
        pending.take_for_render(&mut taken);
        assert_eq!(taken.sysex.len(), SYSEX_BYTES);
    }

    #[test]
    fn an_appended_queue_keeps_its_order_and_its_sysex_bytes() {
        let mut shared = Pending::new();
        let mut own = Pending::new();
        let mut taken = Taken::new();
        assert!(shared.push_sysex(&[0xf0, 9, 0xf7], 0));
        own.push(midi());
        assert!(own.push_sysex(&[0xf0, 1, 2, 0xf7], 5));
        own.push(param(3));
        shared.append(&mut own);
        assert!(own.is_empty());
        shared.take_for_render(&mut taken);
        let [
            HostEvent::Sysex { .. },
            first,
            HostEvent::Sysex { start, len, offset },
            last,
        ] = taken.events[..]
        else {
            panic!("{:?}", taken.events);
        };
        assert_eq!((first, last), (midi(), param(3)));
        assert_eq!(offset, 5);
        assert_eq!(taken.sysex_bytes(start, len), [0xf0, 1, 2, 0xf7]);
    }

    #[test]
    fn a_full_queue_counts_what_it_drops() {
        let mut pending = Pending::new();
        for _ in 0..EVENTS {
            assert!(pending.push(midi()));
        }
        assert!(!pending.push(midi()));
        assert_eq!(pending.take_dropped(), 1);
    }
}
