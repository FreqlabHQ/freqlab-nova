//! The state interface: the core's state bytes as one `atom:Chunk` property
//! (`<plugin URI>#state`), the same bytes every other format saves, so a state moves
//! between formats.
//!
//! The host saves the control ports itself as well. Whichever order a host applies the
//! two in, the restored state stands: each parameter the state changed takes the host's
//! port value at the next `run` without passing it to the plugin (`controls`).
//!
//! A mirrored user preset (`user_presets`) holds no state, only its file's name
//! (`<plugin URI>#user-preset`): restoring it has the plugin load the file.

use std::ffi::c_void;

use nova_format_runtime::MAX_STATE_BYTES;
use nova_lv2_sys::ffi::{
    Feature, Handle, RetrieveFunction, STATE_ERR_BAD_TYPE, STATE_ERR_UNKNOWN, STATE_POD_PORTABLE,
    STATE_SUCCESS, StateInterface, StateStatus, StoreFunction,
};
use nova_plugin_api::{State, StateSaveOutcome};

use crate::controls::Values;
use crate::guard;
use crate::instance::Instance;

/// What `extension_data` answers for `state:interface`.
pub(crate) static INTERFACE: StateInterface = StateInterface {
    save: Some(save),
    restore: Some(restore),
};

/// # Safety
///
/// `handle` must be null or a live handle `instantiate` returned.
unsafe fn instance<'a>(handle: Handle) -> Option<&'a Instance> {
    // SAFETY: the caller's contract.
    unsafe { handle.cast::<Instance>().cast_const().as_ref() }
}

unsafe extern "C" fn save(
    handle: Handle,
    store: StoreFunction,
    store_handle: *mut c_void,
    _flags: u32,
    _features: *const *const Feature,
) -> StateStatus {
    guard("lv2 state save", STATE_ERR_UNKNOWN, || {
        // SAFETY: the host's live handle.
        let Some(instance) = (unsafe { instance(handle) }) else {
            return STATE_ERR_UNKNOWN;
        };
        let Some(state) = &instance.caps.state else {
            return STATE_SUCCESS;
        };
        let prepared = match state.save_state() {
            Ok(prepared) => prepared,
            Err(error) => {
                log::warn!("lv2: the plugin's state couldn't be saved: {error}");
                return STATE_ERR_UNKNOWN;
            }
        };
        let bytes = &prepared.state.bytes;
        // SAFETY: the host's store function with its own handle, and the bytes, which
        // live until it returns (the host copies them).
        let stored = unsafe {
            store(
                store_handle,
                instance.urids.state_key,
                bytes.as_ptr().cast(),
                bytes.len(),
                instance.urids.chunk,
                STATE_POD_PORTABLE,
            )
        };
        let outcome = if stored == STATE_SUCCESS {
            StateSaveOutcome::Written
        } else {
            log::warn!("lv2: the host refused the state ({stored})");
            StateSaveOutcome::StreamWriteFailed
        };
        if let Some(completion) = prepared.completion {
            completion.complete(outcome);
        }
        stored
    })
}

/// Restores a mirrored user preset by loading the file it names; nothing for a state that
/// names none (a preset of port values only).
///
/// # Safety
///
/// `retrieve` and `retrieve_handle` are the host's, valid for the restore.
unsafe fn restore_user_preset(
    instance: &Instance,
    retrieve: RetrieveFunction,
    retrieve_handle: *mut c_void,
) -> StateStatus {
    let (mut size, mut kind, mut flags) = (0usize, 0u32, 0u32);
    // SAFETY: the caller's contract; the out-parameters are live locals.
    let value = unsafe {
        retrieve(
            retrieve_handle,
            instance.urids.user_preset_key,
            &mut size,
            &mut kind,
            &mut flags,
        )
    };
    if value.is_null() {
        return STATE_SUCCESS;
    }
    if kind != instance.urids.string {
        log::warn!("lv2: the user preset property isn't a string; ignored");
        return STATE_ERR_BAD_TYPE;
    }
    // SAFETY: the host's value of `size` bytes, valid until the restore returns.
    let bytes = unsafe { std::slice::from_raw_parts(value.cast::<u8>(), size) };
    let name = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
    let Some(loader) = &instance.caps.preset_load else {
        return STATE_ERR_UNKNOWN;
    };
    let presets = loader.user_presets();
    let Some(preset) = std::str::from_utf8(name)
        .ok()
        .and_then(|name| nova_format_runtime::user_presets::user_preset_by_file(&presets, name))
    else {
        log::warn!(
            "lv2: no user preset {:?} to load",
            String::from_utf8_lossy(name)
        );
        return STATE_ERR_UNKNOWN;
    };
    let Some(path) = preset.path.to_str() else {
        return STATE_ERR_UNKNOWN;
    };
    let params = instance.caps.params.as_ref();
    let before = Values::of(params, &instance.map);
    match loader.load_preset(Some(path), "") {
        Ok(()) => {
            let after = Values::of(params, &instance.map);
            instance.lock_proc().controls.restored(&before, &after);
            STATE_SUCCESS
        }
        Err(error) => {
            log::warn!("lv2: {path} wasn't loaded: {error}");
            STATE_ERR_UNKNOWN
        }
    }
}

unsafe extern "C" fn restore(
    handle: Handle,
    retrieve: RetrieveFunction,
    retrieve_handle: *mut c_void,
    _flags: u32,
    _features: *const *const Feature,
) -> StateStatus {
    guard("lv2 state restore", STATE_ERR_UNKNOWN, || {
        // SAFETY: the host's live handle.
        let Some(instance) = (unsafe { instance(handle) }) else {
            return STATE_ERR_UNKNOWN;
        };
        let Some(state) = &instance.caps.state else {
            return STATE_SUCCESS;
        };
        let (mut size, mut kind, mut flags) = (0usize, 0u32, 0u32);
        // SAFETY: the host's retrieve function with its own handle; the out-parameters
        // are live locals.
        let value = unsafe {
            retrieve(
                retrieve_handle,
                instance.urids.state_key,
                &mut size,
                &mut kind,
                &mut flags,
            )
        };
        if value.is_null() {
            // SAFETY: the host's retrieve function and handle, as above.
            return unsafe { restore_user_preset(instance, retrieve, retrieve_handle) };
        }
        if kind != instance.urids.chunk {
            log::warn!("lv2: the state property isn't a chunk; ignored");
            return STATE_ERR_BAD_TYPE;
        }
        if size > MAX_STATE_BYTES {
            log::warn!("lv2: a state of {size} bytes is refused");
            return STATE_ERR_UNKNOWN;
        }
        // SAFETY: the host's value of `size` bytes, valid until the restore returns.
        let bytes = unsafe { std::slice::from_raw_parts(value.cast::<u8>(), size) }.to_vec();
        let params = instance.caps.params.as_ref();
        let before = Values::of(params, &instance.map);
        match state.restore_state(State { bytes }) {
            Ok(()) => {
                let after = Values::of(params, &instance.map);
                instance.lock_proc().controls.restored(&before, &after);
                STATE_SUCCESS
            }
            Err(error) => {
                log::warn!("lv2: the plugin refused the state: {error}");
                STATE_ERR_UNKNOWN
            }
        }
    })
}
