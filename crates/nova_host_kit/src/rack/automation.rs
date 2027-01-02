//! The macros' own automation: when a hosted plugin's editor moves a parameter a macro
//! drives, the macro follows, and the host hears the gesture and the values as the rack's
//! own parameter events, so it records automation on the macro (begin, changes, end).
//!
//! The main thread queues the edits; the audio thread (a block, or a parameter flush the
//! main thread asked for) sends them out in order at the start of the block.

use nova_plugin_api::{OutputEvent, OutputEvents, ParamGestureEvent, ParamValueEvent};
use nova_sync::SpscRing;

/// One edit of a macro, as the host hears it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum MacroEdit {
    /// The user took hold of the control it follows.
    Begin,
    /// Its new value, 0..1.
    Value(f64),
    /// The user let go.
    End,
}

/// Edits waiting for the audio thread: far more than a hosted editor sends between two
/// blocks.
const CAPACITY: usize = 1024;

/// The queue from the main thread to the audio thread.
pub(crate) struct MacroAutomation {
    queue: SpscRing<(usize, MacroEdit)>,
}

impl MacroAutomation {
    pub(crate) fn new() -> Self {
        Self {
            queue: SpscRing::new(CAPACITY),
        }
    }

    /// `[main-thread]` Queues macro `index`'s edit; false when the queue is full.
    pub(crate) fn push(&self, index: usize, edit: MacroEdit) -> bool {
        self.queue.push_waiting((index, edit))
    }

    /// Whether edits wait for the audio thread.
    #[cfg(test)]
    pub(crate) fn is_pending(&self) -> bool {
        !self.queue.is_empty()
    }
}

/// The audio thread's side: sends the queued edits out, keeping one the host's list
/// refused for the next call, so a gesture is never left open.
#[derive(Default)]
pub(crate) struct AutomationSender {
    carried: Option<(usize, MacroEdit)>,
}

impl AutomationSender {
    /// `[audio-thread]` Sends every queued edit as macro `ids[index]`'s events at the
    /// block's start.
    pub(crate) fn send(
        &mut self,
        automation: &MacroAutomation,
        ids: &[u32],
        output: &mut OutputEvents<'_>,
    ) {
        while let Some((index, edit)) = self.carried.take().or_else(|| automation.queue.pop()) {
            let Some(&param_id) = ids.get(index) else {
                continue;
            };
            if !output.try_push(event(param_id, edit)) {
                self.carried = Some((index, edit));
                return;
            }
        }
    }
}

fn event(param_id: u32, edit: MacroEdit) -> OutputEvent<'static> {
    let gesture = ParamGestureEvent { time: 0, param_id };
    match edit {
        MacroEdit::Begin => OutputEvent::ParamGestureBegin(gesture),
        MacroEdit::End => OutputEvent::ParamGestureEnd(gesture),
        MacroEdit::Value(value) => OutputEvent::ParamValue(ParamValueEvent {
            time: 0,
            param_id,
            value,
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
        }),
    }
}

#[cfg(test)]
mod tests {
    use nova_plugin_api::{EventBuffer, OutputEvents};

    use super::*;

    fn sent(buffer: &EventBuffer) -> Vec<(u32, MacroEdit)> {
        buffer
            .iter()
            .filter_map(|event| match event {
                OutputEvent::ParamGestureBegin(g) => Some((g.param_id, MacroEdit::Begin)),
                OutputEvent::ParamGestureEnd(g) => Some((g.param_id, MacroEdit::End)),
                OutputEvent::ParamValue(v) => Some((v.param_id, MacroEdit::Value(v.value))),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn edits_go_out_in_order_as_the_macros_parameters() {
        let automation = MacroAutomation::new();
        for edit in [MacroEdit::Begin, MacroEdit::Value(0.25), MacroEdit::End] {
            assert!(automation.push(1, edit));
        }
        // An index past the macros is dropped.
        assert!(automation.push(9, MacroEdit::Begin));
        let mut buffer = EventBuffer::with_capacity(8, 0);
        let mut sender = AutomationSender::default();
        nova_alloc_check::assert_no_alloc(|| {
            sender.send(
                &automation,
                &[10, 11],
                &mut OutputEvents::from_buffer(&mut buffer),
            );
        });
        assert_eq!(
            sent(&buffer),
            [
                (11, MacroEdit::Begin),
                (11, MacroEdit::Value(0.25)),
                (11, MacroEdit::End)
            ]
        );
        assert!(!automation.is_pending());
    }

    #[test]
    fn an_edit_the_host_had_no_room_for_goes_out_next_time() {
        let automation = MacroAutomation::new();
        automation.push(0, MacroEdit::Begin);
        automation.push(0, MacroEdit::End);
        let mut sender = AutomationSender::default();
        let mut full = EventBuffer::with_capacity(1, 0);
        sender.send(
            &automation,
            &[10],
            &mut OutputEvents::from_buffer(&mut full),
        );
        assert_eq!(sent(&full), [(10, MacroEdit::Begin)]);
        let mut next = EventBuffer::with_capacity(4, 0);
        sender.send(
            &automation,
            &[10],
            &mut OutputEvents::from_buffer(&mut next),
        );
        assert_eq!(sent(&next), [(10, MacroEdit::End)]);
    }
}
