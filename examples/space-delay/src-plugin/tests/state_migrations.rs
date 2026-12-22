//! Saved state from every released state version must keep loading. Add a fixture
//! (tests/state/v<N>.json, saved by that release) before bumping plugin.toml state.version.

use nova::plugin::testing::released_states;
use nova_space_delay::{SpaceDelay, nova_generated};

#[test]
fn every_released_state_version_loads() {
    let states = released_states::<SpaceDelay>(&nova_generated::PLUGIN, env!("CARGO_MANIFEST_DIR"));
    assert_eq!(states.len() as u32, nova_generated::PLUGIN.state_version);
    for state in states {
        assert_eq!(state.params.get(nova_generated::param::TIME), Some(500.0));
    }
}
