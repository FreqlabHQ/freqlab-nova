//! The instance's controller and automation delegate: what Pro Tools hands a data model,
//! recording what the plug-in asks of it.

use std::ffi::{CString, c_void};
use std::sync::Arc;

use nova_aax::sys::*;
use parking_lot::Mutex;

use super::objects::{self, Obj, add_ref, c_str, query_interface, release};
use super::{Automation, HostState};

pub(crate) struct ControllerData {
    pub(crate) effect_id: String,
    pub(crate) sample_rate: f32,
    pub(crate) stems: (u32, u32),
    pub(crate) audiosuite: bool,
    /// The data model, which the controller answers for (the GUI finds it this way).
    pub(crate) model: *mut c_void,
    pub(crate) state: Arc<Mutex<HostState>>,
}

pub(crate) struct Controller;

impl Controller {
    pub(crate) fn create(data: ControllerData) -> *mut c_void {
        Obj::create(
            (&CONTROLLER_VTBL as *const AAX_IACFController_V3Vtbl).cast(),
            &CONTROLLER_IIDS,
            data,
        )
    }
}

fn controller<'a>(this: *mut c_void) -> &'a ControllerData {
    // SAFETY: called through this object's vtable, so `this` is the live object.
    unsafe { Obj::<ControllerData>::data(this) }
}

unsafe extern "system" fn controller_query(
    this: *mut c_void,
    iid: *const acfIID,
    out: *mut *mut c_void,
) -> ACFRESULT {
    // SAFETY: the plug-in passes a valid ID for the call.
    let iid_ref = unsafe { &*iid };
    if objects::same_iid(iid_ref, &IID_IAAXAutomationDelegateV1) {
        let delegate = Obj::create(
            (&AUTOMATION_VTBL as *const AAX_IACFAutomationDelegateVtbl).cast(),
            &AUTOMATION_IIDS,
            controller(this).state.clone(),
        );
        // SAFETY: the plug-in passes an out pointer valid for the call.
        unsafe { *out = delegate };
        return ACF_OK;
    }
    if objects::same_iid(iid_ref, &IID_IAAXEffectParametersV1) {
        let model = controller(this).model;
        // SAFETY: the host's side of the contract.
        return unsafe { objects::query_interface_any(model, iid, out) };
    }
    // SAFETY: the same arguments this slot was called with, which the generic
    // `QueryInterface` takes on the same terms.
    unsafe { query_interface::<ControllerData>(this, iid, out) }
}

unsafe extern "system" fn ctl_effect_id(this: *mut c_void, out: *mut AAX_IString) -> AAX_Result {
    let id = CString::new(controller(this).effect_id.clone()).unwrap();
    // SAFETY: the plug-in passes a live string object, which starts with its vtable
    // pointer; `Set` copies the NUL-terminated text.
    unsafe { ((*(*out).vtbl).Set)(out.cast(), id.as_ptr()) };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_sample_rate(
    this: *mut c_void,
    out: *mut AAX_CSampleRate,
) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = controller(this).sample_rate };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_input_stem(
    this: *mut c_void,
    out: *mut AAX_EStemFormat,
) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = controller(this).stems.0 };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_output_stem(
    this: *mut c_void,
    out: *mut AAX_EStemFormat,
) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = controller(this).stems.1 };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_get_latency(this: *mut c_void, out: *mut i32) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = controller(this).state.lock().latency.unwrap_or(0) };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_cycle_count(
    _this: *mut c_void,
    _which: AAX_EProperty,
    _out: *mut AAX_CPropertyValue,
) -> AAX_Result {
    AAX_ERROR_UNIMPLEMENTED
}

unsafe extern "system" fn ctl_tod(_this: *mut c_void, out: *mut AAX_CTimeOfDay) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = 0 };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_set_latency(this: *mut c_void, samples: i32) -> AAX_Result {
    controller(this).state.lock().latency = Some(samples);
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_set_cycle_count(
    _this: *mut c_void,
    _which: *mut AAX_EProperty,
    _values: *mut AAX_CPropertyValue,
    _count: i32,
) -> AAX_Result {
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_post_packet(
    this: *mut c_void,
    field: AAX_CFieldIndex,
    payload: *const c_void,
    size: u32,
) -> AAX_Result {
    // SAFETY: the plug-in passes `size` readable bytes, valid for the call.
    let bytes = unsafe { std::slice::from_raw_parts(payload.cast::<u8>(), size as usize) };
    controller(this).state.lock().post(field, bytes.to_vec());
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_meter_value(
    _this: *mut c_void,
    _id: AAX_CTypeID,
    out: *mut f32,
) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = 0.0 };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_meter_id(_this: *mut c_void, _id: AAX_CTypeID) -> AAX_Result {
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_meter_clipped(
    _this: *mut c_void,
    _id: AAX_CTypeID,
    out: *mut AAX_CBoolean,
) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = 0 };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_meter_count(_this: *mut c_void, out: *mut u32) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = 0 };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_next_midi(
    _this: *mut c_void,
    _port: *mut AAX_CFieldIndex,
    _packet: *mut AAX_CMidiPacket,
) -> AAX_Result {
    AAX_ERROR_UNIMPLEMENTED
}

unsafe extern "system" fn ctl_send_notification(
    this: *mut c_void,
    kind: AAX_CTypeID,
    data: *const c_void,
    size: u32,
) -> AAX_Result {
    let payload = if data.is_null() {
        Vec::new()
    } else {
        // SAFETY: the plug-in passes `size` readable bytes, valid for the call.
        unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) }.to_vec()
    };
    controller(this)
        .state
        .lock()
        .notifications
        .push((kind, payload));
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_hybrid_latency(_this: *mut c_void, out: *mut i32) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = 0 };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_automation_timestamp(
    _this: *mut c_void,
    out: *mut AAX_CTransportCounter,
) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = 0 };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_host_name(_this: *mut c_void, out: *mut AAX_IString) -> AAX_Result {
    let name = CString::new("Nova Fake Pro Tools").unwrap();
    // SAFETY: the plug-in passes a live string object, which starts with its vtable
    // pointer; `Set` copies the NUL-terminated text.
    unsafe { ((*(*out).vtbl).Set)(out.cast(), name.as_ptr()) };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_target_platform(
    _this: *mut c_void,
    out: *mut AAX_CTargetPlatform,
) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = 0 };
    AAX_SUCCESS
}

