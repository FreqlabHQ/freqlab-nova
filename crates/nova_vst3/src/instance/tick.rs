//! The UI thread's idle tick, about every 30 ms.

use std::sync::atomic::Ordering;

use vst3::Steinberg::Vst::RestartFlags_::{kIoChanged, kLatencyChanged, kMidiCCAssignmentChanged};
use vst3::Steinberg::Vst::{IComponentHandler2, IComponentHandler2Trait, IComponentHandlerTrait};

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
        self.relearn_stale_values();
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
        self.sync_progress();
        if !crate::idle::has_host_timers(self) {
            self.fire_timers();
        }
        #[cfg(target_os = "linux")]
        self.poll_unwatched_fds();
    }

    /// Edits each parameter a block after a load found sent back stale, to its value, so
    /// the host learns it (`quirks::guards_a_load_against_stale_values`). `[main-thread]`
    fn relearn_stale_values(&self) {
        let Some(handler) = self.handler() else {
            while self.relearn.pop().is_some() {}
            return;
        };
        let table = self.table();
        while let Some(id) = self.relearn.pop() {
            let Some(param) = table.get(id) else {
                continue;
            };
            // SAFETY: the host's live handler, on the UI thread (the idle tick).
            unsafe {
                handler.beginEdit(id);
                crate::quirks::perform_edit(&handler, param, param.normalized());
                handler.endEdit(id);
            }
        }
    }

    /// Hands the edits the plugin queued (gestures and values) to the host, then ends the
    /// gestures a deactivation left open. Edits of several parameters made together go as
    /// one group edit, which hosts record at one time. `[main-thread]`
    pub(crate) fn deliver_edits(&self) {
        let to_end = std::mem::take(&mut self.ui.lock().gestures_to_end);
        let Some(handler) = self.handler() else {
            while self.edits.pop().is_some() {}
            return;
        };
        let edits: Vec<UiEdit> = std::iter::from_fn(|| self.edits.pop()).collect();
        let group = is_group_edit(&edits)
            .then(|| handler.cast::<IComponentHandler2>())
            .flatten();
        if let Some(group) = &group {
            // SAFETY: the host's live handler, on the UI thread (the idle tick).
            unsafe { group.startGroupEdit() };
        }
        let table = self.table();
        for edit in edits {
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
        if let Some(group) = &group {
            // SAFETY: as above.
            unsafe { group.finishGroupEdit() };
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

/// Whether `edits` touch more than one parameter.
fn is_group_edit(edits: &[UiEdit]) -> bool {
    let id = |edit: &UiEdit| match *edit {
        UiEdit::Begin(id) | UiEdit::Value(id, _) | UiEdit::End(id) => id,
    };
    edits
        .first()
        .is_some_and(|first| edits.iter().any(|edit| id(edit) != id(first)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_of_several_parameters_are_a_group() {
        assert!(!is_group_edit(&[]));
        let one = [UiEdit::Begin(1), UiEdit::Value(1, 0.5), UiEdit::End(1)];
        assert!(!is_group_edit(&one));
        let two = [UiEdit::Value(1, 0.5), UiEdit::Value(2, 0.25)];
        assert!(is_group_edit(&two));
    }
}
