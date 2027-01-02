//! The plugin's state through the host's streams.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_format_runtime::Marked;
use nova_plugin_api::State;
use vst3::Steinberg::Vst::RestartFlags_::kParamValuesChanged;

use super::{Instance, NO_PRESET_REQUEST};
use crate::quirks::StaleValues;

impl Instance {
    /// Writes the state to a host stream and tells the plugin whether all of it arrived.
    ///
    /// # Safety
    ///
    /// `stream` must be null or the host's stream for the call.
    pub(crate) unsafe fn write_state(&self, stream: *mut vst3::Steinberg::IBStream) -> bool {
        let Some(state) = self.caps.state.as_ref() else {
            return false;
        };
        let prepared = match state.save_state() {
            Ok(prepared) => prepared,
            Err(error) => {
                log::warn!("vst3: saving the state failed: {error}");
                return false;
            }
        };
        // SAFETY: guaranteed by the caller.
        let written = unsafe { crate::stream::write_stream(stream, &prepared.state.bytes) };
        if let Some(completion) = prepared.completion {
            completion.complete(if written {
                nova_plugin_api::StateSaveOutcome::Written
            } else {
                nova_plugin_api::StateSaveOutcome::StreamWriteFailed
            });
        }
        written
    }

    pub(crate) fn restore_state(
        &self,
        bytes: Vec<u8>,
        context: &nova_plugin_api::StateContext,
    ) -> bool {
        let Some(state) = self.caps.state.as_ref() else {
            return false;
        };
        let guard = crate::quirks::guards_a_load_against_stale_values(self.host_family);
        let before = if guard {
            self.table().plugin_values()
        } else {
            Vec::new()
        };
        self.ui.lock().values_synced_during_load = false;
        // Down again even when the plugin panics in its restore: a mark left up would hold
        // back every later title change as if a load were still under way.
        let restoring = Marked::new(|on| self.ui.lock().restoring_state = on);
        let restored = state.restore_state_in_context(State { bytes }, context);
        drop(restoring);
        if let Err(error) = restored {
            log::warn!("vst3: restoring the state failed: {error}");
            return false;
        }
        if !std::mem::take(&mut self.ui.lock().values_synced_during_load) {
            self.table().sync_values(self.caps.params.as_ref());
        }
        if guard {
            let after = self.table().plugin_values();
            let stale = StaleValues::between(&before, &after);
            if !stale.is_empty() {
                self.stale_values.offer(Arc::new(stale));
            }
            // Outside `setState`, where Live may not hear it.
            self.requests
                .param_rescan
                .fetch_or(kParamValuesChanged as u32, Ordering::AcqRel);
        }
        // A project load is not a program change, and what it restored need not be any
        // preset: the next program change loads, whichever it names. One store drops a
        // request queued before the state and, in Cubase, arms the adoption of the
        // selector value it replays, so none slips between the two.
        self.preset_in_effect
            .store(NO_PRESET_REQUEST, Ordering::Release);
        self.preset_request.store(
            crate::quirks::preset_request_after_a_load(self.host_family),
            Ordering::Release,
        );
        true
    }
}
