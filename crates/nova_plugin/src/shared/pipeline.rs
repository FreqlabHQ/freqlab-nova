//! Plugin data and background tasks on their way to the audio thread and back.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

use parking_lot::Mutex;

use crate::data::{Data, DataMap, DataQueue, Handoff, Worker};
use crate::hot::DspSlot;
use crate::plugin_dsp::{Dsp, Message};

/// Tasks the DSP can queue before the worker next wakes (it wakes at the first one).
const TASK_CAPACITY: usize = 256;
/// Task results that can wait for the audio thread at once (more wait on the worker), and
/// returned values waiting to be freed.
const TASK_RESULT_CAPACITY: usize = 64;

pub(crate) struct DataPipeline {
    /// Plugin data (non-parameter state), saved in the chunk's `extra`.
    pub(crate) data: Mutex<DataMap>,
    /// Bumped whenever `data` changes, so open editors reload it.
    pub(crate) data_generation: AtomicU32,
    /// Prepared data on its way to (and back from) the audio thread.
    pub(crate) handoff: Handoff,
    /// Tasks the DSP queued (`Block::spawn_task`), and their results on the way back:
    /// every result reaches the DSP, in order.
    pub(crate) tasks: nova_sync::SpscRing<Message>,
    pub(crate) task_results: DataQueue,
    /// Results that didn't fit in `task_results` yet (worker and main thread only).
    pub(crate) task_backlog: Mutex<VecDeque<Data>>,
    /// What the DSP handed back for task results, freed by the worker.
    pub(crate) task_retired: DataQueue,
    /// Runs `prepare_data` and tasks off the main and audio threads.
    pub(crate) worker: Arc<Worker>,
}

impl DataPipeline {
    pub(crate) fn new() -> Self {
        Self {
            data: Mutex::new(DataMap::new()),
            data_generation: AtomicU32::new(0),
            handoff: Handoff::new(),
            tasks: nova_sync::SpscRing::new(TASK_CAPACITY),
            task_results: DataQueue::new(TASK_RESULT_CAPACITY),
            task_backlog: Mutex::new(VecDeque::new()),
            task_retired: DataQueue::new(TASK_RESULT_CAPACITY),
            worker: Arc::new(Worker::default()),
        }
    }

    /// `[audio-thread]` Passes newly prepared data and every task result that has arrived
    /// to the DSP, in order, and sends what it hands back to be freed off the audio
    /// thread. `retiring` is the caller's one value still waiting for room on the way
    /// back: nothing new is delivered while it waits. Never allocates or frees.
    pub(crate) fn deliver<D: Dsp>(&self, dsp: &mut DspSlot<D>, retiring: &mut Option<Data>) {
        if let Some(old) = retiring.take() {
            // Either return path will do: the worker empties both (`run_tasks`).
            *retiring = self
                .handoff
                .retire(old)
                .and_then(|old| self.task_retired.try_push(old).err());
        }
        if retiring.is_some() {
            return;
        }
        if let Some(data) = self.handoff.take()
            && let Some(old) = dsp.receive_data(data)
        {
            *retiring = self.handoff.retire(old);
        }
        while retiring.is_none()
            && let Some(result) = self.task_results.pop()
        {
            if let Some(old) = dsp.receive_data(result) {
                *retiring = self.task_retired.try_push(old).err();
            }
        }
    }

    /// `[background-thread]` Runs every task the DSP has queued with `run`
    /// (`Dsp::run_task`) and queues the results for the audio thread, then frees what the
    /// DSP handed back (for earlier results, and data it replaced). With `sample_rate` 0
    /// (no active processor) the tasks belong to an activation that is over and are
    /// dropped. Returns true when a result was queued.
    pub(crate) fn run_tasks(
        &self,
        sample_rate: f64,
        run: fn(Message, f64) -> Option<Data>,
    ) -> bool {
        let mut delivered = self.deliver_task_results(None);
        while let Some(task) = self.tasks.pop() {
            if sample_rate > 0.0
                && let Some(result) = run(task, sample_rate)
            {
                delivered |= self.deliver_task_results(Some(result));
            }
        }
        self.task_retired.clear();
        self.handoff.collect();
        delivered
    }

    /// `[background-thread]` Queues task results for the audio thread, oldest first: any
    /// still waiting from an earlier wake, then `result`. What doesn't fit waits for the
    /// next wake. Returns true when something new was queued.
    fn deliver_task_results(&self, result: Option<Data>) -> bool {
        let mut backlog = self.task_backlog.lock();
        backlog.extend(result);
        let mut delivered = false;
        while let Some(result) = backlog.pop_front() {
            if let Err(result) = self.task_results.try_push(result) {
                backlog.push_front(result);
                break;
            }
            delivered = true;
        }
        delivered
    }
}
