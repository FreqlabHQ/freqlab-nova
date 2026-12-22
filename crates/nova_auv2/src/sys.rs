//! The AudioToolbox declarations only the AU v2 component uses (parameter events, listener
//! notifications, render callbacks and flags), over those both AU backends share.

#![allow(
    non_upper_case_globals,
    non_snake_case,
    reason = "AudioToolbox's constants, fields and functions keep their names"
)]

use std::ffi::c_void;

pub(crate) use nova_au_common::sys::*;

/// The private property the Cocoa view asks the unit for its instance (in-process only, as
/// clap-wrapper's `kAudioUnitProperty_ClapWrapper_UIConnection_id`). Above Apple's reserved
/// range.
pub(crate) const PROPERTY_VIEW_CONNECTION: AudioUnitPropertyID = 0x4e6f_7641;

/// `kParameterEvent_Immediate`, `kParameterEvent_Ramped`.
pub(crate) const PARAMETER_EVENT_IMMEDIATE: u32 = 1;
pub(crate) const PARAMETER_EVENT_RAMPED: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ParameterEventRamp {
    pub(crate) start_buffer_offset: i32,
    pub(crate) duration_in_frames: u32,
    pub(crate) start_value: f32,
    pub(crate) end_value: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ParameterEventImmediate {
    pub(crate) buffer_offset: u32,
    pub(crate) value: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union ParameterEventValues {
    pub(crate) ramp: ParameterEventRamp,
    pub(crate) immediate: ParameterEventImmediate,
}

/// `AudioUnitParameterEvent` (AUComponent.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ParameterEvent {
    pub(crate) scope: u32,
    pub(crate) element: u32,
    pub(crate) parameter: u32,
    pub(crate) event_type: u32,
    pub(crate) values: ParameterEventValues,
}

/// `AudioUnitParameter` (AudioUnitProperties.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct UnitParameter {
    pub(crate) unit: AudioComponentInstance,
    pub(crate) parameter: u32,
    pub(crate) scope: u32,
    pub(crate) element: u32,
}

/// `AudioUnitProperty`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct UnitProperty {
    pub(crate) unit: AudioComponentInstance,
    pub(crate) property: u32,
    pub(crate) scope: u32,
    pub(crate) element: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union UnitEventArgument {
    pub(crate) parameter: UnitParameter,
    pub(crate) property: UnitProperty,
}

/// `AudioUnitEvent` (AudioUnitUtilities.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct UnitEvent {
    pub(crate) event_type: u32,
    pub(crate) argument: UnitEventArgument,
}

/// `kAudioUnitEvent_*`.
pub(crate) const EVENT_PARAMETER_VALUE_CHANGE: u32 = 0;
pub(crate) const EVENT_BEGIN_GESTURE: u32 = 1;
pub(crate) const EVENT_END_GESTURE: u32 = 2;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    /// Notifies every `AUEventListener` (hosts, generic views) of `event`. Thread-safe;
    /// it allocates, so never from the render thread.
    pub(crate) fn AUEventListenerNotify(
        sending_object: *mut c_void,
        sending_listener: *mut c_void,
        event: *const UnitEvent,
    ) -> OSStatus;
}

/// The `kAudioUnitRenderAction_*` flags the render path reads or sets.
pub(crate) const RENDER_PRE: u32 = 1 << 2;
pub(crate) const RENDER_POST: u32 = 1 << 3;
pub(crate) const RENDER_POST_ERROR: u32 = 1 << 8;

/// `AURenderCallback` with its context as a plain pointer (hosts may pass null).
pub(crate) type RenderCallback = unsafe extern "C-unwind" fn(
    *mut c_void,
    *mut u32,
    *const AudioTimeStamp,
    u32,
    u32,
    *mut AudioBufferList,
) -> OSStatus;

/// `AURenderCallbackStruct`, read from a property's bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RenderCallbackStruct {
    pub(crate) render: Option<RenderCallback>,
    pub(crate) context: *mut c_void,
}

/// `AudioUnitPropertyListenerProc` with its user data as a plain pointer.
pub(crate) type PropertyListener =
    unsafe extern "C-unwind" fn(*mut c_void, AudioUnit, AudioUnitPropertyID, u32, u32);

/// `AudioUnitParameterStringFromValue` as a host fills it in: `value` may be null (the
/// parameter's current value).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct StringFromValueRequest {
    pub(crate) param: AudioUnitParameterID,
    pub(crate) value: *const f32,
    pub(crate) string: *const objc2_core_foundation::CFString,
}

/// `AudioUnitParameterValueFromString` as a host fills it in.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ValueFromStringRequest {
    pub(crate) param: AudioUnitParameterID,
    pub(crate) string: *const objc2_core_foundation::CFString,
    pub(crate) value: f32,
}

/// `AUHostVersionIdentifier` as a host fills it in.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct HostIdentifier {
    pub(crate) name: *const objc2_core_foundation::CFString,
    pub(crate) version: u32,
}

// The three mirror the generated structs, whose pointer fields are declared non-null
// although hosts pass null.
const _: () = {
    assert!(size_of::<StringFromValueRequest>() == size_of::<AudioUnitParameterStringFromValue>());
    assert!(size_of::<ValueFromStringRequest>() == size_of::<AudioUnitParameterValueFromString>());
    assert!(size_of::<HostIdentifier>() == size_of::<AUHostVersionIdentifier>());
};
