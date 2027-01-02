//! What the plug-in changes on its side, on its way to the host: its parameter edits
//! through the automation handshake, and the renames and value changes its rescans report.

use std::sync::atomic::Ordering;

use nova_format_runtime::OpenGestures;
use nova_plugin_api::{EventBuffer, OutputEvent, ParamRescanFlags};
use nova_sync::SpscRing;

use super::Instance;
use crate::sys::AAX_eNotificationEvent_ParameterNameChanged;

/// An edit the plug-in made (its editor, or the DSP), on its way to the host.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Edit {
    Begin(u32),
    Value(u32, f64),
    End(u32),
}

impl Edit {
    /// The core's ID of the parameter edited.
    fn param_id(self) -> u32 {
        match self {
            Self::Begin(id) | Self::Value(id, _) | Self::End(id) => id,
        }
    }
}

/// Queues the plug-in's parameter edits among a block's or a flush's output events for
/// the main thread, after any gesture ends that an earlier call still owes the host.
///
/// The ring can be full. `gestures` keeps each gesture's two ends paired then (a begin
/// that doesn't fit takes its end with it; an end that doesn't fit is sent with a later
/// call), so the host's touch on a control is always released. A value that doesn't fit
/// is lost; the next one carries the parameter's value again. `[realtime-safe]`
pub(crate) fn queue_edits(
    edits: &SpscRing<Edit>,
    gestures: &mut OpenGestures,
    output: &EventBuffer,
) {
    gestures.retry_owed_ends(|id| edits.push(Edit::End(id)));
    for event in output.iter() {
        match event {
            OutputEvent::ParamGestureBegin(event) => {
                gestures.begin(event.param_id, || edits.push(Edit::Begin(event.param_id)));
            }
            OutputEvent::ParamGestureEnd(event) => {
                gestures.end(event.param_id, || edits.push(Edit::End(event.param_id)));
            }
            OutputEvent::ParamValue(event) => {
                edits.push(Edit::Value(event.param_id, event.value));
            }
            _ => {}
        }
    }
}

impl Instance {
    /// The plug-in's edits, through the automation handshake. A value set outside a
    /// gesture (by the DSP, a MIDI mapping, a preset morph) is wrapped in a touch and a
    /// release of its own, as the AAX Library's parameters do: Pro Tools writes automation
    /// only for a touched control. `[main-thread]`
    pub(crate) fn forward_edits(&self) {
        while let Some(edit) = self.edits.pop() {
            let Some(param) = self.params.by_core_id(edit.param_id()) else {
                continue;
            };
            let Some(automation) = &self.automation else {
                if let Edit::Value(_, value) = edit {
                    // No host to own the value: it is the plug-in's.
                    param.store(param.to_normalized(value));
                    self.state_changed();
                }
                continue;
            };
            let mut touched = self.touched.lock();
            match edit {
                Edit::Begin(id) => {
                    if !touched.contains(&id) {
                        touched.push(id);
                    }
                    automation.touch(&param.aax_id);
                }
                Edit::End(id) => {
                    touched.retain(|&open| open != id);
                    automation.release(&param.aax_id);
                }
                Edit::Value(id, value) => {
                    let normalized = param.to_normalized(value);
                    if crate::quirks::needs_own_touch(touched.contains(&id)) {
                        automation.touch(&param.aax_id);
                        automation.request_value(&param.aax_id, normalized);
                        automation.release(&param.aax_id);
                    } else {
                        automation.request_value(&param.aax_id, normalized);
                    }
                }
            }
        }
    }

    /// What the plug-in's parameter rescans reported, told to the host. `[main-thread]`
    ///
    /// AAX can't add or remove parameters while an instance lives, so a `LIST` rescan is
    /// dropped. Renames (`INFO`) are announced per parameter with
    /// `AAX_eNotificationEvent_ParameterNameChanged` (Pro Tools 2023.3 and later), after
    /// which the host asks for the names again; values (`VALUES`) are read back and posted
    /// as the current ones. Value texts (`TEXT`) need nothing: the host asks for them
    /// whenever it draws one.
    pub(crate) fn apply_rescan(&self) {
        let flags =
            ParamRescanFlags::from_bits_truncate(self.host.rescan.swap(0, Ordering::AcqRel));
        if flags.contains(ParamRescanFlags::LIST) {
            log::debug!("aax: parameters can't be added or removed while the plug-in lives");
        }
        if flags.contains(ParamRescanFlags::VALUES) {
            self.sync_values_from_plugin();
        }
        if flags.contains(ParamRescanFlags::INFO) {
            for param in self.params.iter() {
                let mut id = param.aax_id.clone().into_bytes();
                id.push(0);
                if !self
                    .controller
                    .send_notification(AAX_eNotificationEvent_ParameterNameChanged, &id)
                {
                    log::debug!("aax: the host took no rename of {}", param.aax_id);
                }
            }
        }
    }
}
