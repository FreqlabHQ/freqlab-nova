//! A slot's node in the outer graph: its processor, with the parameter changes meant for
//! its plugin merged into its events, and the parameter events its plugin sends kept in.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use nova_graph::{
    Event, EventBuffer, EventKind, GraphProcessor, Node, NodeLayout, NoteTarget, ProcessContext,
};
use nova_sync::SpscRing;

use super::SlotId;
use super::held::Held;

/// Parameter changes one block can carry to one slot; more are dropped.
const LANE_CAPACITY: usize = 256;

/// A parameter change for one slot's plugin, from the processor to the slot's node (both
/// on the audio thread).
#[derive(Debug, Clone, Copy)]
pub(super) struct LaneEntry {
    /// The slot it is for: a lane outlives its slot, and a change sent as the slot left
    /// must not reach the next one.
    pub(super) slot: u32,
    pub(super) time: u32,
    pub(super) param_id: u32,
    pub(super) value: f64,
}

/// One slot's parameter changes, and the main thread's request to release the notes its
/// plugin holds. Lanes are made with the graph, so a slot added while it runs allocates
/// none on the audio thread.
#[derive(Clone)]
pub(super) struct Lane {
    changes: Arc<SpscRing<LaneEntry>>,
    /// The slot (its ID plus one) whose held notes are to be released at its next block;
    /// 0 for none. Tagged like the changes, for a lane outlives its slot.
    release: Arc<AtomicU32>,
}

impl Lane {
    pub(super) fn new() -> Self {
        Self {
            changes: Arc::new(SpscRing::new(LANE_CAPACITY)),
            release: Arc::new(AtomicU32::new(0)),
        }
    }

    pub(super) fn push(&self, entry: LaneEntry) -> bool {
        self.changes.push(entry)
    }

    /// Has slot `slot` release the notes its plugin holds at its next block (from any
    /// thread).
    pub(super) fn release_notes(&self, slot: SlotId) {
        self.release
            .store(slot.0.wrapping_add(1), Ordering::Release);
    }

    /// Drops what is queued (no audio thread running).
    pub(super) fn clear(&self) {
        while self.changes.pop().is_some() {}
        self.release.store(0, Ordering::Release);
    }
}

pub(super) struct SlotNode {
    inner: GraphProcessor,
    slot: u32,
    lane: Lane,
    /// This block's changes, sorted by time.
    changes: Vec<LaneEntry>,
    events_in: EventBuffer,
    events_out: EventBuffer,
    /// The notes the plugin holds (boxed: the node is moved while the graph is built).
    held: Box<Held>,
}

impl SlotNode {
    pub(super) fn new(
        inner: GraphProcessor,
        slot: SlotId,
        lane: Lane,
        (events, sysex): (usize, usize),
    ) -> Self {
        Self {
            inner,
            slot: slot.0,
            lane,
            changes: Vec::with_capacity(LANE_CAPACITY),
            events_in: EventBuffer::with_capacity(events + LANE_CAPACITY, sysex),
            events_out: EventBuffer::with_capacity(events, sysex),
            held: Box::new(Held::new()),
        }
    }

    /// The block's events with this slot's parameter changes among them, in time order.
    fn merge(&mut self, events: &EventBuffer, frames: usize) {
        self.changes.clear();
        while let Some(entry) = self.lane.changes.pop() {
            if entry.slot == self.slot && self.changes.len() < self.changes.capacity() {
                // In time order as they come (a stable sort would allocate); changes at
                // one time keep the order they were sent in.
                let at = self
                    .changes
                    .partition_point(|queued| queued.time <= entry.time);
                self.changes.insert(at, entry);
            }
        }
        self.events_in.clear();
        // The notes held are released first, when the main thread asked.
        let asked = self.lane.release.load(Ordering::Acquire);
        if asked == self.slot.wrapping_add(1)
            && self
                .lane
                .release
                .compare_exchange(asked, 0, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            self.held.release_all(&mut self.events_in);
        }
        let last = frames.saturating_sub(1) as u32;
        let mut changes = self.changes.iter().peekable();
        for event in events.iter() {
            while let Some(change) = changes.next_if(|change| change.time.min(last) <= event.time) {
                self.events_in.push(param_value(change, last));
            }
            self.held.follow(event);
            self.events_in.push_from(events, event, event.time);
        }
        for change in changes {
            self.events_in.push(param_value(change, last));
        }
    }
}

