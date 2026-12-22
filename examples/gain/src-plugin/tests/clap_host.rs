//! Nova Gain through its real CLAP entry: the processor path a DAW drives, not just the DSP.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use common::{gain, host, ones, settle};
use nova::plugin::testing::TestEvent;
use nova_gain::nova_generated::param;

const ID: &str = "com.freqlab.nova-gain";

#[test]
fn passes_audio_and_applies_sample_accurate_gain() {
    let mut host = host(512);
    assert_eq!(host.input_channels(), 2);
    assert!(
        (settle(&mut host, 4) - 1.0).abs() < 1e-4,
        "0 dB passes through"
    );
    let out = host.process(
        256,
        &ones(256),
        &[TestEvent::param(128, param::GAIN, gain(-60.0))],
        None,
    );
    assert!(
        (out.audio[0][127] - 1.0).abs() < 1e-3,
        "unchanged before the event"
    );
    assert!(
        out.audio[0][255] < out.audio[0][127],
        "moving down after it"
    );
}

#[test]
fn a_zero_length_call_still_applies_its_parameter_changes() {
    let mut host = host(512);
    settle(&mut host, 2);
    let empty = host.process(
        0,
        &[],
        &[TestEvent::param(0, param::GAIN, gain(-60.0))],
        None,
    );
    assert_eq!(
        empty.status,
        nova::plugin::testing::clap_sys::process::CLAP_PROCESS_CONTINUE_IF_NOT_QUIET
    );
    let settled = settle(&mut host, 40);
    assert!(
        settled < 0.01,
        "the change from the empty call took effect: {settled}"
    );
}

#[test]
fn a_block_larger_than_max_block_is_processed_in_chunks() {
    let mut host = host(128);
    settle(&mut host, 1);
    // 1000 frames against a 128-frame activation, with an event in a later chunk.
    let out = host.process(
        1000,
        &ones(1000),
        &[TestEvent::param(700, param::GAIN, gain(-60.0))],
        None,
    );
    assert_eq!(
        out.status,
        nova::plugin::testing::clap_sys::process::CLAP_PROCESS_CONTINUE_IF_NOT_QUIET
    );
    assert!(
        out.audio[0][..700].iter().all(|s| (s - 1.0).abs() < 1e-3),
        "every chunk processed"
    );
    assert!(
        out.audio[0][999] < 0.9,
        "the event in chunk 6 applied at its time"
    );
}

#[test]
fn non_finite_host_values_are_ignored() {
    let mut host = host(512);
    settle(&mut host, 2);
    host.process(
        256,
        &ones(256),
        &[TestEvent::param(0, param::GAIN, f64::NAN)],
        None,
    );
    let level = settle(&mut host, 20);
    assert!(
        (level - 1.0).abs() < 1e-4,
        "NaN didn't jump the gain to -60 dB: {level}"
    );
}

#[test]
fn state_round_trips_byte_for_byte_while_active() {
    let mut host = host(512);
    host.process(
        256,
        &ones(256),
        &[TestEvent::param(0, param::GAIN, gain(-7.3401041303032475))],
        None,
    );
    let saved = host.save_state();
    host.process(
        256,
        &ones(256),
        &[TestEvent::param(0, param::GAIN, gain(3.0))],
        None,
    );
    assert!(host.load_state(&saved));
    assert_eq!(host.save_state(), saved);
    assert!(!host.load_state(b"not a nova state"), "garbage is rejected");
    assert_eq!(host.save_state(), saved, "a rejected load changes nothing");
}

#[test]
fn bypass_crossfades_to_the_dry_signal() {
    let mut host = host(512);
    host.process(
        256,
        &ones(256),
        &[TestEvent::param(0, param::GAIN, gain(-60.0))],
        None,
    );
    settle(&mut host, 40);
    host.process(
        256,
        &ones(256),
        &[TestEvent::param(0, param::BYPASS, 1.0)],
        None,
    );
    let dry = settle(&mut host, 4);
    assert!(
        (dry - 1.0).abs() < 1e-4,
        "bypassed output is the dry input: {dry}"
    );
}

#[test]
fn reports_no_tail() {
    let mut host = host(512);
    settle(&mut host, 1);
    assert_eq!(host.tail(), Some(0));
}

