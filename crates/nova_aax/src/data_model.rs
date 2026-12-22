//! The data model (`AAX_IACFEffectParameters` up to `_V4`): parameters through the
//! automation handshake, chunks for state, the compare light, notifications, response
//! curves, and the private data that points the algorithm at the instance.
//!
//! Parameter semantics are the AAX Library's, which hosts are written against: the host
//! owns automated values, so a change asked of the data model
//! (`SetParameterNormalizedValue`) is posted to the host as a touch, a set request and a
//! release, and only the host's answer (`UpdateParameterNormalizedValue`) changes the
//! value, which then goes to the plug-in and back to the host as the current value.
//!
//! Every method runs inside the panic guard, except the few that only return a constant.
//!
//! # The vtable contract
//!
//! The methods here are installed in [`VTBL`] and only ever called through it, so `this`
//! is a live data model, and the host passes every other pointer as the interface defines
//! it: null, or valid for the call (a NUL-terminated ID, an out parameter to write, a
//! string object, a chunk). The `SAFETY` comments below refer to this as the vtable
//! contract and name anything beyond it where it is relied on.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use parking_lot::Mutex;

use crate::algorithm::{InstanceSlot, field};
use crate::com::{
    ComClass, ComObject, add_ref, guard_result, query_interface, release, same_iid, write_out,
};
use crate::entry::AaxEntry;
use crate::instance::Instance;
use crate::params::{FULL_NAME_LENGTH, Param};
use crate::string;
use crate::sys::*;

mod chunks;
mod curves;

use chunks::{
    compare_active_chunk, get_chunk, get_chunk_id_from_index, get_chunk_size, get_number_of_chunks,
    set_chunk,
};
use curves::{get_curve_data, get_curve_data_display_range, get_curve_data_meter_ids};

/// The chunk holding the core's state bytes. Sessions saved by the wrapper backend's AAX
/// builds carry this ID, so it must not change.
pub(crate) const STATE_CHUNK_ID: AAX_CTypeID = u32::from_be_bytes(*b"clap");
const STATE_CHUNK_VERSION: i32 = 1;
const STATE_CHUNK_NAME: &[u8] = b"Nova state";

pub(crate) struct DataModel {
    entry: &'static AaxEntry,
    instance: Mutex<Option<Arc<Instance>>>,
}

impl DataModel {
    pub(crate) fn new(entry: &'static AaxEntry) -> Self {
        Self {
            entry,
            instance: Mutex::new(None),
        }
    }

    pub(crate) fn instance(&self) -> Option<Arc<Instance>> {
        self.instance.lock().clone()
    }
}

impl Drop for DataModel {
    fn drop(&mut self) {
        if let Some(instance) = self.instance.get_mut().take() {
            instance.destroy();
        }
    }
}

impl ComClass for DataModel {
    type Vtbl = AAX_IACFEffectParameters_V4Vtbl;

    fn vtbl() -> &'static Self::Vtbl {
        &VTBL
    }

    fn implements(iid: &acfIID) -> bool {
        [
            &IID_IAAXEffectParametersV1,
            &IID_IAAXEffectParametersV2,
            &IID_IAAXEffectParametersV3,
            &IID_IAAXEffectParametersV4,
        ]
        .into_iter()
        .any(|known| same_iid(iid, known))
    }
}

/// # Safety
///
/// `this` is the interface pointer of a live data model: the `this` a method of
/// [`VTBL`] was called with, since only data models carry that vtable.
unsafe fn model<'a>(this: *mut c_void) -> &'a DataModel {
    // SAFETY: the caller's guarantee.
    unsafe { ComObject::<DataModel>::data(this) }
}

/// Runs `body` with the instance, or reports an uninitialised data model.
///
/// # Safety
///
/// As [`model`].
unsafe fn with_instance(
    what: &str,
    this: *mut c_void,
    body: impl FnOnce(&Instance) -> AAX_Result,
) -> AAX_Result {
    guard_result(what, || {
        // SAFETY: the caller's guarantee.
        match unsafe { model(this) }.instance() {
            Some(instance) => body(&instance),
            None => AAX_ERROR_NOT_INITIALIZED,
        }
    })
}

