//! `fullState` (sessions, and through `fullStateForDocument`, which the base class answers
//! from it, documents) and presets: the factory presets in the plugin's order, the present
//! preset, and user presets: those the host saved, which the base class stores
//! (`supportsUserPresets`), then the plugin's own, by the numbers
//! `nova_au_common::engine::user_preset_number` gives them.
//!
//! The state is the AU v2 build's `ClassInfo` dictionary (`nova_au_common::class_info`), so
//! a session or `.aupreset` saved with either build loads in the other.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_au_common::cf::cf_string;
use nova_au_common::class_info::{self, ReadError};
use nova_au_common::engine::{Restore, user_preset_by_file, user_preset_number};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_audio_toolbox::AUAudioUnitPreset;
use objc2_core_foundation::{CFRetained, CFType};
use objc2_foundation::{NSArray, NSString};

use crate::unit::Unit;

/// Why a state was not restored.
#[derive(Debug)]
pub(crate) enum RestoreError {
    /// The dictionary isn't one of this unit's states.
    Unreadable(ReadError),
    /// Another restore is running further up this thread's stack.
    Reentered,
    /// The plugin refused the state's bytes.
    Refused,
}

impl std::fmt::Display for RestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(error) => write!(f, "not a state of this unit ({error:?})"),
            Self::Reentered => f.write_str("another restore is still running"),
            Self::Refused => f.write_str("the plugin refused it"),
        }
    }
}

impl Unit {
    /// The state dictionary, `None` when the plugin can't save. `[host lock]`
    pub(crate) fn full_state(
        &self,
    ) -> Option<
        CFRetained<
            objc2_core_foundation::CFMutableDictionary<objc2_core_foundation::CFString, CFType>,
        >,
    > {
        let bytes = self.engine.save_state(self).ok()?;
        let name = self.with_host(|host| {
            host.preset
                .as_ref()
                .map_or_else(|| class_info::UNTITLED.to_owned(), |(_, name)| name.clone())
        });
        Some(class_info::write(
            &self.description,
            &bytes,
            &cf_string(&name),
        ))
    }

    /// Restores a state dictionary, before or after allocation. `[host lock]`
    pub(crate) fn set_full_state(self: &Arc<Self>, object: &CFType) -> Result<(), RestoreError> {
        let info = class_info::read(object, &self.description).map_err(RestoreError::Unreadable)?;
        // The saved name is the present preset from here, as in the AU v2 build: a state
        // without one is "Untitled", not whatever preset was showing.
        let name = info
            .name
            .map_or_else(|| class_info::UNTITLED.to_owned(), |name| name.to_string());
        self.with_host(|host| host.preset = Some((-1, name)));
        if let Some(file) = info.preset_file {
            // An `.aupreset` that stands for one of the plugin's own presets.
            let presets = self.engine.user_presets();
            let preset = user_preset_by_file(&presets, &file).ok_or(RestoreError::Refused)?;
            if !self.engine.load_user_preset(preset) {
                return Err(RestoreError::Refused);
            }
            self.sync_values();
            return Ok(());
        }
        match self.engine.restore_state(info.bytes) {
            Restore::Nothing => Ok(()),
            Restore::Loaded => {
                self.sync_values();
                Ok(())
            }
            Restore::Reentered => Err(RestoreError::Reentered),
            Restore::Failed => Err(RestoreError::Refused),
        }
    }

    /// Reads every value from the plugin again (after a state or a preset load), so the
    /// tree's observers see them. Hosts hear through `allParameterValues`.
    pub(crate) fn sync_values(&self) {
        self.engine.sync_values(self);
        self.requests.values_changed.store(true, Ordering::Release);
    }

    /// `factoryPresets`: the plugin's, when it can load them, numbered in its order.
    pub(crate) fn factory_presets(&self) -> Retained<NSArray<AUAudioUnitPreset>> {
        let presets: Vec<Retained<AUAudioUnitPreset>> = if self.engine.has_factory_presets() {
            self.engine
                .presets
                .iter()
                .enumerate()
                .map(|(index, preset)| make_preset(index as isize, &preset.name.to_string_lossy()))
                .collect()
        } else {
            Vec::new()
        };
        NSArray::from_retained_slice(&presets)
    }