#[test]
fn mono_modulation_offsets_the_gain_without_moving_the_value() {
    use nova::plugin::testing::clap_sys::ext::params::CLAP_PARAM_IS_MODULATABLE;
    let mut host = host(512);
    assert!(host.param_flags(param::GAIN).unwrap() & CLAP_PARAM_IS_MODULATABLE != 0);
    assert_eq!(
        host.param_flags(param::BYPASS).unwrap() & CLAP_PARAM_IS_MODULATABLE,
        0,
        "bypass isn't modulatable"
    );
    // At 0 dB, modulate down by a third of the range (-24 dB).
    host.process(
        256,
        &ones(256),
        &[TestEvent::ParamMod {
            time: 0,
            param_id: param::GAIN,
            amount: -1.0 / 3.0,
            note_id: -1,
            key: -1,
        }],
        None,
    );
    let level = settle(&mut host, 40);
    assert!(
        (level - 10f32.powf(-24.0 / 20.0)).abs() < 1e-3,
        "modulated to -24 dB: {level}"
    );
    let state = String::from_utf8(host.save_state()).unwrap();
    assert!(
        state.contains("\"gain\":0.0"),
        "the saved value is unmodulated: {state}"
    );
    host.process(
        256,
        &ones(256),
        &[TestEvent::ParamMod {
            time: 0,
            param_id: param::GAIN,
            amount: 0.0,
            note_id: -1,
            key: -1,
        }],
        None,
    );
    assert!(
        (settle(&mut host, 40) - 1.0).abs() < 1e-4,
        "modulation removed"
    );
}

#[test]
fn an_idle_effect_lets_the_host_sleep_it() {
    let mut host = host(512);
    let out = host.process(256, &ones(256), &[], None);
    // A finite (zero) tail: the host may stop calling it while input and output are silent.
    assert_eq!(
        out.status,
        nova::plugin::testing::clap_sys::process::CLAP_PROCESS_CONTINUE_IF_NOT_QUIET
    );
}

#[test]
fn surround_layouts_are_offered_and_processed() {
    use nova::plugin::testing::clap_sys::ext::surround::{CLAP_SURROUND_FC, CLAP_SURROUND_LFE};
    let mut host = host(512);
    // AU asks by count alone; 6 channels is 5.1.
    assert!(host.configure_main_ports(6, None));
    assert_eq!(host.input_ports(), &[6]);
    assert_eq!(host.output_ports(), &[6]);
    let (port_type, map) = host.main_output_layout();
    assert_eq!(port_type, "surround");
    assert_eq!(map, vec![0, 1, 2, 3, 4, 5], "L R C LFE Ls Rs");
    assert_eq!(map[2] as u32, CLAP_SURROUND_FC);
    assert_eq!(map[3] as u32, CLAP_SURROUND_LFE);
    // A VST3-style request names the speakers: 7.1.4 (12 channels).
    let map_714 = [0_u8, 1, 2, 3, 4, 5, 9, 10, 12, 14, 15, 17];
    assert!(host.configure_main_ports(12, Some(&map_714)));
    assert_eq!(host.main_output_layout().1, map_714.to_vec());
    // 7.1.6: the 7.1.4 heights plus the top-side pair (Dolby).
    let map_716 = [0_u8, 1, 2, 3, 4, 5, 9, 10, 12, 14, 15, 17, 18, 19];
    assert!(host.configure_main_ports(14, Some(&map_716)));
    assert_eq!(host.main_output_layout().1, map_716.to_vec());
    assert!(host.configure_main_ports(12, Some(&map_714)));
    // Speakers the plugin doesn't offer, and a count it doesn't offer, are refused.
    assert!(!host.configure_main_ports(6, Some(&[0, 1, 2, 3, 9, 10])));
    assert!(!host.configure_main_ports(3, None));
    // Every channel of 7.1.4 gets the gain.
    let input = vec![vec![0.5_f32; 256]; 12];
    let out = host.process_ports(256, &[input], &[], None);
    assert_eq!(out.audio.len(), 12);
    for channel in &out.audio {
        assert!((channel[255] - 0.5).abs() < 1e-4, "{}", channel[255]);
    }
    // Back to stereo, which hosts without surround keep.
    assert!(host.configure_main_ports(2, None));
    assert_eq!(
        host.main_output_layout(),
        ("stereo".to_string(), Vec::new())
    );
}

#[test]
fn six_one_seven_zero_two_and_discrete_layouts_are_offered_and_processed() {
    let mut host = host(512);
    // 6.1 (L R C LFE Ls Rs Cs) by speakers, as a VST3 host asks.
    let map_61 = [0_u8, 1, 2, 3, 4, 5, 8];
    assert!(host.configure_main_ports(7, Some(&map_61)));
    assert_eq!(
        host.main_output_layout(),
        ("surround".to_string(), map_61.to_vec())
    );
    assert_eq!(
        host.port_layout(true, 0).1,
        map_61.to_vec(),
        "the input has it too"
    );
    // 7.0.2 by count alone (AU): L R C Ls Rs Lss Rss Tfl Tfr.
    assert!(host.configure_main_ports(9, None));
    assert_eq!(
        host.main_output_layout().1,
        vec![0, 1, 2, 4, 5, 9, 10, 12, 14]
    );
    // A CLAP host's channel map is taken only as a surround layout has it: no listed layout
    // has these ten speakers, and discrete-10 can't report a map back.
    assert!(host.configure_main_ports(2, None));
    assert!(!host.configure_main_ports(10, Some(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9])));
    assert_eq!(host.output_ports(), &[2]);
    // discrete-10: no port type and no channel map, chosen by count.
    assert!(host.configure_main_ports(10, None));
    assert_eq!(host.main_output_layout(), (String::new(), Vec::new()));
    assert_eq!(host.output_ports(), &[10]);
    let input = vec![vec![0.5_f32; 256]; 10];
    let out = host.process_ports(256, &[input], &[], None);
    assert_eq!(out.audio.len(), 10);
    for channel in &out.audio {
        assert!((channel[255] - 0.5).abs() < 1e-4, "{}", channel[255]);
    }
}