/// Runs `body` with the parameter the host names.
///
/// # Safety
///
/// As [`model`], and `id` is null or a NUL-terminated string valid for the call.
unsafe fn with_param(
    what: &str,
    this: *mut c_void,
    id: AAX_CParamID,
    body: impl FnOnce(&Instance, &Param) -> AAX_Result,
) -> AAX_Result {
    // SAFETY: the caller's guarantees, for `this` and for `id`.
    unsafe {
        with_instance(what, this, |instance| {
            match instance.params.by_host_id(id) {
                Ok(param) => body(instance, param),
                Err(error) => error,
            }
        })
    }
}

/// [`with_param`] for a call that carries a normalized value or step from the host. One
/// that isn't finite is refused: `clamp` keeps NaN, which would be stored, sent to the
/// plug-in and posted back to the host.
///
/// # Safety
///
/// As [`with_param`].
unsafe fn with_param_value(
    what: &str,
    this: *mut c_void,
    id: AAX_CParamID,
    value: f64,
    body: impl FnOnce(&Instance, &Param) -> AAX_Result,
) -> AAX_Result {
    if !value.is_finite() {
        return AAX_ERROR_INVALID_ARGUMENT;
    }
    // SAFETY: the caller's guarantees.
    unsafe { with_param(what, this, id, body) }
}

/// # Safety
///
/// `out` is null or a live `AAX_IString`.
unsafe fn write_string(out: *mut AAX_IString, text: &str) -> AAX_Result {
    // SAFETY: the caller's guarantee.
    if unsafe { string::write(out, text) } {
        AAX_SUCCESS
    } else {
        AAX_ERROR_NULL_ARGUMENT
    }
}

unsafe extern "system" fn initialize(
    this: *mut c_void,
    controller: *mut IACFUnknown,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        guard_result("aax Initialize", || {
            let model = model(this);
            // A second `Initialize` would replace an instance the algorithm's contexts
            // still point at, without destroying it.
            if model.instance.lock().is_some() {
                log::warn!("aax: Initialize on a data model that is already initialised");
                return ACF_E_UNEXPECTED;
            }
            match Instance::create(model.entry, controller.cast()) {
                Ok(instance) => {
                    *model.instance.lock() = Some(instance);
                    AAX_SUCCESS
                }
                Err(error) => {
                    log::warn!("aax: initialising the data model failed: {error}");
                    AAX_ERROR_NOT_INITIALIZED
                }
            }
        })
    }
}

unsafe extern "system" fn uninitialize(this: *mut c_void) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        guard_result("aax Uninitialize", || {
            // Taken first, so the lock is free while the plug-in and the host are called.
            let instance = model(this).instance.lock().take();
            if let Some(instance) = instance {
                instance.destroy();
            }
            AAX_SUCCESS
        })
    }
}

unsafe extern "system" fn notification_received(
    this: *mut c_void,
    kind: AAX_CTypeID,
    data: *const c_void,
    size: u32,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs): `data` is null or `size` bytes of the
    // notification's own type.
    unsafe {
        with_instance("aax NotificationReceived", this, |instance| {
            match kind {
                // Sent because the describe phase asks to observe the transport.
                AAX_eNotificationEvent_TransportStateChanged => {
                    if let Some(recording) = transport_recording(data, size) {
                        instance.recording.store(recording, Ordering::Relaxed);
                    }
                }
                AAX_eNotificationEvent_EnteringOfflineMode => instance.set_offline(true),
                AAX_eNotificationEvent_ExitingOfflineMode => instance.set_offline(false),
                AAX_eNotificationEvent_TrackNameChanged => {
                    // This notification's data is the name, as an `AAX_IString`.
                    if let Some(name) = string::read(data.cast()) {
                        instance.set_track_name(name);
                    }
                }
                _ => {}
            }
            AAX_SUCCESS
        })
    }
}

/// Whether the host is recording, from a transport notification's payload; `None` for a
/// payload too short to say.
///
/// # Safety
///
/// `data` is null or readable for `size` bytes.
unsafe fn transport_recording(data: *const c_void, size: u32) -> Option<bool> {
    if data.is_null() || (size as usize) < size_of::<AAX_TransportStateInfo_V1>() {
        return None;
    }
    // SAFETY: not null and long enough (checked above); the host's alignment is not
    // relied on.
    let info = unsafe { data.cast::<AAX_TransportStateInfo_V1>().read_unaligned() };
    Some(info.mIsRecording != 0)
}

