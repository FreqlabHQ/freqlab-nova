//! `ClassInfo` (the unit's state, for sessions and `.aupreset` files) and presets. The
//! dictionary is `nova_au_common::class_info`'s, shared with the AUv3 build and the
//! clap-wrapper builds, so sessions and presets load in each.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_au_common::class_info::{self, ReadError};
use nova_au_common::engine::Restore;
use objc2_core_foundation::{CFMutableArray, CFMutableDictionary, CFRetained, CFString, CFType};

use crate::cf::cf_string;
use crate::instance::Instance;
use crate::sys::*;

/// What restoring a dictionary of this unit's with no `data` answers. Not one of the
/// Audio Unit error codes: it is the status the wrapper build of a plugin answers, kept
/// so a host sees the same from either build.
const NO_STATE_DATA: OSStatus = -1;

impl Instance {
    /// The `ClassInfo` dictionary, or an error status. `[host lock]`
    pub(crate) fn save_state(
        &self,
    ) -> Result<CFRetained<CFMutableDictionary<CFString, CFType>>, OSStatus> {
        let bytes = self
            .engine
            .save_state(self)
            .map_err(|_| kAudioUnitErr_InvalidPropertyValue)?;
        let name = self.with_host(|host| host.preset_name.clone());
        Ok(class_info::write(&self.description, &bytes, &name))
    }

    /// Restores a `ClassInfo` dictionary, before or after `Initialize`. `[host lock]`
    ///
    /// # Safety
    ///
    /// `plist` must be null or a CoreFoundation object, live for the call.
    pub(crate) unsafe fn restore_state(self: &Arc<Self>, plist: *const c_void) -> OSStatus {
        // SAFETY: null or a live CoreFoundation object (the caller's guarantee).
        let Some(object) = (unsafe { plist.cast::<CFType>().as_ref() }) else {
            return kAudioUnitErr_InvalidParameter;
        };
        let info = match class_info::read(object, &self.description) {
            Ok(info) => info,
            Err(ReadError::NotADictionary | ReadError::OtherUnit) => {
                return kAudioUnitErr_InvalidPropertyValue;
            }
            Err(ReadError::NoData) => return NO_STATE_DATA,
        };
        // The saved name is the present preset from here, so the next save writes it again;
        // set before the load, so a preset the plugin reports loading from it wins.
        let name = info.name.unwrap_or_else(|| cf_string(class_info::UNTITLED));
        let preset_changed = self.with_host(|host| {
            let changed = crate::quirks::restore_changes_preset(
                host.preset_number,
                &host.preset_name.to_string(),
                &name.to_string(),
            );
            host.preset_number = -1;
            host.preset_name = name;
            changed
        });
        let status = self.load_state(info.bytes);
        // After the load, as `AUBase::RestoreState` does it, and only for a new preset
        // (`quirks::restore_changes_preset`).
        if preset_changed {
            self.property_changed(kAudioUnitProperty_PresentPreset, kAudioUnitScope_Global, 0);
        }
        status
    }

    /// Hands a state's bytes to the plugin. `[host lock]`
    fn load_state(&self, bytes: Vec<u8>) -> OSStatus {
        self.values_synced.store(false, Ordering::Release);
        match self.engine.restore_state(bytes) {
            Restore::Nothing => return NO_ERR,
            Restore::Reentered | Restore::Failed => return kAudioUnitErr_InvalidPropertyValue,
            Restore::Loaded => {}
        }
        // The cached values are read again unless the plugin already reported them. None is
        // announced: the host that set `ClassInfo` reads them back itself
        // (`quirks::quiet_host_restore`).
        if !self.values_synced.swap(false, Ordering::AcqRel) {
            self.engine.sync_values(self);
        }
        NO_ERR
    }

    // Presets.

    /// `FactoryPresets`: an array of `AUPreset` pointers into the instance's own list, in
    /// the plugin's order (a host stores the number).
    pub(crate) fn factory_presets(&self) -> Result<CFRetained<CFMutableArray>, OSStatus> {
        if !self.engine.has_factory_presets() {
            return Err(kAudioUnitErr_InvalidProperty);
        }
        // SAFETY: no callbacks: the values are pointers into `preset_structs`, which lives
        // as long as the instance.
        let array = unsafe {
            CFMutableArray::new(None, self.engine.presets.len() as isize, std::ptr::null())
        }
        .ok_or(MEM_FULL_ERR)?;
        for preset in self.preset_structs.iter() {
            // SAFETY: a pointer the array only stores.
            unsafe {
                CFMutableArray::append_value(Some(&array), (preset as *const AUPreset).cast())
            };
        }
        Ok(array)
    }

    /// The host picked factory preset `number` (`PresentPreset`).
    pub(crate) fn load_factory_preset(&self, number: i32) -> OSStatus {
        let Some((index, _)) = self.engine.load_factory_preset(number as isize) else {
            return kAudioUnitErr_InvalidPropertyValue;
        };
        self.set_factory_preset(index);
        NO_ERR
    }

    pub(crate) fn set_factory_preset(&self, index: usize) {
        if let Some(name) = self.preset_names.get(index) {
            self.with_host(|host| {
                host.preset_number = index as i32;
                host.preset_name = name.clone();
            });
        }
    }

    /// The plugin loaded a preset itself (its own editor): the host's present preset
    /// follows, when it's a factory preset.
    pub(crate) fn plugin_loaded_preset(&self, load_key: &str) {
        let Some(index) = self.engine.factory_preset_index(load_key) else {
            return;
        };
        let _host = self.enter();
        self.set_factory_preset(index);
        self.property_changed(kAudioUnitProperty_PresentPreset, kAudioUnitScope_Global, 0);
    }
}
