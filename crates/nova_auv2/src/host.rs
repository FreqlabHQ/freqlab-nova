//! What the plugin core asks of its host that AU v2 answers through parameter listeners
//! and property changes. The proxy the core calls is the shared one
//! (`nova_au_common::engine::HostProxy`); [`Instance`] is its `UnitHost`.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_plugin_api::ParamRescanFlags;

use crate::instance::Instance;

impl Instance {
    /// The plugin's parameter rescan: values alone are announced to parameter listeners,
    /// the rest as property changes (`quirks::rescan_changes_properties`).
    pub(crate) fn rescan_params(self: &Arc<Self>, flags: ParamRescanFlags) {
        if flags.is_empty() {
            return;
        }
        if flags.intersects(ParamRescanFlags::LIST | ParamRescanFlags::INFO) {
            let engine = &self.engine;
            engine.replace_params(crate::params::ParamTable::build(
                engine.caps.params.as_ref(),
                &engine.clumps,
            ));
        }
        // After a new table too: it reads the values and the bypass with them.
        self.engine.sync_values(self.as_ref());
        self.values_synced.store(true, Ordering::Release);
        if crate::quirks::quiet_host_restore(flags, self.engine.pending.lock().is_recalling()) {
            return;
        }
        if !crate::main_thread::is_main_thread() {
            // Announced by the next tick.
            self.engine
                .requests
                .param_rescan
                .fetch_or(flags.bits(), Ordering::AcqRel);
            return;
        }
        self.announce_param_rescan(flags);
    }

    /// `[main-thread]`
    pub(crate) fn announce_param_rescan(&self, flags: ParamRescanFlags) {
        use crate::sys::*;
        let _host = self.enter();
        if !crate::quirks::rescan_changes_properties(flags) {
            for param in self.engine.table().iter() {
                self.notify_param(EVENT_PARAMETER_VALUE_CHANGE, param.id);
            }
        } else {
            self.property_changed(kAudioUnitProperty_ParameterList, kAudioUnitScope_Global, 0);
            self.property_changed(kAudioUnitProperty_ParameterInfo, kAudioUnitScope_Global, 0);
            self.property_changed(kAudioUnitProperty_ClassInfo, kAudioUnitScope_Global, 0);
        }
    }
}
