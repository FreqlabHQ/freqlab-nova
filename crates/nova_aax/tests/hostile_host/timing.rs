//! When the host's values reach the plug-in: with the block whose packet releases them,
//! not when the main thread hears of them.

use std::sync::atomic::Ordering;

use crate::fake_host::{Field, HostConfig};
use crate::stub_plugin::CONTROL;

use super::{LEVEL, input, stub, stub_in};

fn level_values() -> usize {
    CONTROL.level_values.load(Ordering::Acquire)
}

#[test]
fn every_component_has_a_data_in_port_for_the_release_packet() {
    let (_plugin, instance) = stub(usize::MAX);
    assert!(
        instance
            .component
            .fields
            .iter()
            .any(|(_, field)| *field == Field::DataIn { size: 8 }),
        "{:?}",
        instance.component.fields
    );
}

/// Pro Tools sets an automated value a block or two before its audio and delivers the
/// packet `GenerateCoefficients` posts in time with that audio.
#[test]
fn automation_reaches_the_plugin_with_the_block_its_packet_comes_with() {
    let (_plugin, mut instance) = stub_in(HostConfig {
        packet_delay: Some(2),
        ..HostConfig::default()
    });
    instance.automate(LEVEL, 0.25);
    instance.process(&input(), None);
    instance.process(&input(), None);
    assert_eq!(level_values(), 0, "the value came before its packet");
    instance.process(&input(), None);
    assert_eq!(level_values(), 1, "the value came with its packet");
    // The data model answers with the value at once: the host owns it.
    assert_eq!(instance.param_value(LEVEL), 0.25);
}

#[test]
fn a_release_packet_is_posted_only_for_new_values() {
    let (_plugin, mut instance) = stub(usize::MAX);
    instance.automate(LEVEL, 0.25);
    instance.automate(LEVEL, 0.5);
    instance.generate_coefficients();
    let released: Vec<u64> = instance
        .state
        .lock()
        .packets
        .iter()
        .map(|packet| u64::from_ne_bytes(packet.payload[..8].try_into().unwrap()))
        .collect();
    assert_eq!(released, [1, 2]);
    instance.process(&input(), None);
    assert_eq!(level_values(), 2);
}

#[test]
fn a_host_that_delivers_no_packet_still_gets_its_values_through() {
    let (_plugin, mut instance) = stub_in(HostConfig {
        packet_delay: None,
        ..HostConfig::default()
    });
    instance.automate(LEVEL, 0.25);
    instance.process(&input(), None);
    assert_eq!(level_values(), 0);
    let mut blocks = 1;
    while level_values() == 0 {
        instance.process(&input(), None);
        blocks += 1;
        assert!(blocks <= 1000, "the value never arrived");
    }
    assert_eq!(level_values(), 1);
}
