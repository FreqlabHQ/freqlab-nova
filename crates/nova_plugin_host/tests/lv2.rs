//! LV2 hosting against a small fixture plugin (`tests/fixtures/lv2_gain.rs`): found by
//! the scan from its Turtle files, parameters from its control ports, audio with the
//! latency it reports, state, and a new instance at another sample rate.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "test-only FFI calls, not documented one by one"
)]

mod common;

use nova_graph::{EventBuffer, Node, ProcessContext};
use nova_plugin_host::{HostRequest, PluginFormat, create_instance, scan_file};

const BLOCK: usize = 64;
const GAIN: u32 = 2;
const DELAY: u32 = 3;

/// One block of `input` through `node`; the output.
fn run(node: &mut dyn Node, input: &[f32]) -> Vec<f32> {
    let inputs = vec![input.to_vec()];
    let mut outputs = vec![vec![0.0; input.len()]];
    let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
    let mut context = ProcessContext::new(
        input.len(),
        &inputs,
        &mut outputs,
        &events_in,
        &mut events_out,
        None,
    );
    node.process(&mut context);
    outputs.remove(0)
}

fn impulse() -> Vec<f32> {
    let mut input = vec![0.0; BLOCK];
    input[0] = 1.0;
    input
}

#[test]
fn an_lv2_plugin_is_scanned_loaded_and_run_with_its_latency() {
    let dir = common::scratch("lv2-gain");
    let (bundle, binary) = common::lv2_gain(&dir, "");
    let found = scan_file(&bundle, false).unwrap();
    let [description] = &found[..] else {
        panic!("{found:?}")
    };
    assert_eq!(description.format, PluginFormat::Lv2);
    assert_eq!(description.id, "urn:nova:test:lv2-gain");
    assert_eq!(description.name, "LV2 Gain");
    assert!(description.has_feature("audio-effect"));
    let ports = description.ports.as_ref().unwrap();
    assert_eq!(
        (
            ports.audio_inputs.as_slice(),
            ports.audio_outputs.as_slice()
        ),
        (&[1][..], &[1][..])
    );

    let mut plugin = create_instance(description, &Default::default()).unwrap();
    let params = plugin.params();
    let names: Vec<_> = params.iter().map(|p| (p.id, p.name.as_str())).collect();
    assert_eq!(names, [(GAIN, "Gain"), (DELAY, "Delay")]);
    assert_eq!(plugin.param_value(GAIN), Some(1.0));
    assert!(params[1].is_stepped(), "an integer port steps");
    plugin.set_param(GAIN, 0.5).unwrap();
    assert!(
        plugin.set_param(4, 1.0).is_err(),
        "an output isn't a parameter"
    );

    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    assert!(plugin.is_active());
    let out = run(node.as_mut(), &impulse());
    assert_eq!(out[0], 0.5);
    assert_eq!(node.latency(), 0);
    // A latency change shows at the next block, and the host is asked to restart.
    plugin.set_param(DELAY, 10.0).unwrap();
    let out = run(node.as_mut(), &impulse());
    assert_eq!(out[10], 0.5, "{out:?}");
    assert_eq!(node.latency(), 10);
    assert_eq!(plugin.poll(), [HostRequest::LatencyChanged]);
    assert!(plugin.poll().is_empty(), "once");
    let state = plugin.save_state().unwrap();
    drop(node);
    assert!(!plugin.is_active());

    // Another rate: a new instance, which reads the rate from the host's options.
    let mut other = create_instance(description, &Default::default()).unwrap();
    other.load_state(&state).unwrap();
    assert_eq!(other.param_value(GAIN), Some(0.5));
    let mut node = other.activate(44_100.0, BLOCK as u32).unwrap();
    // SAFETY: the fixture's test hook, from the library the host already loaded.
    let library = unsafe { libloading::Library::new(&binary) }.unwrap();
    let rate: libloading::Symbol<unsafe extern "C" fn() -> f32> =
        unsafe { library.get(b"nova_fixture_option_rate\0") }.unwrap();
    assert_eq!(unsafe { rate() }, 44_100.0);
    // The plugin's own state came too: it had run two blocks when saved.
    let restored: libloading::Symbol<unsafe extern "C" fn() -> i32> =
        unsafe { library.get(b"nova_fixture_restored_runs\0") }.unwrap();
    assert_eq!(unsafe { restored() }, 2);
    let out = run(node.as_mut(), &impulse());
    assert_eq!(out[10], 0.5, "the state's delay and gain");
    assert!(other.load_state(b"not a state").is_err());
}

#[test]
fn a_plugin_that_requires_what_the_host_lacks_isnt_listed() {
    let dir = common::scratch("lv2-lacking");
    let (bundle, _) = common::lv2_gain(
        &dir,
        "<urn:nova:test:lv2-gain> lv2:requiredFeature <urn:nova:test:unheard-of> .",
    );
    assert!(scan_file(&bundle, false).unwrap().is_empty());
}

#[test]
fn work_a_plugin_schedules_is_done_and_its_answer_comes_back() {
    let dir = common::scratch("lv2-worker");
    let (bundle, binary) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let mut plugin = create_instance(&description, &Default::default()).unwrap();
    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    // SAFETY: the fixture's test hook, from the library the host already loaded.
    let library = unsafe { libloading::Library::new(&binary) }.unwrap();
    let answered: libloading::Symbol<unsafe extern "C" fn() -> bool> =
        unsafe { library.get(b"nova_fixture_work_answered\0") }.unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    // The first block schedules it; the answer arrives after a later block's run.
    while !unsafe { answered() } {
        assert!(std::time::Instant::now() < deadline, "no answer");
        run(node.as_mut(), &impulse());
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}
