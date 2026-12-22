//! Parameter gestures from the editor, queued for the next process or flush call.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[cfg(any(feature = "editor", feature = "native-editor"))]
use nova_plugin_api::ParamValueEvent;
use nova_plugin_api::{HostParams, OutputEvent, OutputEvents, ParamGestureEvent};
use try_lock::TryLock;

/// Parameter events from the editor, waiting for the next process or flush call. CLAP
/// output event queues only exist during those calls.
///
/// Writers (the UI thread) retry until they get the lock; the audio thread tries once and
/// leaves the events for the next call when the queue is busy, so it never waits.
///
/// A value replaces one still waiting for the same parameter in the same gesture, so a
/// host that calls neither `process` nor `flush` for a while (a deactivated plugin) makes
/// the queue hold one value per parameter being dragged, not one per pointer move.
pub(crate) struct GestureQueue {
    pending: TryLock<VecDeque<OutputEvent<'static>>>,
    /// Whether `pending` holds events; only changed with the lock held. The audio thread
    /// reads it first, so a call with nothing queued (nearly every call) takes no lock.
    queued: AtomicBool,
    /// Gesture ends the audio thread still owes the host, one flag per parameter (by
    /// index, with its host ID), and how many are set. They live here, not in the
    /// processor, so an end the host refused is still sent after a deactivation and from
    /// a parameter flush.
    owed_ends: Box<[(u32, AtomicBool)]>,
    owed: AtomicUsize,
    pub(crate) host_params: Arc<dyn HostParams>,
}

impl GestureQueue {
    pub(super) fn new(host_params: Arc<dyn HostParams>, param_ids: &[u32]) -> Self {
        Self {
            pending: TryLock::new(VecDeque::with_capacity(256)),
            queued: AtomicBool::new(false),
            owed_ends: param_ids
                .iter()
                .map(|&id| (id, AtomicBool::new(false)))
                .collect(),
            owed: AtomicUsize::new(0),
            host_params,
        }
    }

