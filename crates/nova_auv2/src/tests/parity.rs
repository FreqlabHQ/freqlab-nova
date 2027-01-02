//! What the unit carries for every plugin the way other formats do: values as the plugin
//! holds them, the host's MIDI protocol, and the overview and response displays.

use std::sync::atomic::Ordering;

use super::{open, set};
use crate::sys::*;

/// A unit of the fault-test plugin with `params` parameters.
fn open_with(params: u32) -> std::sync::Arc<crate::instance::Instance> {
    let (entry, faults, description) = nova_au_common::testing::fault_entry();
    faults.param_count.store(params, Ordering::Relaxed);
    crate::instance::Instance::create(entry, 0, description, std::ptr::null_mut())
        .expect("the fault-test plugin")
}

fn parameter(instance: &crate::instance::Instance, id: u32) -> f32 {
    let mut value = f32::NAN;
    // SAFETY: the test's own float.
    let status = unsafe { instance.get_parameter(id, kAudioUnitScope_Global, 0, &mut value) };
    assert_eq!(status, NO_ERR);
    value
}

#[test]
fn a_value_set_out_of_range_reads_back_as_the_plugin_holds_it() {
    let instance = open_with(1);
    assert_eq!(
        instance.set_parameter(1, kAudioUnitScope_Global, 0, 5.0, 0),
        NO_ERR
    );
    assert_eq!(parameter(&instance, 1), 1.0);
    assert_eq!(
        instance.set_parameter(1, kAudioUnitScope_Global, 0, -2.0, 0),
        NO_ERR
    );
    assert_eq!(parameter(&instance, 1), 0.0);
    assert_eq!(
        instance.set_parameter(1, kAudioUnitScope_Global, 0, 0.35, 0),
        NO_ERR
    );
    assert_eq!(parameter(&instance, 1), 0.35, "a continuous value stays");
    instance.close();
}

#[test]
fn the_hosts_midi_protocol_is_kept_and_fixed_while_initialized() {
    let (instance, _faults) = open();
    let protocol = |value: i32| set(&instance, kAudioUnitProperty_HostMIDIProtocol, 0, &value);
    assert_eq!(protocol(7), kAudioUnitErr_InvalidPropertyValue);
    assert_eq!(protocol(2), NO_ERR);
    assert_eq!(
        instance.engine.host_midi_protocol(),
        MIDIProtocolID::Protocol_2_0
    );
    assert_eq!(instance.initialize(), NO_ERR);
    assert_eq!(protocol(1), kAudioUnitErr_Initialized);
    assert_eq!(protocol(2), NO_ERR, "the same protocol again is no change");
    assert_eq!(instance.uninitialize(), NO_ERR);
    assert_eq!(protocol(1), NO_ERR);
    assert_eq!(
        instance.engine.host_midi_protocol(),
        MIDIProtocolID::Protocol_1_0
    );
    instance.close();
}

#[test]
fn the_overview_fills_as_much_of_the_hosts_buffer_as_it_gives() {
    let instance = open_with(3);
    let (size, writable) = instance
        .property_info(
            kAudioUnitProperty_ParametersForOverview,
            kAudioUnitScope_Global,
            0,
        )
        .expect("an overview");
    assert_eq!(size as usize, 3 * size_of::<AudioUnitParameter>());
    assert!(!writable);
    // SAFETY: zero is a value of every field (a null unit handle).
    let mut params: [AudioUnitParameter; 2] = unsafe { std::mem::zeroed() };
    let mut size = size_of_val(&params) as u32;
    // SAFETY: the test's own array and its size.
    let status = unsafe {
        instance.get_property(
            kAudioUnitProperty_ParametersForOverview,
            kAudioUnitScope_Global,
            0,
            params.as_mut_ptr().cast(),
            &mut size,
        )
    };
    assert_eq!(status, NO_ERR);
    assert_eq!(size as usize, size_of_val(&params));
    assert_eq!(params.map(|param| param.mParameterID), [1, 2]);
    assert!(
        params
            .iter()
            .all(|param| param.mScope == kAudioUnitScope_Global)
    );
    instance.close();
}

#[test]
fn a_plugin_without_an_eq_curve_has_no_frequency_response() {
    let instance = open_with(1);
    assert_eq!(
        instance.property_info(
            kAudioUnitProperty_FrequencyResponse,
            kAudioUnitScope_Global,
            0
        ),
        Err(kAudioUnitErr_InvalidProperty)
    );
    instance.close();
}

#[test]
fn a_parameter_without_a_unit_names_none() {
    let instance = open_with(1);
    // SAFETY: zero is a value of every field (null names).
    let mut info: AudioUnitParameterInfo = unsafe { std::mem::zeroed() };
    let mut size = size_of_val(&info) as u32;
    // SAFETY: the test's own struct and its size.
    let status = unsafe {
        instance.get_property(
            kAudioUnitProperty_ParameterInfo,
            kAudioUnitScope_Global,
            1,
            (&mut info as *mut AudioUnitParameterInfo).cast(),
            &mut size,
        )
    };
    assert_eq!(status, NO_ERR);
    assert!(info.unitName.is_null());
    assert_eq!(info.unit, AudioUnitParameterUnit::Generic);
    // The name is the host's to release.
    let name = std::ptr::NonNull::new(info.cfNameString.cast_mut()).expect("a name");
    // SAFETY: the +1 name the unit returned.
    drop(unsafe { objc2_core_foundation::CFRetained::from_raw(name) });
    instance.close();
}

#[test]
fn an_aupreset_that_names_a_preset_the_plugin_does_not_list_is_refused() {
    use nova_au_common::cf::cf_string;
    use nova_au_common::class_info;

    let (instance, faults) = open();
    let state = class_info::write(&instance.description, b"", &cf_string("Warm"));
    state.set(
        &cf_string(class_info::PRESET_FILE_KEY),
        &cf_string("Warm.novapreset"),
    );
    let pointer = objc2_core_foundation::CFRetained::as_ptr(&state)
        .as_ptr()
        .cast_const()
        .cast::<std::ffi::c_void>();
    assert_eq!(
        set(
            &instance,
            kAudioUnitProperty_ClassInfo,
            kAudioUnitScope_Global,
            &pointer
        ),
        kAudioUnitErr_InvalidPropertyValue
    );
    assert_eq!(faults.restores(), 0, "the empty data isn't restored");
    instance.close();
}
