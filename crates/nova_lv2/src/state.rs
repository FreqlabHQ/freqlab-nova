//! The state interface: the core's state bytes as one `atom:Chunk` property
//! (`<plugin URI>#state`), the same bytes every other format saves, so a state moves
//! between formats.
//!
//! The host saves the control ports itself as well. Whichever order a host applies the
//! two in, the restored state stands: a restore that carried Nova's property sets
//! [`Requests::rebase`](crate::instance::Requests::rebase), and the next `run` takes the
//! host's port values as they are instead of passing them to the plugin. A restore
//! without it (a preset of port values only) leaves the ports to count as the host's
//! changes.

use std::ffi::c_void;
use std::sync::atomic::Ordering;

use nova_format_runtime::MAX_STATE_BYTES;
use nova_lv2_sys::ffi::{
    Feature, Handle, RetrieveFunction, STATE_ERR_BAD_TYPE, STATE_ERR_UNKNOWN, STATE_POD_PORTABLE,
    STATE_SUCCESS, StateInterface, StateStatus, StoreFunction,
};
use nova_plugin_api::{State, StateSaveOutcome};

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
        // Ports the host moved since the plugin last ran belong in the state.
        instance.apply_inactive_controls();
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
            // Not a state of Nova's (a preset of port values only): nothing to restore.
            return STATE_SUCCESS;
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
        match state.restore_state(State { bytes }) {
            Ok(()) => {
                instance.requests.rebase.store(true, Ordering::Release);
                STATE_SUCCESS
            }
            Err(error) => {
                log::warn!("lv2: the plugin refused the state: {error}");
                STATE_ERR_UNKNOWN
            }
        }
    })
}
