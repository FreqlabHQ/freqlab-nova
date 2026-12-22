//! Saved state from every released state version must keep loading. Add a fixture
//! (tests/state/v<N>.json, saved by that release) before bumping plugin.toml state.version.

use nova::plugin::testing::released_states;
use nova_arp::{Arp, nova_generated};

#[test]
fn every_released_state_version_loads() {
    let states = released_states::<Arp>(&nova_generated::PLUGIN, env!("CARGO_MANIFEST_DIR"));
    assert_eq!(states.len() as u32, nova_generated::PLUGIN.state_version);
    for state in states {
        assert_eq!(state.params.get(nova_generated::param::MODE), Some(3.0));
        assert_eq!(
            state.chunk.extra["pattern"],
            serde_json::json!([0, 7, 12]),
            "plugin data survives"
        );
    }
}
