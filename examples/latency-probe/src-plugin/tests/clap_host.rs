//! Nova's output guard, through the probe's real CLAP entry: a DSP that outputs NaN is
//! silenced, and bypass passes the clean input (NaN × 0 is still NaN, so a plain
//! crossfade wouldn't).

use nova::plugin::testing::{ClapTestHost, TestEvent};
use nova_latency_probe::nova_generated::param;

fn host() -> ClapTestHost {
    nova::test_host!(nova_latency_probe)
}

fn half(frames: usize) -> Vec<Vec<f32>> {
    vec![vec![0.5; frames]; 2]
}

#[test]
fn non_finite_output_is_silenced_and_bypass_passes_clean_audio() {
    let mut host = host();
    let out = host.process(256, &half(256), &[], None);
    assert!(out.audio[0].iter().all(|sample| *sample == 0.5));

    let out = host.process(
        256,
        &half(256),
        &[TestEvent::param(0, param::EMIT_NAN, 1.0)],
        None,
    );
    assert!(
        out.audio.iter().flatten().all(|sample| *sample == 0.0),
        "NaN from the DSP becomes silence"
    );

    // Bypass fades over 10 ms; once it's done, the input comes through untouched even
    // though the DSP still outputs NaN.
    host.process(
        256,
        &half(256),
        &[TestEvent::param(0, param::BYPASS, 1.0)],
        None,
    );
    for _ in 0..4 {
        host.process(256, &half(256), &[], None);
    }
    let out = host.process(256, &half(256), &[], None);
    assert!(
        out.audio.iter().flatten().all(|sample| *sample == 0.5),
        "bypassed: the dry input"
    );
}

#[test]
fn automation_splits_no_block_shorter_than_min_segment() {
    let mut host = host();
    // Latency changes at 0, 3, 6, 20 and 21: with MIN_SEGMENT = 8 the DSP sees [0, 20)
    // and [20, 256), not five blocks.
    // (An int parameter: hosts send plain values.)
    let mut events = vec![TestEvent::param(0, param::REPORT_SEGMENTS, 1.0)];
    events.extend(
        [0, 3, 6, 20, 21]
            .into_iter()
            .map(|time| TestEvent::param(time, param::LATENCY_FRAMES, time as f64)),
    );
    let out = host.process(256, &half(256), &events, None);
    let segments: Vec<f64> = out
        .params
        .iter()
        .filter(|(id, _)| *id == param::SEGMENT)
        .map(|(_, value)| *value)
        .collect();
    assert_eq!(segments, vec![20.0, 236.0], "segment lengths the DSP saw");
}

#[test]
fn a_latency_change_requests_a_restart_and_takes_effect_on_reactivation() {
    let mut host = host();
    host.process(256, &half(256), &[], None);
    assert_eq!(host.latency(), Some(0));
    let restarts = host.host_calls().restart_requested;
    host.process(
        256,
        &half(256),
        &[TestEvent::param(0, param::LATENCY_FRAMES, 64.0)],
        None,
    );
    assert_eq!(
        host.host_calls().restart_requested,
        restarts + 1,
        "asks the host to restart"
    );
    // The host restarts the plugin: deactivate, activate. Then the new latency is reported,
    // and the host was told during activation (CLAP latency.changed).
    let changed = host.host_calls().latency_changed;
    host.deactivate();
    host.activate(48_000.0, 1, 512);
    assert_eq!(host.latency(), Some(64));
    assert_eq!(host.host_calls().latency_changed, changed + 1);
    // The audio is delayed by what's reported.
    let mut impulse = vec![vec![0.0; 256]; 2];
    impulse[0][0] = 1.0;
    let out = host.process(256, &impulse, &[], None);
    assert_eq!(
        out.audio[0].iter().position(|sample| *sample == 1.0),
        Some(64)
    );
}

#[test]
fn the_dsp_sees_the_hosts_offline_render_mode() {
    let mut host = host();
    let offline = |host: &mut ClapTestHost| {
        let out = host.process(64, &half(64), &[], None);
        out.params
            .iter()
            .rev()
            .find(|(id, _)| *id == param::OFFLINE)
            .map(|(_, value)| *value)
    };
    // Outputs are sent when they change; realtime is the default (0), so nothing yet.
    assert_eq!(offline(&mut host), None);
    assert!(host.set_offline(true));
    assert_eq!(offline(&mut host), Some(1.0));
    assert!(host.set_offline(false));
    assert_eq!(offline(&mut host), Some(0.0));
}