unsafe extern "system" fn get_number_of_parameters(this: *mut c_void, out: *mut i32) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_instance("aax GetNumberOfParameters", this, |instance| {
            write_out(out, instance.params.len() as i32)
        })
    }
}

unsafe extern "system" fn get_master_bypass_parameter(
    this: *mut c_void,
    out: *mut AAX_IString,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_instance("aax GetMasterBypassParameter", this, |instance| {
            write_string(out, &instance.params.bypass().aax_id)
        })
    }
}

unsafe extern "system" fn get_parameter_is_automatable(
    this: *mut c_void,
    id: AAX_CParamID,
    out: *mut AAX_CBoolean,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param("aax GetParameterIsAutomatable", this, id, |_, param| {
            write_out(out, AAX_CBoolean::from(param.is_automatable()))
        })
    }
}

unsafe extern "system" fn get_parameter_number_of_steps(
    this: *mut c_void,
    id: AAX_CParamID,
    out: *mut i32,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param("aax GetParameterNumberOfSteps", this, id, |_, param| {
            write_out(out, param.steps())
        })
    }
}

unsafe extern "system" fn get_parameter_name(
    this: *mut c_void,
    id: AAX_CParamID,
    out: *mut AAX_IString,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param("aax GetParameterName", this, id, |instance, param| {
            write_string(
                out,
                &param.name(instance.caps.params.as_ref(), FULL_NAME_LENGTH),
            )
        })
    }
}

unsafe extern "system" fn get_parameter_name_of_length(
    this: *mut c_void,
    id: AAX_CParamID,
    out: *mut AAX_IString,
    length: i32,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param(
            "aax GetParameterNameOfLength",
            this,
            id,
            |instance, param| {
                let length = usize::try_from(length).unwrap_or(0);
                write_string(out, &param.name(instance.caps.params.as_ref(), length))
            },
        )
    }
}

unsafe extern "system" fn get_parameter_default_normalized_value(
    this: *mut c_void,
    id: AAX_CParamID,
    out: *mut f64,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param(
            "aax GetParameterDefaultNormalizedValue",
            this,
            id,
            |_, param| write_out(out, param.default_normalized()),
        )
    }
}

unsafe extern "system" fn set_parameter_default_normalized_value(
    this: *mut c_void,
    id: AAX_CParamID,
    _value: f64,
) -> AAX_Result {
    // The default is the plug-in's, from plugin.toml; the host can't move it.
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param(
            "aax SetParameterDefaultNormalizedValue",
            this,
            id,
            |_, _| AAX_ERROR_UNIMPLEMENTED,
        )
    }
}

unsafe extern "system" fn get_parameter_type(
    this: *mut c_void,
    id: AAX_CParamID,
    out: *mut AAX_EParameterType,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param("aax GetParameterType", this, id, |_, param| {
            let kind = if param.is_stepped() {
                AAX_eParameterType_Discrete
            } else {
                AAX_eParameterType_Continuous
            };
            write_out(out, kind)
        })
    }
}

unsafe extern "system" fn get_parameter_orientation(
    this: *mut c_void,
    id: AAX_CParamID,
    out: *mut AAX_EParameterOrientation,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param("aax GetParameterOrientation", this, id, |_, param| {
            let inverted = param
                .info
                .as_ref()
                .is_some_and(|info| info.flags.is_inverted);
            // An inverted parameter is drawn maximum to minimum.
            let orientation = if inverted {
                AAX_eParameterOrientation_RightMinLeftMax
                    | AAX_eParameterOrientation_TopMinBottomMax
                    | AAX_eParameterOrientation_RotarySingleDotMode
                    | AAX_eParameterOrientation_RotaryRightMinLeftMax
            } else {
                AAX_eParameterOrientation_LeftMinRightMax
                    | AAX_eParameterOrientation_BottomMinTopMax
                    | AAX_eParameterOrientation_RotarySingleDotMode
                    | AAX_eParameterOrientation_RotaryLeftMinRightMax
            };
            write_out(out, orientation as AAX_EParameterOrientation)
        })
    }
}

unsafe extern "system" fn get_parameter(
    _this: *mut c_void,
    _id: AAX_CParamID,
    out: *mut *mut AAX_IParameter,
) -> AAX_Result {
    // `AAX_IParameter` is the AAX Library's own class; Nova has none to hand out.
    // A null out pointer has nothing to clear; the answer is the same.
    // SAFETY: the vtable contract (module docs).
    let _ = unsafe { write_out(out, std::ptr::null_mut()) };
    AAX_ERROR_UNIMPLEMENTED
}