    /// `[audio-thread]` The host took a gesture's start for parameter `index` but refused
    /// its end: the end is owed, and goes out first at the next process or flush call.
    pub(crate) fn owe_end(&self, index: usize) {
        if let Some((_, owed)) = self.owed_ends.get(index)
            && !owed.swap(true, Ordering::AcqRel)
        {
            self.owed.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// `[audio-thread]` Sends the owed gesture ends; those the host refuses again stay
    /// owed.
    fn send_owed_ends(&self, events: &mut OutputEvents<'_>) {
        // Nearly every call: nothing owed, one load.
        if self.owed.load(Ordering::Acquire) == 0 {
            return;
        }
        for (param_id, owed) in self.owed_ends.iter() {
            if owed.load(Ordering::Acquire)
                && events.try_push(OutputEvent::ParamGestureEnd(ParamGestureEvent {
                    time: 0,
                    param_id: *param_id,
                }))
            {
                owed.store(false, Ordering::Release);
                self.owed.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }

    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fn begin(&self, param_id: u32) {
        self.push(OutputEvent::ParamGestureBegin(ParamGestureEvent {
            time: 0,
            param_id,
        }));
    }

    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fn value(&self, param_id: u32, host_value: f64) {
        self.push(OutputEvent::ParamValue(ParamValueEvent {
            time: 0,
            param_id,
            value: host_value,
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
        }));
    }

    /// The value still waiting for `param_id` that a new one may replace: one queued
    /// since the last gesture start or end. Everything waiting reaches the host at one
    /// time in one call, where only the last value of a run counts.
    #[cfg(any(feature = "editor", feature = "native-editor"))]
    fn waiting_value<'a>(
        pending: &'a mut VecDeque<OutputEvent<'static>>,
        param_id: u32,
    ) -> Option<&'a mut ParamValueEvent> {
        pending
            .iter_mut()
            .rev()
            .map_while(|event| match event {
                OutputEvent::ParamValue(value) => Some(value),
                _ => None,
            })
            .find(|value| value.param_id == param_id)
    }

    #[cfg(any(feature = "editor", feature = "native-editor"))]
    pub(crate) fn end(&self, param_id: u32) {
        self.push(OutputEvent::ParamGestureEnd(ParamGestureEvent {
            time: 0,
            param_id,
        }));
    }

    #[cfg(any(feature = "editor", feature = "native-editor"))]
    fn push(&self, event: OutputEvent<'static>) {
        loop {
            if let Some(mut pending) = self.pending.try_lock() {
                match &event {
                    OutputEvent::ParamValue(new) => {
                        match Self::waiting_value(&mut pending, new.param_id) {
                            Some(waiting) => *waiting = *new,
                            None => pending.push_back(event),
                        }
                    }
                    _ => pending.push_back(event),
                }
                self.queued.store(true, Ordering::Release);
                break;
            }
            std::thread::yield_now();
        }
        self.host_params.request_flush();
    }

    /// `[audio-thread]` Sends what waits for a host output queue, at the start of a
    /// process or flush call: gesture ends owed from an earlier call, then the editor's
    /// events.
    pub(crate) fn drain(&self, events: &mut OutputEvents<'_>) {
        self.send_owed_ends(events);
        // An event queued while this reads false waits for the next call, as it would
        // behind a busy lock.
        if !self.queued.load(Ordering::Acquire) {
            return;
        }
        let Some(mut pending) = self.pending.try_lock() else {
            return;
        };
        while let Some(event) = pending.pop_front() {
            if !events.try_push(event.clone()) {
                pending.push_front(event);
                break;
            }
        }
        self.queued.store(!pending.is_empty(), Ordering::Release);
    }
}

#[cfg(all(test, any(feature = "editor", feature = "native-editor")))]
mod tests {
    use super::*;
    use nova_plugin_api::EventBuffer;

    struct NoFlush;
    impl HostParams for NoFlush {
        fn request_flush(&self) {}
    }

    /// What the host receives when it finally drains: `(kind, parameter, value)`.
    fn drained(queue: &GestureQueue) -> Vec<(&'static str, u32, f64)> {
        let mut buffer = EventBuffer::with_capacity(64, 0);
        queue.drain(&mut OutputEvents::from_buffer(&mut buffer));
        buffer
            .iter()
            .map(|event| match event {
                OutputEvent::ParamGestureBegin(gesture) => ("begin", gesture.param_id, 0.0),
                OutputEvent::ParamGestureEnd(gesture) => ("end", gesture.param_id, 0.0),
                OutputEvent::ParamValue(value) => ("value", value.param_id, value.value),
                other => panic!("not a gesture event: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_drag_the_host_never_drains_holds_one_value_per_parameter() {
        let queue = GestureQueue::new(Arc::new(NoFlush), &[1, 2]);
        // An XY pad: two parameters dragged together for a long time.
        queue.begin(1);
        queue.begin(2);
        for step in 0..10_000 {
            queue.value(1, f64::from(step));
            queue.value(2, -f64::from(step));
        }
        assert_eq!(queue.pending.try_lock().unwrap().len(), 4);
        queue.end(1);
        queue.end(2);
        assert_eq!(
            drained(&queue),
            [
                ("begin", 1, 0.0),
                ("begin", 2, 0.0),
                ("value", 1, 9_999.0),
                ("value", 2, -9_999.0),
                ("end", 1, 0.0),
                ("end", 2, 0.0),
            ]
        );
    }

    #[test]
    fn a_value_never_replaces_one_from_an_earlier_gesture() {
        let queue = GestureQueue::new(Arc::new(NoFlush), &[1]);
        for value in [0.25, 0.75] {
            queue.begin(1);
            queue.value(1, value);
            queue.end(1);
        }
        let values: Vec<f64> = drained(&queue)
            .into_iter()
            .filter(|(kind, ..)| *kind == "value")
            .map(|(_, _, value)| value)
            .collect();
        assert_eq!(values, [0.25, 0.75]);
    }
}
