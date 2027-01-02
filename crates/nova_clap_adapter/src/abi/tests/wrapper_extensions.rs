//! Nova's extensions for clap-wrapper's AU and VST3 builds, through `get_extension`.

use std::ffi::CStr;
use std::ptr;

use super::handle;
use crate::abi::test_support::{
    Behaviour, KEYSWITCHES, TwoParams, create_initialized, extension, plugin,
};
use crate::nova_h::{
    NovaKeyswitch, NovaPluginAuParamUnit, NovaPluginKeyswitches, NovaPluginMidiLearn,
    NovaPluginMidiMapping, NovaPluginMidnam, NovaPluginParamReleaseOrder,
    NovaPluginTransportContext, PLUGIN_AU_PARAM_UNIT, PLUGIN_KEYSWITCHES, PLUGIN_MIDI_LEARN,
    PLUGIN_MIDI_MAPPING, PLUGIN_MIDNAM, PLUGIN_PARAM_RELEASE_ORDER, PLUGIN_TRANSPORT_CONTEXT,
};

#[test]
fn key_switches_reach_the_wrapper_with_their_keys() {
    let (registration, _log) = plugin(Behaviour {
        with_keyswitches: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let switches = extension::<NovaPluginKeyswitches>(&instance, PLUGIN_KEYSWITCHES)
        .expect("offered for key switches");
    // SAFETY: the instance's own plugin.
    let count = unsafe { switches.count.expect("count")(handle(&instance)) };
    assert_eq!(count, 1);
    // SAFETY: plain data, valid zeroed.
    let mut switch: NovaKeyswitch = unsafe { std::mem::zeroed() };
    // SAFETY: the instance's own plugin and a writable struct.
    assert!(unsafe { switches.get.expect("get")(handle(&instance), 0, &mut switch) });
    // SAFETY: the adapter NUL-terminates the name.
    let name = unsafe { CStr::from_ptr(switch.name.as_ptr()) };
    assert_eq!(name.to_str().unwrap(), KEYSWITCHES[0].name);
    assert_eq!(
        (switch.key_min, switch.key_max),
        (KEYSWITCHES[0].key_min, KEYSWITCHES[0].key_max)
    );
    // SAFETY: as above.
    assert!(!unsafe { switches.get.expect("get")(handle(&instance), 1, &mut switch) });
}

#[test]
fn au_units_answer_known_parameters_only() {
    let (registration, _log) = plugin(Behaviour {
        with_params: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let units = extension::<NovaPluginAuParamUnit>(&instance, PLUGIN_AU_PARAM_UNIT)
        .expect("offered to every plugin");
    let get = units.get.expect("get");
    let (mut unit, mut flags) = (99, 99);
    let mut name = [1 as std::ffi::c_char; 16];
    // SAFETY: the instance's own plugin and writable outputs of the sizes given.
    assert!(unsafe {
        get(
            handle(&instance),
            TwoParams::PLAIN,
            &mut unit,
            &mut flags,
            name.as_mut_ptr(),
            name.len() as u32,
        )
    });
    assert_eq!(
        (unit, flags, name[0]),
        (0, 0, 0),
        "generic, linear, no unit name"
    );
    // SAFETY: as above.
    assert!(!unsafe {
        get(
            handle(&instance),
            77,
            &mut unit,
            &mut flags,
            name.as_mut_ptr(),
            name.len() as u32,
        )
    });
}

#[test]
fn extensions_the_plugin_has_nothing_for_are_not_offered() {
    let (registration, _log) = plugin(Behaviour {
        with_params: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    assert!(
        extension::<NovaPluginParamReleaseOrder>(&instance, PLUGIN_PARAM_RELEASE_ORDER).is_none()
    );
    assert!(extension::<NovaPluginMidiMapping>(&instance, PLUGIN_MIDI_MAPPING).is_none());
    assert!(extension::<NovaPluginMidiLearn>(&instance, PLUGIN_MIDI_LEARN).is_none());
    assert!(extension::<NovaPluginKeyswitches>(&instance, PLUGIN_KEYSWITCHES).is_none());
    assert!(extension::<NovaPluginMidnam>(&instance, PLUGIN_MIDNAM).is_none());
    assert!(
        extension::<NovaPluginTransportContext>(&instance, PLUGIN_TRANSPORT_CONTEXT).is_some(),
        "the transport context is taken from any wrapper"
    );
}