#[test]
fn ambisonic_layouts_are_offered_and_processed() {
    use nova::plugin::testing::clap_sys::ext::ambisonic::{
        CLAP_AMBISONIC_NORMALIZATION_SN3D, CLAP_AMBISONIC_ORDERING_ACN,
    };
    let mut host = host(512);
    // First order (4 channels), third (16) and seventh (64, the most a channel mask
    // holds), AmbiX.
    for (order, channels) in [(1, 4), (3, 16), (7, 64)] {
        assert!(host.configure_main_ambisonic(order), "order {order}");
        assert_eq!(host.output_ports(), &[channels]);
        assert_eq!(host.main_output_layout().0, "ambisonic");
        assert_eq!(
            host.main_output_ambisonic(),
            Some((
                CLAP_AMBISONIC_ORDERING_ACN,
                CLAP_AMBISONIC_NORMALIZATION_SN3D
            ))
        );
        let input = vec![vec![0.5_f32; 256]; channels as usize];
        let out = host.process_ports(256, &[input], &[], None);
        assert!(
            out.audio
                .iter()
                .all(|channel| (channel[255] - 0.5).abs() < 1e-4)
        );
    }
    // Second order isn't declared, so it's refused.
    assert!(!host.configure_main_ambisonic(2));
    // Only ACN/SN3D (AmbiX): N3D and FuMa requests are refused (clap-validator asks).
    use nova::plugin::testing::clap_sys::ext::ambisonic::{
        CLAP_AMBISONIC_NORMALIZATION_MAXN, CLAP_AMBISONIC_NORMALIZATION_N3D,
        CLAP_AMBISONIC_ORDERING_FUMA,
    };
    assert!(!host.configure_main_ambisonic_as(
        1,
        CLAP_AMBISONIC_ORDERING_ACN,
        CLAP_AMBISONIC_NORMALIZATION_N3D
    ));
    assert!(!host.configure_main_ambisonic_as(
        1,
        CLAP_AMBISONIC_ORDERING_FUMA,
        CLAP_AMBISONIC_NORMALIZATION_MAXN
    ));
    assert!(host.configure_main_ambisonic_as(
        1,
        CLAP_AMBISONIC_ORDERING_ACN,
        CLAP_AMBISONIC_NORMALIZATION_SN3D
    ));
}

#[test]
fn a_user_preset_file_loads_through_clap_preset_load_and_keeps_bypass() {
    let mut host = host(512);
    // -12 dB, saved as the plugin saves a session.
    host.process(
        256,
        &ones(256),
        &[TestEvent::param(0, param::GAIN, gain(-12.0))],
        None,
    );
    let state: serde_json::Value = serde_json::from_slice(&host.save_state()).unwrap();
    let preset = serde_json::json!({
        "format": "nova-preset", "version": 1, "plugin": ID,
        "name": "Quieter", "category": "", "state": state,
    });
    let dir = std::env::temp_dir().join(format!("nova-user-preset-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("Quieter.novapreset");
    std::fs::write(&path, serde_json::to_vec(&preset).unwrap()).unwrap();
    // Back to 0 dB and bypassed; the preset restores the gain but leaves bypass alone.
    host.process(
        256,
        &ones(256),
        &[
            TestEvent::param(0, param::GAIN, gain(0.0)),
            TestEvent::param(0, param::BYPASS, 1.0),
        ],
        None,
    );
    assert!(host.load_preset_file(path.to_str().unwrap()));
    let loaded: serde_json::Value = serde_json::from_slice(&host.save_state()).unwrap();
    assert!((loaded["params"]["gain"].as_f64().unwrap() + 12.0).abs() < 1e-6);
    assert_eq!(
        loaded["params"]["bypass"].as_f64(),
        Some(1.0),
        "bypass untouched"
    );
    // Another plugin's preset is refused.
    let mut other = preset;
    other["plugin"] = "com.example.other".into();
    let other_path = dir.join("Other.novapreset");
    std::fs::write(&other_path, serde_json::to_vec(&other).unwrap()).unwrap();
    assert!(!host.load_preset_file(other_path.to_str().unwrap()));
    let _ = std::fs::remove_dir_all(&dir);
}
