//! The program list: the factory presets, then the user's; program changes from the host
//! and preset loads the plugin reports.

use std::sync::atomic::Ordering;

use vst3::Steinberg::Vst::RestartFlags_::{kParamTitlesChanged, kParamValuesChanged};
use vst3::Steinberg::Vst::{IComponentHandlerTrait, IUnitHandlerTrait};

use super::{Instance, NO_PRESET_REQUEST};

impl Instance {
    /// A program change the host sent through the preset selector (audio thread). A value
    /// replayed after a state load is adopted, not loaded
    /// (`quirks::adopts_selector_after_a_load`). `[realtime-safe]`
    pub(crate) fn request_preset(&self, index: i64) {
        let mut current = self.preset_request.load(Ordering::Acquire);
        loop {
            if crate::quirks::adopts_selector_after_a_load(current) {
                match self.preset_request.compare_exchange_weak(
                    current,
                    NO_PRESET_REQUEST,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        self.preset_in_effect.store(index, Ordering::Release);
                        return;
                    }
                    Err(now) => {
                        current = now;
                        continue;
                    }
                }
            }
            if index == self.preset_in_effect.load(Ordering::Acquire) {
                return;
            }
            match self.preset_request.compare_exchange_weak(
                current,
                index,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(now) => current = now,
            }
        }
    }

    pub(crate) fn preset_loaded(&self, load_key: &str) {
        let Some(index) = self
            .presets
            .iter()
            .position(|preset| preset.load_key.to_bytes() == load_key.as_bytes())
        else {
            return;
        };
        self.preset_in_effect.store(index as i64, Ordering::Release);
        self.move_selector(index);
    }

    /// Shows the host the preset now in effect, as an edit of the selector.
    fn move_selector(&self, index: usize) {
        let table = self.table();
        let Some(selector) = table.selector() else {
            return;
        };
        let normalized = selector.normalize(index as f64);
        if selector.normalized() == normalized {
            return;
        }
        match self.handler() {
            // SAFETY: the host's live handler, on the UI thread: the idle tick's preset
            // load, or the plugin's `[main-thread]` `preset_loaded`.
            Some(handler) => unsafe {
                handler.beginEdit(selector.id);
                crate::quirks::perform_edit(&handler, selector, normalized);
                handler.endEdit(selector.id);
            },
            None => selector.set_normalized(normalized),
        }
    }

    /// Loads the program the host asked for: a factory preset by its key, a user preset
    /// (after the factory ones) from its file. `[main-thread]`
    pub(super) fn load_requested_preset(&self) {
        let mut requested = self.preset_request.load(Ordering::Acquire);
        while requested >= 0 {
            match self.preset_request.compare_exchange_weak(
                requested,
                NO_PRESET_REQUEST,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(now) => requested = now,
            }
        }
        if requested < 0 || self.presets.is_empty() {
            return;
        }
        let user = self.user_presets.read().clone();
        let index = (requested as usize).min(self.presets.len() + user.len() - 1);
        if index as i64 == self.preset_in_effect.load(Ordering::Acquire) {
            return;
        }
        let Some(loader) = self.caps.preset_load.as_ref() else {
            return;
        };
        // The preset is in effect only once it loaded: after a failure the host can ask
        // for the same program again.
        if let Some(preset) = index
            .checked_sub(self.presets.len())
            .and_then(|user_index| user.get(user_index))
        {
            match loader.load_preset(Some(&preset.path.to_string_lossy()), "") {
                Ok(()) => self.preset_in_effect.store(index as i64, Ordering::Release),
                Err(error) => log::warn!(
                    "vst3: loading user preset {:?} failed: {error}",
                    preset.name
                ),
            }
            return;
        }
        let key = self.presets[index].load_key.to_string_lossy();
        match loader.load_preset(None, &key) {
            // A load the host asked for is reported like one the plugin made, so the
            // host's selector shows it.
            Ok(()) => self.preset_loaded(&key),
            Err(error) => log::warn!("vst3: loading preset {index} failed: {error}"),
        }
    }

    /// Re-reads the user's presets after the plugin said they changed, and tells the host
    /// the program list did. `[main-thread]`
    pub(crate) fn reload_user_presets(&self) {
        let Some(loader) = self
            .caps
            .preset_load
            .as_ref()
            .filter(|_| !self.presets.is_empty())
        else {
            return;
        };
        let user_presets = loader.user_presets();
        *self.user_presets.write() = user_presets;
        let table = self.build_table();
        table.sync_values(self.caps.params.as_ref());
        let list = table.selector().map(|selector| selector.id as i32);
        // The selector's step count follows the list's length: the audio thread must
        // denormalise the host's program changes with the new one too.
        self.replace_table(table);
        self.restart_component((kParamTitlesChanged | kParamValuesChanged) as i32);
        if let (Some(list), Some(units)) = (
            list,
            self.handler()
                .and_then(|handler| handler.cast::<vst3::Steinberg::Vst::IUnitHandler>()),
        ) {
            // SAFETY: the host's live handler, on the UI thread (the idle tick); -1 is
            // every program.
            unsafe { units.notifyProgramListChange(list, -1) };
        }
    }

    /// The plugin's note names changed: every program list's pitch names
    /// (`IUnitInfo::getProgramPitchName`) are read again. `[main-thread]`
    pub(crate) fn note_names_changed(&self) {
        let Some(units) = self
            .handler()
            .and_then(|handler| handler.cast::<vst3::Steinberg::Vst::IUnitHandler>())
        else {
            return;
        };
        for list in self.table().program_lists() {
            // SAFETY: the host's live handler, on the UI thread; -1 is every program.
            unsafe { units.notifyProgramListChange(list.id(), -1) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use nova_format_runtime::testing::FaultEntry;
    use nova_plugin_api::{HostFamily, StateContext};

    use super::NO_PRESET_REQUEST;
    use crate::Vst3Entry;
    use crate::instance::Instance;

    #[test]
    fn a_program_change_after_a_load_loads_in_other_hosts() {
        let (plugin, _faults) = FaultEntry::leak();
        let entry: &'static Vst3Entry = Box::leak(Box::new(Vst3Entry::new(plugin)));
        let instance = Instance::create(entry, 0, None).unwrap();
        assert_ne!(instance.host_family, HostFamily::SteinbergCubase);
        instance.preset_in_effect.store(2, Ordering::Release);

        assert!(instance.restore_state(b"project".to_vec(), &StateContext::default()));
        instance.request_preset(3);
        assert_eq!(
            instance.preset_request.load(Ordering::Acquire),
            3,
            "the first program change after a load is a request to load it"
        );

        assert!(instance.restore_state(b"project".to_vec(), &StateContext::default()));
        assert_eq!(
            instance.preset_request.load(Ordering::Acquire),
            NO_PRESET_REQUEST,
            "a load drops the request queued before it"
        );
        instance.request_preset(2);
        assert_eq!(
            instance.preset_request.load(Ordering::Acquire),
            2,
            "the program in effect before the load loads again when picked"
        );
    }
}
