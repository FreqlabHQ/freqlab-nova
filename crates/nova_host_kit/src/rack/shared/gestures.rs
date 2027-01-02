//! A hosted plugin's editor moving a parameter a macro drives: the macro follows, and the
//! host hears it as the macro's own gesture ([`MacroAutomation`]), so it records
//! automation on the macro as if the user had moved it.
//!
//! [`MacroAutomation`]: crate::rack::automation::MacroAutomation

use std::collections::BTreeMap;

use nova_plugin_api::ParamRescanFlags;

use super::{Main, Shared};
use crate::rack::automation::MacroEdit;
use crate::slot_graph::SlotId;

/// The hosted parameters their editors hold in a gesture, with the macros following each
/// that the host was told took hold.
#[derive(Debug, Default)]
pub(crate) struct HeldParams(BTreeMap<(SlotId, u32), Vec<usize>>);

impl HeldParams {
    fn holds(&self, index: usize) -> bool {
        self.0.values().any(|macros| macros.contains(&index))
    }
}

impl Main {
    /// Slot `id`'s editor took hold of its parameter `param` (`begin`) or let go of it.
    pub(super) fn param_gesture(&mut self, shared: &Shared, id: SlotId, param: u32, begin: bool) {
        let edits: Vec<(usize, MacroEdit)> = if begin {
            let macros: Vec<usize> = self
                .macros
                .following(id, param)
                .filter(|&index| !self.held.holds(index))
                .collect();
            let edits = macros
                .iter()
                .map(|&index| (index, MacroEdit::Begin))
                .collect();
            if !macros.is_empty() {
                self.held.0.entry((id, param)).or_default().extend(macros);
            }
            edits
        } else {
            self.held
                .0
                .remove(&(id, param))
                .unwrap_or_default()
                .into_iter()
                .map(|index| (index, MacroEdit::End))
                .collect()
        };
        send(shared, edits);
    }

    /// Slot `id`'s plugin moved its parameter `param` by itself: the macros following it
    /// move too, inside its editor's gesture, or as a gesture of their own when the
    /// editor holds none (a plugin that doesn't report them, a preset).
    pub(super) fn param_moved(&mut self, shared: &Shared, id: SlotId, param: u32, value: f64) {
        let changed = self.macros.follow_hosted(id, param, value);
        if changed.is_empty() {
            return;
        }
        let mut published = false;
        shared.publish_values(self.values_generation, || {
            published = true;
            for &(index, value) in &changed {
                if let Some(cell) = shared.macros.get(index) {
                    cell.value.set(value);
                }
            }
        });
        // A restore set the values since: they are the host's own.
        if !published {
            return;
        }
        let held = self.held.0.get(&(id, param));
        let mut edits = Vec::new();
        for (index, value) in changed {
            let open = held.is_some_and(|macros| macros.contains(&index));
            if !open {
                edits.push((index, MacroEdit::Begin));
            }
            edits.push((index, MacroEdit::Value(value)));
            if !open {
                edits.push((index, MacroEdit::End));
            }
        }
        send(shared, edits);
    }

    /// Ends the gestures slot `id`'s editor holds, for a plugin that leaves (or every
    /// slot's, with `None`) before letting go.
    pub(crate) fn end_gestures(&mut self, shared: &Shared, id: Option<SlotId>) {
        let ended: Vec<(SlotId, u32)> = self
            .held
            .0
            .keys()
            .filter(|(slot, _)| id.is_none_or(|id| id == *slot))
            .copied()
            .collect();
        let mut edits = Vec::new();
        for key in ended {
            if let Some(macros) = self.held.0.remove(&key) {
                edits.extend(macros.into_iter().map(|index| (index, MacroEdit::End)));
            }
        }
        send(shared, edits);
    }
}

/// Queues `edits` for the audio thread and asks the host for a block or a flush to send
/// them; a queue too full to take them all leaves the host to read the values again.
fn send(shared: &Shared, edits: Vec<(usize, MacroEdit)>) {
    if edits.is_empty() {
        return;
    }
    let mut all = true;
    for (index, edit) in edits {
        all &= shared.automation.push(index, edit);
    }
    shared.host_params.request_flush();
    if !all {
        shared.host_params.rescan(ParamRescanFlags::VALUES);
    }
}