#[test]
fn note_names_reach_the_host() {
    let host = host();
    assert_eq!(
        host.note_names(),
        vec![(36, -1, "Kick".to_string()), (38, 9, "Snare".to_string())]
    );
}

#[test]
fn a_dsp_whose_state_went_nan_is_reset_and_recovers() {
    let mut host = host();
    // A 64-sample delay whose whole line becomes NaN for one block.
    host.process(
        256,
        &half(256),
        &[TestEvent::param(0, param::LATENCY_FRAMES, 64.0)],
        None,
    );
    let out = host.process(
        256,
        &half(256),
        &[TestEvent::param(0, param::EMIT_NAN, 1.0)],
        None,
    );
    assert!(out.audio.iter().flatten().all(|sample| *sample == 0.0));
    // Switched off: Nova reset the DSP when it saw the NaN, so the line is clean, not
    // still full of NaN (which would mute this block too).
    let out = host.process(
        256,
        &half(256),
        &[TestEvent::param(0, param::EMIT_NAN, 0.0)],
        None,
    );
    assert!(out.audio.iter().flatten().all(|sample| sample.is_finite()));
    assert!(
        out.audio[0][..64].iter().all(|sample| *sample == 0.0),
        "the reset line starts silent"
    );
    assert!(
        out.audio[0][64..].iter().all(|sample| *sample == 0.5),
        "then the delayed input"
    );
}

/// The value of output parameter `id` in a block, if the plugin sent one.
fn output(out: &nova::plugin::testing::TestOutput, id: u32) -> Option<f64> {
    out.params
        .iter()
        .rev()
        .find(|(param, _)| *param == id)
        .map(|(_, value)| *value)
}

#[test]
fn the_dsp_is_told_which_wrapper_it_runs_in() {
    // A plain CLAP host: native CLAP.
    let mut host = host();
    let out = host.process(
        64,
        &half(64),
        &[TestEvent::param(0, param::REPORT_SEGMENTS, 1.0)],
        None,
    );
    assert_eq!(
        output(&out, param::WRAPPER),
        None,
        "CLAP is the default (0)"
    );
    // clap-wrapper's host-information extension names the format, whatever the host name.
    for (flavor, expected) in [
        ("vst3", 1.0),
        ("auv2", 2.0),
        ("aax", 3.0),
        ("standalone", 4.0),
    ] {
        // SAFETY: `clap_entry!` gives this crate's static CLAP entry.
        let mut host = unsafe {
            ClapTestHost::wrapped(
                nova::clap_entry!(nova_latency_probe),
                "com.freqlab.nova-latency-probe",
                flavor,
            )
        };
        host.activate(48_000.0, 1, 512);
        let out = host.process(
            64,
            &half(64),
            &[TestEvent::param(0, param::REPORT_SEGMENTS, 1.0)],
            None,
        );
        assert_eq!(output(&out, param::WRAPPER), Some(expected), "{flavor}");
    }
}

#[test]
fn a_clap_reset_clears_the_dsp() {
    let mut host = host();
    host.process(
        64,
        &half(64),
        &[TestEvent::param(0, param::LATENCY_FRAMES, 100.0)],
        None,
    );
    // 64 samples of 0.5 are in the delay line, 100 samples deep.
    host.process(64, &half(64), &[], None);
    host.reset();
    // Without the reset, samples 36.. of this block would be the 0.5s from before.
    let out = host.process(128, &[vec![0.0; 128], vec![0.0; 128]], &[], None);
    assert!(
        out.audio.iter().flatten().all(|sample| *sample == 0.0),
        "Dsp::reset ran: the delay line is empty"
    );
    // And the reset plugin keeps working.
    let out = host.process(256, &half(256), &[], None);
    assert_eq!(out.audio[0][255], 0.5);
}

