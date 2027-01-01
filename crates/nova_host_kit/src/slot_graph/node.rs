//! A slot's node in the outer graph: its processor, with the parameter changes meant for
//! its plugin merged into its events, and the parameter events its plugin sends kept in.

use std::sync::Arc;

use nova_graph::{
    Event, EventBuffer, EventKind, GraphProcessor, Node, NodeLayout, NoteTarget, ProcessContext,
};
use nova_sync::SpscRing;

use super::SlotId;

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

/// One slot's parameter changes. Lanes are made with the graph, so a slot added while it
/// runs allocates none on the audio thread.
#[derive(Clone)]
pub(super) struct Lane(Arc<SpscRing<LaneEntry>>);

impl Lane {
    pub(super) fn new() -> Self {
        Self(Arc::new(SpscRing::new(LANE_CAPACITY)))
    }

    pub(super) fn push(&self, entry: LaneEntry) -> bool {
        self.0.push(entry)
    }

    /// Drops what is queued (no audio thread running).
    pub(super) fn clear(&self) {
        while self.0.pop().is_some() {}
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
        }
    }

    /// The block's events with this slot's parameter changes among them, in time order.
    fn merge(&mut self, events: &EventBuffer, frames: usize) {
        self.changes.clear();
        while let Some(entry) = self.lane.0.pop() {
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
        let last = frames.saturating_sub(1) as u32;
        let mut changes = self.changes.iter().peekable();
        for event in events.iter() {
            while let Some(change) = changes.next_if(|change| change.time.min(last) <= event.time) {
                self.events_in.push(param_value(change, last));
            }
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