unsafe extern "system" fn get_parameter_index(
    this: *mut c_void,
    id: AAX_CParamID,
    out: *mut i32,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_instance(
            "aax GetParameterIndex",
            this,
            |instance| match crate::params::host_id(id).map(|id| instance.params.index_of(id)) {
                Ok(Some(index)) => write_out(out, index as i32),
                Ok(None) => AAX_ERROR_INVALID_PARAMETER_ID,
                Err(error) => error,
            },
        )
    }
}

unsafe extern "system" fn get_parameter_id_from_index(
    this: *mut c_void,
    index: i32,
    out: *mut AAX_IString,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_instance(
            "aax GetParameterIDFromIndex",
            this,
            |instance| match usize::try_from(index)
                .ok()
                .and_then(|index| instance.params.get(index))
            {
                Some(param) => write_string(out, &param.aax_id),
                None => AAX_ERROR_INVALID_PARAMETER_INDEX,
            },
        )
    }
}

unsafe extern "system" fn get_parameter_value_info(
    _this: *mut c_void,
    _id: AAX_CParamID,
    _selector: i32,
    _out: *mut i32,
) -> AAX_Result {
    AAX_ERROR_UNIMPLEMENTED
}

unsafe extern "system" fn get_parameter_value_from_string(
    this: *mut c_void,
    id: AAX_CParamID,
    out: *mut f64,
    text: *const AAX_IString,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param(
            "aax GetParameterValueFromString",
            this,
            id,
            |instance, param| {
                let Some(text) = string::read(text) else {
                    return AAX_ERROR_NULL_ARGUMENT;
                };
                match instance.text_value(param, &text) {
                    Some(value) => write_out(out, value),
                    None => AAX_ERROR_INVALID_STRING_CONVERSION,
                }
            },
        )
    }
}

unsafe extern "system" fn get_parameter_string_from_value(
    this: *mut c_void,
    id: AAX_CParamID,
    value: f64,
    out: *mut AAX_IString,
    max_length: i32,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param_value(
            "aax GetParameterStringFromValue",
            this,
            id,
            value,
            |instance, param| match instance.value_text(param, value) {
                Some(text) => write_string(out, &fit(&text, max_length)),
                None => AAX_ERROR_INVALID_STRING_CONVERSION,
            },
        )
    }
}

unsafe extern "system" fn get_parameter_value_string(
    this: *mut c_void,
    id: AAX_CParamID,
    out: *mut AAX_IString,
    max_length: i32,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param(
            "aax GetParameterValueString",
            this,
            id,
            |instance, param| match instance.value_text(param, param.normalized()) {
                Some(text) => write_string(out, &fit(&text, max_length)),
                None => AAX_ERROR_INVALID_STRING_CONVERSION,
            },
        )
    }
}

/// `text` cut to the `max_length` characters the host has room for (all of it for a
/// length of 0 or less).
fn fit(text: &str, max_length: i32) -> String {
    match usize::try_from(max_length) {
        Ok(length) if length > 0 => text.chars().take(length).collect(),
        _ => text.to_string(),
    }
}

unsafe extern "system" fn get_parameter_normalized_value(
    this: *mut c_void,
    id: AAX_CParamID,
    out: *mut f64,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param("aax GetParameterNormalizedValue", this, id, |_, param| {
            write_out(out, param.normalized())
        })
    }
}

unsafe extern "system" fn set_parameter_normalized_value(
    this: *mut c_void,
    id: AAX_CParamID,
    value: f64,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param_value(
            "aax SetParameterNormalizedValue",
            this,
            id,
            value,
            |instance, param| {
                instance.request_value(param, value);
                AAX_SUCCESS
            },
        )
    }
}

unsafe extern "system" fn set_parameter_normalized_relative(
    this: *mut c_void,
    id: AAX_CParamID,
    delta: f64,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param_value(
            "aax SetParameterNormalizedRelative",
            this,
            id,
            delta,
            |instance, param| {
                instance.request_value(param, param.normalized() + delta);
                AAX_SUCCESS
            },
        )
    }
}