fn param_value(change: &LaneEntry, last: u32) -> Event {
    Event {
        time: change.time.min(last),
        kind: EventKind::ParamValue {
            param_id: change.param_id,
            note: NoteTarget::ALL,
            value: change.value,
        },
    }
}

/// A plugin's parameter events (its editor moving its own parameters) are about that
/// plugin: the slot reports them, and the next slot mustn't take them as its own.
fn stays_in_slot(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::ParamValue { .. } | EventKind::ParamMod { .. } | EventKind::ParamGesture { .. }
    )
}

impl Node for SlotNode {
    fn layout(&self) -> NodeLayout {
        self.inner.layout()
    }

    fn latency(&self) -> u32 {
        self.inner.latency()
    }

    fn name(&self) -> &str {
        "slot"
    }

    fn prepare(&mut self, sample_rate: f64, max_block: usize) {
        self.inner.prepare(sample_rate, max_block);
    }

    fn reset(&mut self) {
        self.inner.reset();
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        let parts = context.parts();
        self.merge(parts.events_in, parts.frames);
        self.events_out.clear();
        let mut inner = ProcessContext::new(
            parts.frames,
            parts.inputs,
            parts.outputs,
            &self.events_in,
            &mut self.events_out,
            parts.transport,
        );
        self.inner.process(&mut inner);
        for event in self.events_out.iter() {
            if !stays_in_slot(&event.kind) {
                parts
                    .events_out
                    .push_from(&self.events_out, event, event.time);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use nova_graph::{Connection, Graph, GraphConfig, NodeId};

    use super::*;

    /// Keeps every event it is given.
    struct Recorder(Arc<Mutex<Vec<EventKind>>>);

    impl Node for Recorder {
        fn layout(&self) -> NodeLayout {
            NodeLayout {
                audio_inputs: 0,
                audio_outputs: 0,
                event_input: true,
                event_output: false,
            }
        }

        fn process(&mut self, context: &mut ProcessContext<'_>) {
            let mut heard = self.0.lock().unwrap();
            heard.extend(context.events_in().iter().map(|event| event.kind));
        }
    }

    #[test]
    fn notes_a_slot_holds_are_released_when_asked_and_only_for_that_slot() {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let (mut graph, processor) = Graph::new(GraphConfig::new(48_000.0, 64));
        let recorder = graph.add_node(Recorder(heard.clone()));
        graph
            .connect(Connection::events(NodeId::INPUT, recorder))
            .unwrap();
        graph.commit();
        let lane = Lane::new();
        let mut node = SlotNode::new(processor, SlotId(3), lane.clone(), (64, 0));
        let mut block = |events: &EventBuffer| {
            let (inputs, mut outputs) = (Vec::new(), Vec::new());
            let mut out = EventBuffer::default();
            let mut context =
                ProcessContext::new(64, &inputs, &mut outputs, events, &mut out, None);
            node.process(&mut context);
        };
        let mut notes = EventBuffer::with_capacity(8, 0);
        notes.push(Event {
            time: 0,
            kind: EventKind::NoteOn {
                note: NoteTarget::key(60),
                velocity: 1.0,
            },
        });
        block(&notes);
        // Another slot's request, as a lane outlives its slot: nothing.
        lane.release_notes(SlotId(4));
        block(&EventBuffer::default());
        lane.release_notes(SlotId(3));
        block(&EventBuffer::default());
        block(&EventBuffer::default());
        let heard = heard.lock().unwrap();
        let offs: Vec<_> = heard
            .iter()
            .filter(|kind| matches!(kind, EventKind::NoteOff { .. }))
            .collect();
        assert_eq!(
            offs,
            [&EventKind::NoteOff {
                note: NoteTarget {
                    note_id: -1,
                    ..NoteTarget::key(60)
                },
                velocity: 0.0
            }],
            "released once, for this slot"
        );
    }
}
