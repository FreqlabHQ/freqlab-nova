//! The UI thread's idle tick, about every 30 ms.

use std::sync::atomic::Ordering;

use vst3::Steinberg::Vst::IComponentHandlerTrait;
use vst3::Steinberg::Vst::RestartFlags_::{kIoChanged, kLatencyChanged, kMidiCCAssignmentChanged};

use super::{Instance, NO_RESIZE, UiEdit};
use crate::process::Block;

impl Instance {
    /// Hands the plugin's edits to the host, flushes parameters while not processing, runs
    /// the plugin's main-thread callback, restarts, resizes, presets and timers.
    /// `[main-thread]`
    pub(crate) fn idle(&self) {
        self.table_handoff.collect();
        if self.requests.presets_changed.swap(false, Ordering::AcqRel) {
            self.reload_user_presets();
        }
        self.load_requested_preset();
        self.deliver_edits();
        self.replay_loaded_values();
        // A stop the host asked for after its last `process`.
        if self.requests.processing_stopped.load(Ordering::Acquire) {
            self.lock_proc().follow_host(&self.requests, &self.fault);
        }
        if self.requests.flush.swap(false, Ordering::AcqRel) {
            self.flush_when_idle();
            self.deliver_edits();
        }
        if self.requests.callback.swap(false, Ordering::AcqRel)
            && self.with_core(|core| core.on_main_thread()).is_none()
        {
            // The core is in use further up this stack: the callback waits a tick.
            self.requests.callback.store(true, Ordering::Release);
        }
        let mut restart = self.requests.param_rescan.swap(0, Ordering::AcqRel) as i32;
        if self.requests.restart.swap(false, Ordering::AcqRel) {
            restart |= (kIoChanged | kLatencyChanged) as i32;
        }
        if self.requests.latency_changed.swap(false, Ordering::AcqRel) {
            restart |= kLatencyChanged as i32;
        }
        if self.requests.io_changed.swap(false, Ordering::AcqRel) {
            restart |= kIoChanged as i32;
        }
        if self
            .requests
            .midi_mapping_changed
            .swap(false, Ordering::AcqRel)
        {
            restart |= kMidiCCAssignmentChanged as i32;
        }
        for flags in crate::quirks::latency_restarts_alone(restart) {
            self.restart_component(flags);
        }
        let resize = self.requests.resize.swap(NO_RESIZE, Ordering::AcqRel);
        if resize != NO_RESIZE
            && let Some(view) = self.view()
        {
            view.request_resize((resize >> 32) as u32, resize as u32);
        }
        if !crate::idle::has_host_timers(self) {
            self.fire_timers();
        }
    }

    /// Edits each value a state load changed, for hosts that otherwise send their stale
    /// values back (`quirks::replays_values_after_a_load`). `[main-thread]`
    fn replay_loaded_values(&self) {
        let values = std::mem::take(&mut *self.load_replay.lock());
        let Some(handler) = self.handler().filter(|_| !values.is_empty()) else {
            return;
        };
        let table = self.table();
        for (id, value) in values {
            let Some(param) = table.get(id) else {
                continue;
            };
            // SAFETY: the host's live handler, on the UI thread (the idle tick).
            unsafe {
                handler.beginEdit(id);
                crate::quirks::perform_edit(&handler, param, value);
                handler.endEdit(id);
            }
        }
    }

    /// Hands the edits the plugin queued (gestures and values) to the host, then ends the
    /// gestures a deactivation left open. `[main-thread]`
    pub(crate) fn deliver_edits(&self) {
        let to_end = std::mem::take(&mut self.ui.lock().gestures_to_end);
        let Some(handler) = self.handler() else {
            while self.edits.pop().is_some() {}
            return;
        };
        let table = self.table();
        while let Some(edit) = self.edits.pop() {
            // SAFETY: the host's live handler, on the UI thread (the idle tick).
            unsafe {
                match edit {
                    UiEdit::Begin(id) => {
                        handler.beginEdit(id);
                    }
                    UiEdit::Value(id, plain) => {
                        if let Some(param) = table.get(id) {
                            crate::quirks::perform_edit(&handler, param, param.normalize(plain));
                        }
                    }
                    UiEdit::End(id) => {
                        handler.endEdit(id);
                    }
                }
            }
        }
        for id in to_end {
            // SAFETY: as above.
            unsafe { handler.endEdit(id) };
        }
    }

    /// A parameter flush for edits made while the host isn't calling `process`. The
    /// plugin's flush runs under the processor lock, so a block that arrives meanwhile is
    /// silent.
    fn flush_when_idle(&self) {
        // While the host processes, the next block carries the edits and the lock is the
        // audio thread's alone: an editor asks for a flush with every edit, and a tick
        // that took the lock for each would silence the block it met.
        if self.requests.processing.load(Ordering::Acquire)
            && self.requests.process_called.load(Ordering::Acquire)
        {
            return;
        }
        let mut proc = self.lock_proc();
        proc.follow_host(&self.requests, &self.fault);
        if proc.processing && proc.process_called {
            return;
        }
        let state = &mut *proc;
        match (state.active.as_mut(), state.block.as_mut()) {
            (Some(active), Some(block)) => {
                // No block is in flight: the latch alone answers a panic.
                let _ = self
                    .fault
                    .run("vst3 idle flush", || block.flush(self, active.as_mut()));
            }
            _ => {
                if let Some(inactive) = state.inactive.as_mut() {
                    Block::flush_inactive(self, inactive.as_mut(), &mut state.idle);
                }
            }
        }
    }
}
