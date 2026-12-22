//! Nova Rack through its real CLAP entry: what a host saves around a state load. Hosting a
//! child is covered by `nova_plugin_host`'s nesting tests.

use nova_rack::state::{ChildConfig, RackConfig, RackState};

/// A state naming a child that isn't the one loaded (none is), with a Macro, bypass and
/// child state of its own.
fn state_with_another_child() -> RackState {
    RackState {
        config: RackConfig {
            child: Some(ChildConfig {
                path: "/nova-test/no-such-plugin.clap".into(),
                id: "com.example.missing".into(),
            }),
            macro_value: 0.25,
            bypass: true,
            ..RackConfig::default()
        },
        child_state: vec![1, 2, 3],
    }
}

#[test]
fn a_save_while_a_loaded_state_waits_for_deactivation_is_that_state() {
    let mut host = nova::test_host!(nova_rack, 256);
    let state = state_with_another_child();
    let bytes = state.encode().unwrap();
    // Active: the child can't be swapped until the host deactivates the rack.
    assert!(host.load_state(&bytes));
    assert_eq!(
        host.save_state(),
        bytes,
        "the loaded state whole, not its Macro and bypass around the old child"
    );

    // Deactivated, the state is applied: the child can't be loaded, and the rack keeps
    // what it was told to host and the state meant for it.
    host.deactivate();
    assert_eq!(RackState::decode(&host.save_state()).unwrap(), state);
}

#[test]
fn an_inactive_rack_saves_what_it_loaded() {
    let host = nova::test_host!(nova_rack, inactive);
    let state = state_with_another_child();
    assert!(host.load_state(&state.encode().unwrap()));
    assert_eq!(RackState::decode(&host.save_state()).unwrap(), state);
    assert!(!host.load_state(b"not a rack state"));
}