unsafe extern "system" fn touch_parameter(this: *mut c_void, id: AAX_CParamID) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param("aax TouchParameter", this, id, |instance, param| {
            if let Some(automation) = &instance.automation {
                automation.touch(&param.aax_id);
            }
            AAX_SUCCESS
        })
    }
}

unsafe extern "system" fn release_parameter(this: *mut c_void, id: AAX_CParamID) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param("aax ReleaseParameter", this, id, |instance, param| {
            if let Some(automation) = &instance.automation {
                automation.release(&param.aax_id);
            }
            AAX_SUCCESS
        })
    }
}

unsafe extern "system" fn update_parameter_touch(
    this: *mut c_void,
    id: AAX_CParamID,
    _touched: AAX_CBoolean,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe { with_param("aax UpdateParameterTouch", this, id, |_, _| AAX_SUCCESS) }
}

unsafe extern "system" fn update_parameter_normalized_value(
    this: *mut c_void,
    id: AAX_CParamID,
    value: f64,
    _source: AAX_EUpdateSource,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param_value(
            "aax UpdateParameterNormalizedValue",
            this,
            id,
            value,
            |instance, param| {
                instance.update_from_host(param, value);
                AAX_SUCCESS
            },
        )
    }
}

unsafe extern "system" fn update_parameter_normalized_relative(
    this: *mut c_void,
    id: AAX_CParamID,
    delta: f64,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_param_value(
            "aax UpdateParameterNormalizedRelative",
            this,
            id,
            delta,
            |instance, param| {
                instance.update_from_host(param, param.normalized() + delta);
                AAX_SUCCESS
            },
        )
    }
}

unsafe extern "system" fn generate_coefficients(_this: *mut c_void) -> AAX_Result {
    // The algorithm reads everything from the instance: there are no packets to post.
    AAX_SUCCESS
}

unsafe extern "system" fn reset_field_data(
    this: *mut c_void,
    index: AAX_CFieldIndex,
    data: *mut c_void,
    size: u32,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs): `data` is the private-data block of
    // field `index`, `size` bytes long.
    unsafe {
        guard_result("aax ResetFieldData", || {
            if data.is_null() {
                return AAX_ERROR_NULL_ARGUMENT;
            }
            std::ptr::write_bytes(data.cast::<u8>(), 0, size as usize);
            if index == field::INSTANCE
                && size as usize >= std::mem::size_of::<InstanceSlot>()
                && let Some(instance) = model(this).instance()
            {
                // The block is the slot the component registered for the algorithm. The
                // data model keeps the instance alive while the host processes it.
                data.cast::<InstanceSlot>()
                    .write_unaligned(InstanceSlot(Arc::as_ptr(&instance)));
            }
            AAX_SUCCESS
        })
    }
}

unsafe extern "system" fn get_number_of_changes(this: *mut c_void, out: *mut i32) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_instance("aax GetNumberOfChanges", this, |instance| {
            write_out(
                out,
                instance.changes.load(std::sync::atomic::Ordering::Acquire),
            )
        })
    }
}

unsafe extern "system" fn timer_wakeup(this: *mut c_void) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_instance("aax TimerWakeup", this, |instance| {
            instance.idle();
            AAX_SUCCESS
        })
    }
}

unsafe extern "system" fn get_custom_data(
    _this: *mut c_void,
    _id: AAX_CTypeID,
    _size: u32,
    _data: *mut c_void,
    written: *mut u32,
) -> AAX_Result {
    // There is no custom data; a null out pointer has nothing to report either.
    // SAFETY: the vtable contract (module docs).
    let _ = unsafe { write_out(written, 0) };
    AAX_SUCCESS
}

unsafe extern "system" fn set_custom_data(
    _this: *mut c_void,
    _id: AAX_CTypeID,
    _size: u32,
    _data: *const c_void,
) -> AAX_Result {
    AAX_SUCCESS
}

unsafe extern "system" fn do_midi_transfers(_this: *mut c_void) -> AAX_Result {
    AAX_SUCCESS
}

unsafe extern "system" fn render_audio_hybrid(
    _this: *mut c_void,
    _info: *mut AAX_SHybridRenderInfo,
) -> AAX_Result {
    AAX_ERROR_UNIMPLEMENTED
}

unsafe extern "system" fn update_midi_nodes(
    _this: *mut c_void,
    _field: AAX_CFieldIndex,
    _packet: *mut AAX_CMidiPacket,
) -> AAX_Result {
    AAX_SUCCESS
}