#[test]
fn the_main_thread_side_idles_on_host_callbacks_and_reaches_the_dsp() {
    let mut host = host();
    // The worker asks for main-thread callbacks about 20 times a second, one at a time.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut idles = 0;
    while idles < 3 && std::time::Instant::now() < deadline {
        if host.run_main_thread() {
            idles += 1;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(idles, 3, "on_main_thread ran for three requested callbacks");
    assert!(host.host_calls().callback_requested >= 3);
    // Each idle sent the DSP a message: they arrive at the next block.
    let out = host.process(
        64,
        &half(64),
        &[TestEvent::param(0, param::REPORT_SEGMENTS, 1.0)],
        None,
    );
    assert_eq!(output(&out, param::IDLE_TICKS), Some(3.0));
}

#[test]
fn the_processing_load_is_measured_and_reaches_the_main_thread() {
    let mut host = host();
    for _ in 0..20 {
        host.process(512, &half(512), &[], None);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !host.run_main_thread() {
        assert!(
            std::time::Instant::now() < deadline,
            "no main-thread callback"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let out = host.process(
        64,
        &half(64),
        &[TestEvent::param(0, param::REPORT_SEGMENTS, 1.0)],
        None,
    );
    let load = output(&out, param::CPU_LOAD).expect("a load was reported");
    assert!(load > 0.0 && load < 1.0, "load {load}");
}

#[test]
fn transport_requests_reach_the_host_from_the_main_thread() {
    let mut host = host();
    host.process(
        64,
        &[],
        &[TestEvent::param(0, param::REQUEST_TRANSPORT, 1.0)],
        None,
    );
    assert!(
        host.take_transport_requests().is_empty(),
        "not from the audio thread"
    );
    assert!(
        host.run_main_thread(),
        "the plugin asked for a main-thread callback"
    );
    assert_eq!(host.take_transport_requests(), ["jump 4", "continue"]);
    // Once per switch-on, not every block.
    host.process(64, &[], &[], None);
    host.run_main_thread();
    assert!(host.take_transport_requests().is_empty());
}

/// The last value the plugin reported for read-only parameter `id` in `out`.
fn reported(out: &nova::plugin::testing::TestOutput, id: u32) -> Option<f64> {
    out.params
        .iter()
        .rev()
        .find(|(param, _)| *param == id)
        .map(|(_, value)| *value)
}

#[test]
fn the_runtime_hooks_reach_the_dsp_and_the_host() {
    let mut host = nova::test_host!(nova_latency_probe, inactive);
    assert_eq!(host.hard_realtime(), Some(true), "Dsp::HARD_REALTIME");
    host.activate(48_000.0, 32, 512);
    // The test outputs report while `report_segments` is on.
    let out = host.process(
        64,
        &[],
        &[TestEvent::param(0, param::REPORT_SEGMENTS, 1.0)],
        None,
    );
    assert_eq!(
        reported(&out, param::MIN_BLOCK),
        Some(32.0),
        "DspContext::min_block"
    );
    // Stop and start processing: the DSP hears the stop.
    host.sleep_and_wake();
    let out = host.process(64, &[], &[], None);
    assert_eq!(reported(&out, param::STOPS), Some(1.0));
    // Block::request_restart asks the host once.
    let before = host.host_calls().restart_requested;
    host.process(
        64,
        &[],
        &[TestEvent::param(0, param::REQUEST_RESTART, 1.0)],
        None,
    );
    host.process(64, &[], &[], None);
    assert_eq!(host.host_calls().restart_requested, before + 1);
}

#[test]
fn hidden_parameters_are_hidden_from_the_host() {
    use nova::plugin::testing::clap_sys::ext::params::{
        CLAP_PARAM_IS_HIDDEN, CLAP_PARAM_IS_READONLY,
    };
    let host = host();
    // plugin.toml `hidden = true`.
    let emit_nan = host.param_info(param::EMIT_NAN).expect("a parameter");
    assert_ne!(emit_nan.flags & CLAP_PARAM_IS_HIDDEN, 0);
    let stops = host.param_info(param::STOPS).expect("a parameter");
    assert_ne!(stops.flags & CLAP_PARAM_IS_HIDDEN, 0);
    assert_ne!(stops.flags & CLAP_PARAM_IS_READONLY, 0);
    // The latency parameter isn't hidden.
    let latency = host.param_info(param::LATENCY_FRAMES).expect("a parameter");
    assert_eq!(latency.flags & CLAP_PARAM_IS_HIDDEN, 0);
}

#[test]
fn the_plugin_changes_its_own_bus_set_and_the_host_rescans() {
    use nova::plugin::testing::clap_sys::ext::audio_ports::CLAP_AUDIO_PORTS_RESCAN_LIST;
    let mut host = host();
    assert_eq!(host.output_ports(), &[2, 2], "Main + Aux by default");
    // The switch reaches the main-thread side, which asks for "Main only". The plugin is
    // active, so it asks for a restart first and changes nothing yet.
    host.process(
        64,
        &half(64),
        &[TestEvent::param(0, param::MAIN_ONLY, 1.0)],
        None,
    );
    for _ in 0..200 {
        host.process(64, &half(64), &[], None);
        host.run_main_thread();
        std::thread::sleep(std::time::Duration::from_millis(10));
        if host.host_calls().restart_requested > 0 {
            break;
        }
    }
    assert!(
        host.host_calls().restart_requested > 0,
        "a restart was asked for"
    );
    assert_eq!(
        host.host_calls().audio_ports_rescanned,
        0,
        "not while active"
    );
    assert_eq!(host.output_ports(), &[2, 2]);
    // The host restarts it: on deactivate the set changes and the ports are rescanned.
    host.deactivate();
    let calls = host.host_calls();
    assert_eq!(calls.audio_ports_rescanned, 1);
    assert_ne!(
        calls.audio_ports_rescan_flags & CLAP_AUDIO_PORTS_RESCAN_LIST,
        0
    );
    assert_eq!(host.output_ports(), &[2], "Aux Out is gone");
    assert_eq!(host.current_audio_ports_config(), Some(1));
    host.activate(48_000.0, 1, 512);
    let out = host.process(64, &half(64), &[], None);
    assert_eq!(out.ports.len(), 1, "the main output still plays");
    // And back: the same restart, then both outputs again.
    host.process(
        64,
        &half(64),
        &[TestEvent::param(0, param::MAIN_ONLY, 0.0)],
        None,
    );
    for _ in 0..200 {
        host.process(64, &half(64), &[], None);
        host.run_main_thread();
        std::thread::sleep(std::time::Duration::from_millis(10));
        if host.host_calls().restart_requested > 1 {
            break;
        }
    }
    assert!(host.host_calls().restart_requested > 1);
    host.deactivate();
    assert_eq!(host.host_calls().audio_ports_rescanned, 2);
    assert_eq!(host.output_ports(), &[2, 2]);
}

#[test]
fn parameter_info_flags_and_reversed_ranges_reach_the_host() {
    let host = host();
    assert_eq!(
        host.param_info_flags(param::FLAGS_PROBE),
        Some(1 | 2 | 4 | 8)
    );
    assert_eq!(host.param_info_flags(param::LATENCY_FRAMES), Some(0));
    assert_eq!(
        host.param_info_flags(0x7fff_fff0),
        None,
        "unknown parameter"
    );
    // Reversed: the host's normalised default runs from the maximum (plain 2 of 0..10).
    let info = host.param_info(param::FLAGS_PROBE).unwrap();
    assert!((info.default - 0.8).abs() < 1e-9, "{}", info.default);
}

#[test]
fn the_hosts_track_reaches_the_main_thread_side() {
    let mut host = host();
    let idle = |host: &mut ClapTestHost| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !host.run_main_thread() {
            assert!(
                std::time::Instant::now() < deadline,
                "no main-thread callback"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let out = host.process(
            64,
            &half(64),
            &[TestEvent::param(0, param::REPORT_SEGMENTS, 1.0)],
            None,
        );
        output(&out, param::TRACK_RED)
    };
    // No track-info from this host yet: the output stays at its default (-1), so the
    // plugin sends nothing for it.
    assert!(matches!(idle(&mut host), None | Some(-1.0)));
    // CLAP track-info: the host reports a track and says it changed.
    host.set_track("Lead Vox", [200, 10, 20, 255]);
    assert_eq!(idle(&mut host), Some(200.0));
    host.set_track("Lead Vox", [17, 10, 20, 255]);
    assert_eq!(idle(&mut host), Some(17.0), "recoloured");
}
