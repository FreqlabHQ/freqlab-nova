//! The notes a chain's plugin holds, released when it stops playing for good or for now:
//! swapped out, reloaded or unloaded (heard out with its input cut), or bypassed. Its
//! releases then ring as its tail does (see `tails`), rather than its notes sounding until
//! the tail is cut short, or stopping at once.
//!
//! A [`NoteGate`] sits in front of the plugin (and its dialect adapter) on the chain's
//! event path. It is never bypassed, so a bypassed chain's plugin still hears the releases
//! while the graph fades it out. Closed, it lets no new note start (a released chain, or a
//! bypassed plugin heard out); other events pass.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use nova_graph::{Event, EventKind, Node, NodeLayout, ProcessContext};

use crate::held::Held;

/// The main thread's hold on a chain's [`NoteGate`].
#[derive(Debug, Clone, Default)]
pub(super) struct NoteGateHandle(Arc<Shared>);

#[derive(Debug, Default)]
struct Shared {
    /// Counts the releases asked for; the gate releases once for each change it sees.
    releases: AtomicU32,
    closed: AtomicBool,
}

impl NoteGateHandle {
    /// Releases the notes held, at the gate's next block.
    pub(super) fn release(&self) {
        self.0.releases.fetch_add(1, Ordering::AcqRel);
    }

    /// Releases the notes held and lets no new one start until [`open`](Self::open).
    pub(super) fn close(&self) {
        self.0.closed.store(true, Ordering::Release);
        self.release();
    }

    /// Lets notes through again.
    pub(super) fn open(&self) {
        self.0.closed.store(false, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::Acquire)
    }
}

/// Passes a chain's events on to its plugin, tracking the notes they hold (see the
/// module). Real-time safe: nothing allocates.
pub(super) struct NoteGate {
    shared: Arc<Shared>,
    /// The releases done so far.
    released: u32,
    /// Boxed: the node is moved while the graph is built.
    held: Box<Held>,
}

impl NoteGate {
    /// An open gate, and its handle.
    pub(super) fn new() -> (Self, NoteGateHandle) {
        let handle = NoteGateHandle::default();
        let gate = Self {
            released: 0,
            shared: handle.0.clone(),
            held: Box::new(Held::new()),
        };
        (gate, handle)
    }
}

/// Whether `event` starts a note: a note-on, or a MIDI note-on with a velocity.
fn starts_note(event: &Event) -> bool {
    match event.kind {
        EventKind::NoteOn { .. } => true,
        EventKind::Midi { data, .. } => data[0] & 0xf0 == 0x90 && data[2] > 0,
        _ => false,
    }
}

impl Node for NoteGate {
    fn layout(&self) -> NodeLayout {
        NodeLayout {
            audio_inputs: 0,
            audio_outputs: 0,
            event_input: true,
            event_output: true,
        }
    }

    fn name(&self) -> &str {
        "note gate"
    }

    fn process(&mut self, context: &mut ProcessContext<'_>) {
        let parts = context.parts();
        let asked = self.shared.releases.load(Ordering::Acquire);
        if asked != self.released {
            self.released = asked;
            self.held.release_all(parts.events_out);
        }
        let closed = self.shared.closed.load(Ordering::Acquire);
        for event in parts.events_in.iter() {
            if closed && starts_note(event) {
                continue;
            }
            self.held.follow(event);
            parts
                .events_out
                .push_from(parts.events_in, event, event.time);
        }
    }
}

#[cfg(test)]
mod tests {
    use nova_graph::{EventBuffer, NoteTarget};

    use super::*;

    fn note_on(key: i16) -> Event {
        Event {
            time: 0,
            kind: EventKind::NoteOn {
                note: NoteTarget::key(key),
                velocity: 0.8,
            },
        }
    }

    /// One block through `gate`; what came out.
    fn block(gate: &mut NoteGate, events: &[Event]) -> Vec<EventKind> {
        let mut input = EventBuffer::with_capacity(16, 0);
        for event in events {
            input.push(*event);
        }
        let mut output = EventBuffer::with_capacity(64, 0);
        let (inputs, mut outputs): (Vec<Vec<f32>>, Vec<Vec<f32>>) = (Vec::new(), Vec::new());
        let mut context = ProcessContext::new(64, &inputs, &mut outputs, &input, &mut output, None);
        gate.process(&mut context);
        output.iter().map(|event| event.kind).collect()
    }

    fn is_off(kind: &EventKind, key: i16) -> bool {
        matches!(kind, EventKind::NoteOff { note, .. } if note.key == key)
    }

    #[test]
    fn closing_releases_the_notes_held_and_starts_no_new_one_until_opened() {
        let (mut gate, handle) = NoteGate::new();
        let param = Event {
            time: 0,
            kind: EventKind::ParamValue {
                param_id: 3,
                note: NoteTarget::ALL,
                value: 0.5,
            },
        };
        assert_eq!(block(&mut gate, &[note_on(60), note_on(64)]).len(), 2);
        handle.close();
        assert!(handle.is_closed());
        let out = block(&mut gate, &[note_on(67), param]);
        assert_eq!(out.len(), 3, "{out:?}");
        assert!(is_off(&out[0], 60) || is_off(&out[1], 60), "{out:?}");
        assert!(is_off(&out[0], 64) || is_off(&out[1], 64), "{out:?}");
        assert!(matches!(out[2], EventKind::ParamValue { .. }), "{out:?}");
        assert!(block(&mut gate, &[]).is_empty(), "released once");
        handle.open();
        assert_eq!(block(&mut gate, &[note_on(67)]).len(), 1);
        // A release alone leaves the gate open.
        handle.release();
        let out = block(&mut gate, &[note_on(72)]);
        assert!(is_off(&out[0], 67), "{out:?}");
        assert!(matches!(out[1], EventKind::NoteOn { .. }), "{out:?}");
    }

    #[test]
    fn a_closed_gate_drops_midi_note_ons_but_not_their_offs() {
        let (mut gate, handle) = NoteGate::new();
        handle.close();
        let midi = |data: [u8; 3]| Event {
            time: 0,
            kind: EventKind::Midi { port: 0, data },
        };
        let out = block(
            &mut gate,
            &[
                midi([0x90, 60, 100]),
                midi([0x80, 60, 0]),
                midi([0x90, 61, 0]),
            ],
        );
        assert_eq!(
            out,
            [
                EventKind::Midi {
                    port: 0,
                    data: [0x80, 60, 0]
                },
                EventKind::Midi {
                    port: 0,
                    data: [0x90, 61, 0]
                }
            ]
        );
    }
}
