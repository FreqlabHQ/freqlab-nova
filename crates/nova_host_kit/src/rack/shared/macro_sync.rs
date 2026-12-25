//! The macro bank published to the processor and the host: targets, values, names.

use std::sync::atomic::Ordering;

use nova_plugin_api::ParamRescanFlags;

use super::macro_cell::CellTarget;
use super::{Main, Shared};
use crate::lock::lock;

impl Main {
    /// Publishes the bank to the processor and the host (names, values).
    pub(crate) fn sync_macros(&mut self, shared: &Shared) {
        for (slot, cell) in self.macros.slots().iter().zip(&shared.macros) {
            let target = slot.target.as_ref().filter(|target| target.present);
            cell.set_target(target.map(|target| CellTarget {
                param_id: target.param_id(),
                min: target.shape.min,
                max: target.shape.max,
                stepped: target.shape.stepped,
            }));
            shared.publish_values(self.values_generation, || cell.value.set(slot.value));
            cell.pending.store(true, Ordering::Release);
        }
        *lock(&shared.names) = (0..self.macros.len())
            .map(|i| self.macros.name(i))
            .collect();
        shared
            .host_params
            .rescan(ParamRescanFlags::INFO | ParamRescanFlags::TEXT | ParamRescanFlags::VALUES);
        if !shared.active.load(Ordering::Acquire) {
            self.apply_macros_inactive(shared);
        }
    }
    /// While inactive there are no blocks to carry macro values: set them directly.
    pub(crate) fn apply_macros_inactive(&mut self, shared: &Shared) {
        for cell in &shared.macros {
            if cell.pending.swap(false, Ordering::AcqRel)
                && let Some((id, value)) = cell.plain()
                && let Some(plugin) = self.slot.plugin_mut()
                && let Err(error) = plugin.set_param(id, value)
            {
                log::debug!("rack: the hosted plugin refused a macro's value: {error}");
            }
        }
    }
    /// Reads the macro values the host set into the bank (before saving).
    pub(super) fn take_macro_values(&mut self, shared: &Shared) {
        for (index, cell) in shared.macros.iter().enumerate() {
            self.macros.set_value(index, cell.value.get());
        }
    }
}