    /// `currentPreset`.
    pub(crate) fn current_preset(&self) -> Option<Retained<AUAudioUnitPreset>> {
        self.with_host(|host| host.preset.clone())
            .map(|(number, name)| make_preset(number, &name))
    }

    /// The host picked factory preset `number`; true when the plugin loaded it.
    pub(crate) fn load_factory_preset(&self, number: isize) -> bool {
        let Some((_, preset)) = self.engine.load_factory_preset(number) else {
            return false;
        };
        self.with_host(|host| {
            host.preset = Some((number, preset.name.to_string_lossy().into_owned()))
        });
        self.sync_values();
        true
    }

    /// `userPresets`: those the base class keeps (`kept`), then the plugin's own.
    pub(crate) fn user_presets(
        &self,
        kept: Option<&NSArray<AUAudioUnitPreset>>,
    ) -> Retained<NSArray<AUAudioUnitPreset>> {
        let mut presets = kept.map(NSArray::to_vec).unwrap_or_default();
        presets.extend(
            self.engine
                .user_presets()
                .iter()
                .map(|preset| make_preset(user_preset_number(preset), &preset.name)),
        );
        NSArray::from_retained_slice(&presets)
    }

    /// The host picked one of the plugin's own user presets (by number and name): true
    /// when it was one and the plugin loaded it, which makes it the present one.
    pub(crate) fn load_plugin_user_preset(&self, number: isize, name: &str) -> bool {
        let presets = self.engine.user_presets();
        let Some(preset) = presets
            .iter()
            .find(|preset| user_preset_number(preset) == number && preset.name == name)
        else {
            return false;
        };
        if !self.engine.load_user_preset(preset) {
            return false;
        }
        self.with_host(|host| host.preset = Some((number, name.to_owned())));
        self.sync_values();
        true
    }

    /// The host picked a user preset: its state, which the base class kept, is loaded and the
    /// preset is the present one.
    pub(crate) fn load_user_preset(
        self: &Arc<Self>,
        number: isize,
        name: String,
        state: &CFType,
    ) -> bool {
        if self.set_full_state(state).is_err() {
            return false;
        }
        self.with_host(|host| host.preset = Some((number, name)));
        true
    }

    /// The plugin loaded a preset itself (its own editor): the present preset follows when
    /// it is a factory preset.
    pub(crate) fn plugin_loaded_preset(&self, load_key: &str) {
        let Some(index) = self.engine.factory_preset_index(load_key) else {
            return;
        };
        let name = self.engine.presets[index]
            .name
            .to_string_lossy()
            .into_owned();
        self.with_host(|host| host.preset = Some((index as isize, name)));
        self.requests.preset_changed.store(true, Ordering::Release);
    }
}

fn make_preset(number: isize, name: &str) -> Retained<AUAudioUnitPreset> {
    // SAFETY: `AUAudioUnitPreset`'s `new` and its two property setters, on an object no
    // other thread has yet.
    unsafe {
        let preset = AUAudioUnitPreset::new();
        preset.setNumber(number);
        preset.setName(&NSString::from_str(name));
        preset
    }
}

/// The preset a host passes: its number and name.
///
/// # Safety
///
/// `preset` must be null or an `AUAudioUnitPreset`.
pub(crate) unsafe fn read_preset(preset: *mut AnyObject) -> Option<(isize, String)> {
    // SAFETY: guaranteed by the caller.
    let preset = unsafe { preset.as_ref() }?;
    // SAFETY: an `AUAudioUnitPreset`'s number and name; hosts may leave the name nil.
    let (number, name): (isize, *mut NSString) =
        unsafe { (msg_send![preset, number], msg_send![preset, name]) };
    // SAFETY: nil or the preset's string, for the call.
    let name = unsafe { name.as_ref() }.map_or_else(String::new, ToString::to_string);
    Some((number, name))
}
