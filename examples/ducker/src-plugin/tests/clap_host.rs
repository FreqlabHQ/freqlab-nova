//! Nova Ducker through its CLAP entry: the sidechain is a second input port.

use nova::plugin::testing::ClapTestHost;

fn host() -> ClapTestHost {
    nova::test_host!(nova_ducker)
}

#[test]
fn exposes_main_and_sidechain_inputs() {
    let host = host();
    assert_eq!(host.input_ports(), &[2, 2]);
    assert_eq!(host.output_ports(), &[2]);
    assert_eq!(host.note_ports(), (0, 0), "a plain effect takes no notes");
}

#[test]
fn the_sidechain_port_ducks_the_main_signal() {
    let mut host = host();
    let main = vec![vec![0.5; 512]; 2];
    let quiet = vec![vec![0.0; 512]; 2];
    let loud = vec![vec![1.0; 512]; 2];
    let mut last = 0.0;
    for _ in 0..20 {
        last = host
            .process_ports(512, &[main.clone(), quiet.clone()], &[], None)
            .audio[0][511];
    }
    assert!(
        (last - 0.5).abs() < 1e-4,
        "no sidechain, no ducking: {last}"
    );
    for _ in 0..40 {
        last = host
            .process_ports(512, &[main.clone(), loud.clone()], &[], None)
            .audio[0][511];
    }
    assert!(last < 0.1, "ducked by the sidechain port: {last}");
}

#[test]
fn accepts_offline_render_mode() {
    let host = host();
    assert!(host.set_offline(true));
    assert!(host.set_offline(false));
}

#[test]
fn gain_reduction_is_a_read_only_output_the_host_sees() {
    use nova::plugin::testing::clap_sys::ext::params::{
        CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_READONLY,
    };
    use nova_ducker::nova_generated::param;
    let mut host = host();
    let flags = host.param_flags(param::REDUCTION).unwrap();
    assert!(flags & CLAP_PARAM_IS_READONLY != 0 && flags & CLAP_PARAM_IS_AUTOMATABLE == 0);
    let main = vec![vec![0.5; 512]; 2];
    let loud = vec![vec![1.0; 512]; 2];
    // The meter is sent when it changes, so keep the latest value the host saw.
    let mut latest = None;
    let mut sends = 0;
    for _ in 0..40 {
        let sent = host
            .process_ports(512, &[main.clone(), loud.clone()], &[], None)
            .params;
        for &(id, value) in &sent {
            if id == param::REDUCTION {
                latest = Some(value);
                sends += 1;
            }
        }
    }
    let value = latest.expect("output sent to the host");
    assert!(
        sends < 40,
        "a settled meter is not resent every block ({sends})"
    );
    // -18 dB of reduction in the host's 0..1 domain for -60..0 dB.
    assert!((value - 42.0 / 60.0).abs() < 0.01, "{value}");
    // The host can't set it.
    host.process(
        512,
        &[],
        &[nova::plugin::testing::TestEvent::param(
            0,
            param::REDUCTION,
            0.0,
        )],
        None,
    );
    // The Ducker compresses its state (Dsp::COMPRESS_STATE).
    let saved = host.save_state();
    let json = nova::plugin::params::state::decompress(&saved).unwrap();
    let state = String::from_utf8(json.into_owned()).unwrap();
    assert!(
        !state.contains("reduction"),
        "outputs aren't saved: {state}"
    );
}

#[test]
fn a_switched_off_sidechain_stops_ducking() {
    let mut host = host();
    let main = vec![vec![0.5; 512]; 2];
    let loud = vec![vec![1.0; 512]; 2];
    // Port 1 is the sidechain; the main port is 0.
    assert!(host.set_port_active(true, 1, false));
    assert!(!host.set_port_active(true, 7, false), "no such port");
    let mut last = 0.0;
    for _ in 0..40 {
        last = host
            .process_ports(512, &[main.clone(), loud.clone()], &[], None)
            .audio[0][511];
    }
    assert!(
        (last - 0.5).abs() < 1e-4,
        "an inactive sidechain is ignored: {last}"
    );
    assert!(host.set_port_active(true, 1, true));
    for _ in 0..40 {
        last = host
            .process_ports(512, &[main.clone(), loud.clone()], &[], None)
            .audio[0][511];
    }
    assert!(last < 0.1, "back on, it ducks: {last}");
}

#[test]
fn hosts_can_draw_the_compressor_curves() {
    let host = host();
    // Defaults: threshold -24 dB, ratio 4.
    let x = [-48.0, -24.0, 0.0];
    assert_eq!(
        host.response_curve(2, &x),
        Some(vec![0.0, 0.0, 18.0]),
        "gain reduction"
    );
    assert_eq!(
        host.response_curve(1, &x),
        Some(vec![-48.0, -24.0, -18.0]),
        "transfer"
    );
    assert_eq!(host.response_curve(0, &x), None, "no EQ curve");
    assert_eq!(host.response_curve(9, &x), None, "unknown kind");
}

#[test]
fn the_main_ports_carry_their_plugin_toml_names() {
    let host = host();
    assert_eq!(host.port_name(true, 0), "Music In");
    assert_eq!(host.port_name(false, 0), "Music Out");
    assert_eq!(
        host.port_name(true, 1),
        "Sidechain",
        "the extra bus keeps its own name"
    );
}

#[test]
fn compressed_state_round_trips_and_plain_state_still_loads() {
    use nova::plugin::testing::TestEvent;
    use nova_ducker::nova_generated::param;
    let mut first = host();
    first.process(
        64,
        &[],
        &[TestEvent::param(0, param::THRESHOLD, -12.0)],
        None,
    );
    let saved = first.save_state();
    assert!(saved.starts_with(b"NOVAZ"), "Dsp::COMPRESS_STATE");
    let other = host();
    assert!(other.load_state(&saved));
    assert_eq!(other.save_state(), saved, "loaded and saved back the same");
    // An uncompressed chunk (an older session) still loads.
    let plain = br#"{"nova":1,"plugin":"com.freqlab.nova-ducker","version":1,"params":{"threshold":-30.0}}"#;
    assert!(other.load_state(plain), "plain JSON");
}
