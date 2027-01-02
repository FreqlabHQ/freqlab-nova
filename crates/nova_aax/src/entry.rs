//! The binary's ACF entry points and the process-wide state behind them: the plug-in
//! entry's runtime, what the host accepted while the effects were described, and the
//! create procedures `export_aax_entry!` generates.

use std::ffi::c_void;

use nova_format_runtime::EntryRuntime;
use nova_plugin_api::{AaxDescriptor, PluginDescriptor, PluginEntry, PluginFactory};
use parking_lot::Mutex;

use crate::com::{ComObject, guard};
use crate::sys::{
    AAX_SDK_CURRENT_REVISION, AAX_SDK_VERSION, AAX_SUCCESS, ACF_E_NOTIMPL, ACF_E_POINTER,
    ACF_E_UNEXPECTED, ACF_FALSE, ACF_OK, ACFRESULT, acfUInt32, acfUInt64,
};

/// A create procedure the host calls with no arguments.
pub type CreateProc = extern "C" fn() -> *mut c_void;

/// A plug-in binary's AAX entry, wrapping its core entry. `export_aax_entry!` makes the
/// one static each binary has.
pub struct AaxEntry {
    runtime: EntryRuntime,
    pub(crate) create_data_model: CreateProc,
    pub(crate) create_gui: CreateProc,
    /// Per component the describe phase registered: how many of its aux output stems the
    /// host accepted.
    accepted_aux: Mutex<Vec<AcceptedAux>>,
}

impl std::fmt::Debug for AaxEntry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("AaxEntry").finish_non_exhaustive()
    }
}

/// The aux output stems a host accepted for one component.
struct AcceptedAux {
    plugin_id: &'static str,
    stem_index: u32,
    count: usize,
}

impl AaxEntry {
    /// The AAX entry for the plug-in entry `entry`, with the create procedures the
    /// describe phase registers for the data model and the GUI.
    pub const fn new(
        entry: &'static dyn PluginEntry,
        create_data_model: CreateProc,
        create_gui: CreateProc,
    ) -> Self {
        Self {
            runtime: EntryRuntime::new(entry, "aax"),
            create_data_model,
            create_gui,
            accepted_aux: Mutex::new(Vec::new()),
        }
    }

    /// Initialises the plug-in entry once, whichever call comes first.
    fn ensure_initialized(&self) -> bool {
        self.runtime.ensure_initialized(None)
    }

    pub(crate) fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
        self.runtime.entry().plugin_factory()
    }

    /// Every plug-in of the binary that describes AAX.
    pub(crate) fn aax_plugins(&self) -> Vec<(PluginDescriptor, AaxDescriptor)> {
        let Some(factory) = self.plugin_factory() else {
            return Vec::new();
        };
        (0..factory.plugin_count())
            .filter_map(|index| factory.plugin_descriptor(index))
            .filter_map(|descriptor| descriptor.aax.map(|aax| (descriptor, aax)))
            .collect()
    }

    /// The plug-in whose effect ID (its plug-in ID) is `effect_id`.
    pub(crate) fn find(&self, effect_id: &str) -> Option<(PluginDescriptor, AaxDescriptor)> {
        self.aax_plugins()
            .into_iter()
            .find(|(descriptor, _)| descriptor.id == effect_id)
    }

    pub(crate) fn has_editor(&self, plugin_id: &str) -> bool {
        self.runtime.entry().editor_size(plugin_id).is_some()
    }

    /// Records how many aux output stems the host accepted for the component of
    /// `plugin_id`'s stem configuration `stem_index` (the latest describe wins).
    pub(crate) fn set_accepted_aux(&self, plugin_id: &'static str, stem_index: u32, count: usize) {
        let mut accepted = self.accepted_aux.lock();
        accepted.retain(|entry| !(entry.plugin_id == plugin_id && entry.stem_index == stem_index));
        accepted.push(AcceptedAux {
            plugin_id,
            stem_index,
            count,
        });
    }

    /// The aux output stems the host accepted for that component: the host's output
    /// array has channels for these and no others. 0 for a component that was never
    /// described.
    pub(crate) fn accepted_aux(&self, plugin_id: &str, stem_index: u32) -> usize {
        self.accepted_aux
            .lock()
            .iter()
            .find(|entry| entry.plugin_id == plugin_id && entry.stem_index == stem_index)
            .map_or(0, |entry| entry.count)
    }

    pub(crate) fn retain_instance(&self) {
        self.runtime.retain_instance();
    }

    pub(crate) fn release_instance(&self) {
        self.runtime.release_instance();
    }
}