unsafe extern "system" fn update_control_midi_nodes(
    _this: *mut c_void,
    _node: AAX_CTypeID,
    _packet: *mut AAX_CMidiPacket,
) -> AAX_Result {
    AAX_SUCCESS
}

unsafe extern "system" fn update_page_table(
    _this: *mut c_void,
    _kind: u32,
    _size: i32,
    _host: *mut IACFUnknown,
    _table: *mut IACFUnknown,
) -> AAX_Result {
    // The page table is the resource file the describe phase registered.
    AAX_SUCCESS
}

static VTBL: AAX_IACFEffectParameters_V4Vtbl = AAX_IACFEffectParameters_V4Vtbl {
    AddRef: add_ref::<DataModel>,
    CompareActiveChunk: compare_active_chunk,
    DoMIDITransfers: do_midi_transfers,
    GenerateCoefficients: generate_coefficients,
    GetChunk: get_chunk,
    GetChunkIDFromIndex: get_chunk_id_from_index,
    GetChunkSize: get_chunk_size,
    GetCurveData: get_curve_data,
    GetCurveDataDisplayRange: get_curve_data_display_range,
    GetCurveDataMeterIds: get_curve_data_meter_ids,
    GetCustomData: get_custom_data,
    GetMasterBypassParameter: get_master_bypass_parameter,
    GetNumberOfChanges: get_number_of_changes,
    GetNumberOfChunks: get_number_of_chunks,
    GetNumberOfParameters: get_number_of_parameters,
    GetParameter: get_parameter,
    GetParameterDefaultNormalizedValue: get_parameter_default_normalized_value,
    GetParameterIDFromIndex: get_parameter_id_from_index,
    GetParameterIndex: get_parameter_index,
    GetParameterIsAutomatable: get_parameter_is_automatable,
    GetParameterName: get_parameter_name,
    GetParameterNameOfLength: get_parameter_name_of_length,
    GetParameterNormalizedValue: get_parameter_normalized_value,
    GetParameterNumberOfSteps: get_parameter_number_of_steps,
    GetParameterOrientation: get_parameter_orientation,
    GetParameterStringFromValue: get_parameter_string_from_value,
    GetParameterType: get_parameter_type,
    GetParameterValueFromString: get_parameter_value_from_string,
    GetParameterValueInfo: get_parameter_value_info,
    GetParameterValueString: get_parameter_value_string,
    Initialize: initialize,
    NotificationReceived: notification_received,
    QueryInterface: query_interface::<DataModel>,
    Release: release::<DataModel>,
    ReleaseParameter: release_parameter,
    RenderAudio_Hybrid: render_audio_hybrid,
    ResetFieldData: reset_field_data,
    SetChunk: set_chunk,
    SetCustomData: set_custom_data,
    SetParameterDefaultNormalizedValue: set_parameter_default_normalized_value,
    SetParameterNormalizedRelative: set_parameter_normalized_relative,
    SetParameterNormalizedValue: set_parameter_normalized_value,
    TimerWakeup: timer_wakeup,
    TouchParameter: touch_parameter,
    Uninitialize: uninitialize,
    UpdateControlMIDINodes: update_control_midi_nodes,
    UpdateMIDINodes: update_midi_nodes,
    UpdatePageTable: update_page_table,
    UpdateParameterNormalizedRelative: update_parameter_normalized_relative,
    UpdateParameterNormalizedValue: update_parameter_normalized_value,
    UpdateParameterTouch: update_parameter_touch,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transport_notification_says_whether_the_host_records() {
        let mut info = AAX_TransportStateInfo_V1 {
            mIsRecording: 1,
            ..Default::default()
        };
        let data = (&raw const info).cast::<c_void>();
        let size = size_of::<AAX_TransportStateInfo_V1>() as u32;
        // SAFETY: `data` is the live struct above, `size` bytes long, or null.
        unsafe {
            assert_eq!(transport_recording(data, size), Some(true));
            assert_eq!(transport_recording(data, size - 1), None, "cut short");
            assert_eq!(transport_recording(std::ptr::null(), size), None);
            info.mIsRecording = 0;
            assert_eq!(
                transport_recording((&raw const info).cast(), size),
                Some(false)
            );
        }
    }
}
