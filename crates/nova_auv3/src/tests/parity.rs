//! What the unit carries the way the other formats do: values as the plugin holds them,
//! and the plugin's own user presets.

use nova_au_common::cf::cf_string;
use nova_au_common::class_info;

use super::*;

#[test]
fn a_value_a_host_sets_reads_back_as_the_plugin_holds_it() {
    let (unit, _faults) = allocated_with_a_parameter();
    let value = || unit.engine.params().get(1).map(|param| param.value());
    unit.host_set_param(1, 5.0);
    assert_eq!(value(), Some(1.0), "through the tree");
    assert_eq!(render_with(&unit, 0.0, &parameter_event(0.0, -3.0)), NO_ERR);
    assert_eq!(value(), Some(0.0), "in a render event");
    assert_eq!(
        render_with(&unit, 64.0, &parameter_event(64.0, 0.25)),
        NO_ERR
    );
    assert_eq!(value(), Some(0.25));
    unit.close();
}

#[test]
fn a_plugin_that_loads_no_presets_adds_none_to_the_hosts() {
    let (unit, _faults) = allocated();
    assert_eq!(unit.user_presets(None).count(), 0);
    assert!(!unit.load_plugin_user_preset(-0x4000_0001, "Warm"));
    unit.close();
}

#[test]
fn a_state_that_names_a_preset_the_plugin_does_not_list_is_refused() {
    let (unit, faults) = allocated();
    let state = class_info::write(&unit.description, b"", &cf_string("Warm"));
    state.set(
        &cf_string(class_info::PRESET_FILE_KEY),
        &cf_string("Warm.novapreset"),
    );
    assert!(matches!(
        unit.set_full_state(&state),
        Err(crate::state::RestoreError::Refused)
    ));
    assert_eq!(faults.restores(), 0, "the empty data isn't restored");
    unit.close();
}
