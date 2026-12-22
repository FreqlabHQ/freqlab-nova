//! Space Delay through its CLAP entry.

use nova::plugin::testing::TestEvent;

/// Echoes have silent gaps between repeats, so the plugin must not let the host put it
/// to sleep on quiet output: it reports its tail (CLAP_PROCESS_TAIL) instead.
#[test]
fn a_delay_asks_the_host_to_honour_its_tail() {
    let mut host = nova::test_host!(nova_space_delay);
    let input = vec![vec![0.0_f32; 256]; host.input_channels() as usize];
    let out = host.process(256, &input, &[] as &[TestEvent], None);
    assert_eq!(
        out.status,
        nova::plugin::testing::clap_sys::process::CLAP_PROCESS_TAIL
    );
}