/// `ACFRegisterPlugin`: describes every effect of the binary.
///
/// # Safety
///
/// `host` is the host's live unknown and `definition` a writable out pointer (or null).
pub unsafe fn register_plugin(
    entry: &'static AaxEntry,
    host: *mut c_void,
    definition: *mut *mut c_void,
) -> ACFRESULT {
    guard("aax ACFRegisterPlugin", ACF_E_UNEXPECTED, || {
        if definition.is_null() || host.is_null() {
            return ACF_E_POINTER;
        }
        if !entry.ensure_initialized() {
            return ACF_E_UNEXPECTED;
        }
        // SAFETY: `host` is the host's live unknown (the caller's guarantee).
        match unsafe { crate::describe::register(entry, host) } {
            Ok(pointer) => {
                // SAFETY: the host's out pointer, checked above.
                unsafe { *definition = pointer };
                ACF_OK
            }
            Err(error) => {
                log::warn!("aax: describing the plug-in failed: {error}");
                ACF_E_UNEXPECTED
            }
        }
    })
}

/// `ACFRegisterComponent`: AAX registers everything through `ACFRegisterPlugin`.
///
/// # Safety
///
/// `definition` is a writable out pointer or null.
pub unsafe fn register_component(
    _host: *mut c_void,
    _index: acfUInt32,
    definition: *mut *mut c_void,
) -> ACFRESULT {
    if !definition.is_null() {
        // SAFETY: the host's out pointer.
        unsafe { *definition = std::ptr::null_mut() };
    }
    ACF_OK
}

/// `ACFGetClassFactory`: AAX creates objects through the create procedures instead.
///
/// # Safety
///
/// `factory` is a writable out pointer or null.
pub unsafe fn get_class_factory(
    _host: *mut c_void,
    _class_id: *const c_void,
    _interface_id: *const c_void,
    factory: *mut *mut c_void,
) -> ACFRESULT {
    if !factory.is_null() {
        // SAFETY: the host's out pointer.
        unsafe { *factory = std::ptr::null_mut() };
    }
    ACF_E_NOTIMPL
}

/// `ACFCanUnloadNow`: `ACF_OK` when no object of this binary is alive, so the host may
/// unload it, `ACF_FALSE` while any is.
pub fn can_unload_now(_host: *mut c_void) -> ACFRESULT {
    unload_answer(crate::com::live_objects())
}

fn unload_answer(live: u32) -> ACFRESULT {
    if live == 0 { ACF_OK } else { ACF_FALSE }
}

/// `ACFStartup`.
pub fn startup(entry: &'static AaxEntry, _host: *mut c_void) -> ACFRESULT {
    guard("aax ACFStartup", ACF_E_UNEXPECTED, || {
        if entry.ensure_initialized() {
            ACF_OK
        } else {
            ACF_E_UNEXPECTED
        }
    })
}

/// `ACFShutdown`.
pub fn shutdown(entry: &'static AaxEntry, _host: *mut c_void) -> ACFRESULT {
    guard("aax ACFShutdown", ACF_E_UNEXPECTED, || {
        // Deferred to the last instance's release if the host shuts down with some alive.
        entry.runtime.deinitialize();
        ACF_OK
    })
}

/// `ACFGetSDKVersion`: the SDK version the bindings were generated from, in the upper 32
/// bits, and its revision in the lower.
///
/// # Safety
///
/// `version` is a writable out pointer or null.
pub unsafe fn sdk_version(version: *mut acfUInt64) -> ACFRESULT {
    if version.is_null() {
        return ACF_E_POINTER;
    }
    let value =
        (acfUInt64::from(AAX_SDK_VERSION) << 32) | acfUInt64::from(AAX_SDK_CURRENT_REVISION);
    // SAFETY: the host's out pointer, checked above.
    unsafe { *version = value };
    // The AAX result family, as the entry point is declared.
    AAX_SUCCESS
}

/// The data model's create procedure.
pub fn create_data_model(entry: &'static AaxEntry) -> *mut c_void {
    guard("aax create the data model", std::ptr::null_mut(), || {
        if !entry.ensure_initialized() {
            return std::ptr::null_mut();
        }
        ComObject::create(crate::data_model::DataModel::new(entry))
    })
}

/// The GUI's create procedure.
pub fn create_gui(entry: &'static AaxEntry) -> *mut c_void {
    guard("aax create the GUI", std::ptr::null_mut(), || {
        if !entry.ensure_initialized() {
            return std::ptr::null_mut();
        }
        ComObject::create(crate::gui::Gui::new())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_may_unload_only_when_nothing_is_alive() {
        assert_eq!(unload_answer(0), ACF_OK);
        // A count is neither answer: a host reading it strictly would unload too early.
        assert_eq!(unload_answer(1), ACF_FALSE);
        assert_eq!(unload_answer(3), ACF_FALSE);
    }
}