unsafe extern "system" fn ctl_is_audiosuite(
    this: *mut c_void,
    out: *mut AAX_CBoolean,
) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = AAX_CBoolean::from(controller(this).audiosuite) };
    AAX_SUCCESS
}

static CONTROLLER_VTBL: AAX_IACFController_V3Vtbl = AAX_IACFController_V3Vtbl {
    AddRef: add_ref::<ControllerData>,
    ClearMeterClipped: ctl_meter_id,
    ClearMeterPeakValue: ctl_meter_id,
    GetCurrentAutomationTimestamp: ctl_automation_timestamp,
    GetCurrentMeterValue: ctl_meter_value,
    GetCycleCount: ctl_cycle_count,
    GetEffectID: ctl_effect_id,
    GetHostName: ctl_host_name,
    GetHybridSignalLatency: ctl_hybrid_latency,
    GetInputStemFormat: ctl_input_stem,
    GetIsAudioSuite: ctl_is_audiosuite,
    GetMeterClipped: ctl_meter_clipped,
    GetMeterCount: ctl_meter_count,
    GetMeterPeakValue: ctl_meter_value,
    GetNextMIDIPacket: ctl_next_midi,
    GetOutputStemFormat: ctl_output_stem,
    GetPlugInTargetPlatform: ctl_target_platform,
    GetSampleRate: ctl_sample_rate,
    GetSignalLatency: ctl_get_latency,
    GetTODLocation: ctl_tod,
    PostPacket: ctl_post_packet,
    QueryInterface: controller_query,
    Release: release::<ControllerData>,
    SendNotification: ctl_send_notification,
    SetCycleCount: ctl_set_cycle_count,
    SetSignalLatency: ctl_set_latency,
};

static CONTROLLER_IIDS: [&acfIID; 3] = [
    &IID_IAAXControllerV1,
    &IID_IAAXControllerV2,
    &IID_IAAXControllerV3,
];

// The automation delegate.

type AutomationData = Arc<Mutex<HostState>>;

fn automation<'a>(this: *mut c_void) -> &'a AutomationData {
    // SAFETY: called through this object's vtable, so `this` is the live object.
    unsafe { Obj::<AutomationData>::data(this) }
}

fn record(this: *mut c_void, call: Automation) -> AAX_Result {
    automation(this).lock().automation.push(call);
    AAX_SUCCESS
}

unsafe extern "system" fn auto_register(this: *mut c_void, id: AAX_CParamID) -> AAX_Result {
    record(this, Automation::Register(c_str(id)))
}

unsafe extern "system" fn auto_unregister(this: *mut c_void, id: AAX_CParamID) -> AAX_Result {
    record(this, Automation::Unregister(c_str(id)))
}

unsafe extern "system" fn auto_request(
    this: *mut c_void,
    id: AAX_CParamID,
    value: f64,
) -> AAX_Result {
    let mut state = automation(this).lock();
    state.automation.push(Automation::Request(c_str(id), value));
    // Pro Tools answers a set request later, with UpdateParameterNormalizedValue.
    state.pending.push_back((c_str(id), value));
    AAX_SUCCESS
}

unsafe extern "system" fn auto_current(
    this: *mut c_void,
    id: AAX_CParamID,
    value: f64,
) -> AAX_Result {
    record(this, Automation::Current(c_str(id), value))
}

unsafe extern "system" fn auto_touch(this: *mut c_void, id: AAX_CParamID) -> AAX_Result {
    record(this, Automation::Touch(c_str(id)))
}

unsafe extern "system" fn auto_release(this: *mut c_void, id: AAX_CParamID) -> AAX_Result {
    record(this, Automation::Release(c_str(id)))
}

unsafe extern "system" fn auto_touch_state(
    _this: *mut c_void,
    _id: AAX_CParamID,
    out: *mut AAX_CBoolean,
) -> AAX_Result {
    // SAFETY: the plug-in passes an out pointer valid for the call.
    unsafe { *out = 0 };
    AAX_SUCCESS
}

static AUTOMATION_VTBL: AAX_IACFAutomationDelegateVtbl = AAX_IACFAutomationDelegateVtbl {
    AddRef: add_ref::<AutomationData>,
    GetTouchState: auto_touch_state,
    PostCurrentValue: auto_current,
    PostReleaseRequest: auto_release,
    PostSetValueRequest: auto_request,
    PostTouchRequest: auto_touch,
    QueryInterface: query_interface::<AutomationData>,
    RegisterParameter: auto_register,
    Release: release::<AutomationData>,
    UnregisterParameter: auto_unregister,
};

static AUTOMATION_IIDS: [&acfIID; 1] = [&IID_IAAXAutomationDelegateV1];
