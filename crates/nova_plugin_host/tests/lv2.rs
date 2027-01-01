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

/// A parent of the platform's kind; the fixture UI only keeps it.
fn parent() -> raw_window_handle::RawWindowHandle {
    #[cfg(target_os = "macos")]
    return raw_window_handle::RawWindowHandle::AppKit(raw_window_handle::AppKitWindowHandle::new(
        std::ptr::NonNull::<std::ffi::c_void>::dangling(),
    ));
    #[cfg(windows)]
    return raw_window_handle::RawWindowHandle::Win32(raw_window_handle::Win32WindowHandle::new(
        std::num::NonZeroIsize::new(8).unwrap(),
    ));
    #[cfg(not(any(target_os = "macos", windows)))]
    raw_window_handle::RawWindowHandle::Xlib(raw_window_handle::XlibWindowHandle::new(8))
}

#[test]
fn the_plugins_own_ui_opens_in_the_hosts_window_and_sets_its_parameters() {
    use nova_plugin_host::InProcessPlugin;
    let dir = common::scratch("lv2-ui");
    let (bundle, binary) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    assert!(description.ports.as_ref().unwrap().has_gui);
    let mut plugin = InProcessPlugin::load(&description, &Default::default()).unwrap();
    assert!(plugin.has_editor());
    let size = plugin.open_editor(parent()).unwrap();
    assert_eq!(size, (320, 200), "the size it asked for");
    // SAFETY: the UI fixture's test hook, from the library the host already loaded.
    let ui = unsafe {
        libloading::Library::new(
            binary.with_file_name(
                binary
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .replace("lv2_gain", "lv2_gain_ui"),
            ),
        )
    }
    .unwrap();
    let seen: libloading::Symbol<unsafe extern "C" fn(*mut usize, *mut f32, *mut u32)> =
        unsafe { ui.get(b"nova_fixture_ui_seen\0") }.unwrap();
    let (mut given, mut gain, mut resized) = (0, 0.0, 0);
    unsafe { seen(&mut given, &mut gain, &mut resized) };
    assert_ne!(given, 0, "it was given the parent");
    assert_eq!(gain, 1.0, "it was sent the gain as it was");
    // Its first idle set the gain: the host hears of it and the plugin has it.
    let requests = plugin.hosted_mut().poll();
    assert!(
        requests.contains(&HostRequest::ParamChanged {
            id: GAIN,
            value: 1.5
        }),
        "{requests:?}"
    );
    assert_eq!(plugin.hosted().param_value(GAIN), Some(1.5));
    plugin.set_editor_size(640, 400).unwrap();
    unsafe { seen(&mut given, &mut gain, &mut resized) };
    assert_eq!(resized, 640 << 16 | 400);
    assert_eq!(plugin.editor_size(), Some((640, 400)));
    // Another rate makes the instance again: the UI, which holds the instance, is opened
    // again on the new one in the same window.
    let node = plugin
        .hosted_mut()
        .activate(44_100.0, BLOCK as u32)
        .unwrap();
    assert!(plugin.editor_size().is_some(), "still open");
    assert!(
        !plugin
            .hosted_mut()
            .poll()
            .contains(&HostRequest::GuiClosed { destroyed: true })
    );
    drop(node);
    plugin.close_editor();
    assert_eq!(plugin.editor_size(), None);
}
