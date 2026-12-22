//! Both plugins of the bundle through the crate's one real CLAP entry: the factory lists
//! them in plugin.toml's order, and each is created by its ID with its own parameters and
//! DSP.

use std::ffi::CStr;

use nova::plugin::testing::TestEvent;
use nova::plugin::testing::clap_sys::entry::clap_plugin_entry;
use nova::plugin::testing::clap_sys::factory::plugin_factory::{
    CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory,
};
use nova_pair::nova_generated::{balance, trim};

fn sine(frames: usize) -> Vec<Vec<f32>> {
    let channel: Vec<f32> = (0..frames).map(|n| (n as f32 * 0.05).sin() * 0.5).collect();
    vec![channel.clone(), channel]
}

/// Trim's gain (-24 to 24 dB) as the normalized value hosts send.
fn trim_gain(db: f64) -> f64 {
    (db + 24.0) / 48.0
}

/// Balance (-1 to 1) as the normalized value hosts send.
fn balance_value(balance: f64) -> f64 {
    (balance + 1.0) / 2.0
}

/// Runs enough blocks (about 210 ms) for the 20 ms smoothing to settle, then returns one
/// more block.
fn settled(host: &mut nova::plugin::testing::ClapTestHost, events: &[TestEvent]) -> Vec<Vec<f32>> {
    host.process(256, &sine(256), events, None);
    for _ in 0..40 {
        host.process(256, &sine(256), &[], None);
    }
    host.process(256, &sine(256), &[], None).audio
}

#[test]
fn the_factory_lists_both_plugins_in_manifest_order() {
    // SAFETY: `clap_entry!` gives this crate's static CLAP entry; the factory and its
    // descriptors live as long as the library.
    let ids: Vec<String> = unsafe {
        let entry = &*(nova::clap_entry!(nova_pair) as *const clap_plugin_entry);
        assert!((entry.init.unwrap())(c"/nova-test".as_ptr()));
        let factory = (entry.get_factory.unwrap())(CLAP_PLUGIN_FACTORY_ID.as_ptr())
            as *const clap_plugin_factory;
        assert!(!factory.is_null());
        let count = ((*factory).get_plugin_count.unwrap())(factory);
        let ids = (0..count)
            .map(|index| {
                let descriptor = ((*factory).get_plugin_descriptor.unwrap())(factory, index);
                assert!(!descriptor.is_null());
                CStr::from_ptr((*descriptor).id)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert!(((*factory).get_plugin_descriptor.unwrap())(factory, count).is_null());
        (entry.deinit.unwrap())();
        ids
    };
    assert_eq!(ids, [trim::PLUGIN.id, balance::PLUGIN.id]);
    assert_eq!(trim::PLUGIN.id, "com.freqlab.nova-pair.trim");
    assert_eq!(balance::PLUGIN.id, "com.freqlab.nova-pair.balance");
}

#[test]
fn trim_loads_by_id_and_applies_its_gain() {
    let mut host = nova::test_host!(nova_pair::trim);
    // Its own parameter, not the other plugin's.
    assert_eq!(host.param_info(trim::param::GAIN).unwrap().name, "Gain");
    assert!(host.param_info(balance::param::BALANCE).is_none());
    let input = sine(256);
    let out = settled(
        &mut host,
        &[TestEvent::param(0, trim::param::GAIN, trim_gain(-6.0))],
    );
    let expected = 10f32.powf(-6.0 / 20.0);
    for (sample, dry) in out[0].iter().zip(&input[0]).skip(1) {
        assert!((sample - dry * expected).abs() < 1e-4, "{sample} vs {dry}");
    }
}

#[test]
fn balance_loads_by_id_and_turns_one_side_down() {
    let mut host = nova::test_host!(nova_pair::balance, 256);
    assert_eq!(
        host.param_info(balance::param::BALANCE).unwrap().name,
        "Balance"
    );
    assert!(host.param_info(trim::param::GAIN).is_none());
    let input = sine(256);
    let out = settled(
        &mut host,
        &[TestEvent::param(
            0,
            balance::param::BALANCE,
            balance_value(0.5),
        )],
    );
    for ((left, right), dry) in out[0].iter().zip(&out[1]).zip(&input[0]).skip(1) {
        assert!((left - dry * 0.5).abs() < 1e-4, "left {left} vs {dry}");
        assert!((right - dry).abs() < 1e-4, "right {right} vs {dry}");
    }
}

#[test]
fn each_plugin_saves_and_restores_its_own_state() {
    let mut trim_host = nova::test_host!(nova_pair::trim);
    settled(
        &mut trim_host,
        &[TestEvent::param(0, trim::param::GAIN, trim_gain(3.0))],
    );
    let saved = trim_host.save_state();
    let restored = nova::test_host!(nova_pair::trim);
    assert!(restored.load_state(&saved));
    let restored_gain = restored.param_value(trim::param::GAIN).unwrap();
    assert!(
        (restored_gain - trim_gain(3.0)).abs() < 1e-6,
        "{restored_gain}"
    );
    // Another plugin's state is not this one's.
    let balance_host = nova::test_host!(nova_pair::balance);
    let before = balance_host.param_value(balance::param::BALANCE);
    let _ = balance_host.load_state(&saved);
    assert_eq!(balance_host.param_value(balance::param::BALANCE), before);
}
