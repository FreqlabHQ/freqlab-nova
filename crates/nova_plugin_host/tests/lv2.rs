//! LV2 hosting against a small fixture plugin (`tests/fixtures/lv2_gain.rs`): found by
//! the scan from its Turtle files, parameters from its control ports, audio with the
//! latency it reports, state, and a new instance at another sample rate; CV ports as
//! buses against another (`tests/fixtures/lv2_cv.rs`).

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
use nova_plugin_host::{
    HostRequest, PluginFormat, PortLayout, PortShape, create_instance, scan_file,
};

const BLOCK: usize = 64;
const GAIN: u32 = 2;
const DELAY: u32 = 3;
/// The patch parameter `#trim`.
const TRIM: u32 = 0x4000_0000;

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
    assert_eq!(names, [(GAIN, "Gain"), (DELAY, "Delay"), (TRIM, "Trim")]);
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
    // A patch parameter goes to the plugin as a message; the plugin's report comes back.
    assert_eq!(plugin.param_value(TRIM), Some(1.0));
    plugin.set_param(TRIM, 0.5).unwrap();
    let out = run(node.as_mut(), &impulse());
    assert_eq!(out[10], 0.25, "trimmed: {out:?}");
    assert_eq!(
        plugin.poll(),
        [HostRequest::ParamChanged {
            id: TRIM,
            value: 0.5
        }]
    );
    assert_eq!(plugin.param_value(TRIM), Some(0.5));
    plugin.set_param(TRIM, 1.0).unwrap();
    run(node.as_mut(), &impulse());
    plugin.poll();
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
    // The plugin's own state came too: it had run four blocks when saved.
    let restored: libloading::Symbol<unsafe extern "C" fn() -> i32> =
        unsafe { library.get(b"nova_fixture_restored_runs\0") }.unwrap();
    assert_eq!(unsafe { restored() }, 4);
    let out = run(node.as_mut(), &impulse());
    assert_eq!(out[10], 0.5, "the state's delay and gain");
    assert!(other.load_state(b"not a state").is_err());
}

#[test]
fn cv_ports_are_buses_after_the_audio_ones_and_carry_signal() {
    let dir = common::scratch("lv2-cv");
    let bundle = common::lv2_cv(&dir);
    let found = scan_file(&bundle, false).unwrap();
    let [description] = &found[..] else {
        panic!("{found:?}")
    };
    let ports = description.ports.as_ref().unwrap();
    assert_eq!(
        (
            ports.audio_inputs.as_slice(),
            ports.audio_outputs.as_slice()
        ),
        (&[1, 1][..], &[1, 1][..])
    );
    assert!(description.has_feature("audio-effect"));
    assert!(description.has_feature("mono"), "from the audio bus");

    let mut plugin = create_instance(description, &Default::default()).unwrap();
    let cv = PortShape {
        channels: 1,
        layout: PortLayout::Channels,
    };
    let shapes = plugin.port_shapes();
    assert_eq!(shapes.inputs, [PortShape::of_channels(1), cv.clone()]);
    assert_eq!(shapes.outputs, [PortShape::of_channels(1), cv]);

    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    let layout = node.layout();
    assert_eq!((layout.audio_inputs, layout.audio_outputs), (2, 2));
    let audio: Vec<f32> = (0..BLOCK).map(|frame| frame as f32 / 100.0).collect();
    let voltage: Vec<f32> = (0..BLOCK).map(|frame| 1.0 - frame as f32 / 50.0).collect();
    let inputs = vec![audio.clone(), voltage.clone()];
    let mut outputs = vec![vec![0.0; BLOCK]; 2];
    let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
    let mut context = ProcessContext::new(
        BLOCK,
        &inputs,
        &mut outputs,
        &events_in,
        &mut events_out,
        None,
    );
    node.process(&mut context);
    assert_eq!(outputs[0], audio, "the audio bus passes through");
    let doubled: Vec<f32> = voltage.iter().map(|value| value * 2.0).collect();
    assert_eq!(outputs[1], doubled, "the CV bus comes back doubled");

    // Fewer channels than buses: the CV input is silent, its output goes nowhere.
    let inputs = vec![audio.clone()];
    let mut outputs = vec![vec![0.0; BLOCK]];
    let mut context = ProcessContext::new(
        BLOCK,
        &inputs,
        &mut outputs,
        &events_in,
        &mut events_out,
        None,
    );
    node.process(&mut context);
    assert_eq!(outputs[0], audio);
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
fn a_preset_sets_the_ports_and_gives_the_plugin_its_state() {
    let dir = common::scratch("lv2-preset-state");
    let (bundle, binary) = common::lv2_gain(&dir, "");
    let mut manifest = std::fs::read_to_string(bundle.join("manifest.ttl")).unwrap();
    manifest.push_str(
        "@prefix pset: <http://lv2plug.in/ns/ext/presets#> .\n\
         @prefix state: <http://lv2plug.in/ns/ext/state#> .\n\
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
         <urn:nova:test:lv2-gain#ran> a pset:Preset ; lv2:appliesTo <urn:nova:test:lv2-gain> ;\n\
           rdfs:label \"Ran\" ;\n\
           lv2:port [ lv2:symbol \"gain\" ; pset:value 0.75 ] ;\n\
           state:state [ <urn:nova:test:lv2-gain#runs> \"42\"^^xsd:int ] .\n",
    );
    std::fs::write(bundle.join("manifest.ttl"), manifest).unwrap();
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let mut plugin = create_instance(&description, &Default::default()).unwrap();
    let presets = plugin.presets();
    let [preset] = &presets[..] else {
        panic!("{presets:?}")
    };
    assert_eq!(preset.name, "Ran");
    plugin.load_preset(&preset.preset).unwrap();
    assert_eq!(plugin.param_value(GAIN), Some(0.75));
    // SAFETY: the fixture's test hook, from the library the host already loaded.
    let library = unsafe { libloading::Library::new(&binary) }.unwrap();
    let restored: libloading::Symbol<unsafe extern "C" fn() -> i32> =
        unsafe { library.get(b"nova_fixture_restored_runs\0") }.unwrap();
    assert_eq!(unsafe { restored() }, 42, "the preset's state");
}

#[test]
fn more_changes_than_the_queue_holds_arrive_as_the_last_values() {
    let dir = common::scratch("lv2-many-changes");
    let (bundle, _) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let mut plugin = create_instance(&description, &Default::default()).unwrap();
    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    // A state with hundreds of ports, say, between two blocks.
    for step in 0..5000 {
        plugin
            .set_param(GAIN, if step % 2 == 0 { 2.0 } else { 0.25 })
            .unwrap();
    }
    let out = run(node.as_mut(), &impulse());
    assert_eq!(out[0], 0.25);
    assert_eq!(plugin.param_value(GAIN), Some(0.25));
}

#[test]
fn automation_sets_ports_and_patch_parameters_and_the_host_keeps_their_values() {
    use nova_graph::{Event, EventKind, NoteTarget};

    let dir = common::scratch("lv2-automation");
    let (bundle, _) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let mut plugin = create_instance(&description, &Default::default()).unwrap();
    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    let mut events_in = EventBuffer::default();
    for (param_id, value) in [
        (GAIN, 9.0),  // past its maximum of 2
        (DELAY, 2.6), // an integer port
        (4, 50.0),    // the latency output, not a parameter
        (TRIM, 0.5),  // a patch parameter
    ] {
        events_in.push(Event {
            time: 0,
            kind: EventKind::ParamValue {
                param_id,
                note: NoteTarget::ALL,
                value,
            },
        });
    }
    let inputs = vec![impulse()];
    let mut outputs = vec![vec![0.0; BLOCK]];
    let mut events_out = EventBuffer::default();
    let mut context = ProcessContext::new(
        BLOCK,
        &inputs,
        &mut outputs,
        &events_in,
        &mut events_out,
        None,
    );
    node.process(&mut context);
    assert_eq!(
        outputs[0][3],
        2.0 * 0.5,
        "clamped, rounded, trimmed: {:?}",
        outputs[0]
    );
    assert_eq!(plugin.param_value(GAIN), Some(2.0));
    assert_eq!(plugin.param_value(DELAY), Some(3.0));
    assert_eq!(
        node.latency(),
        3,
        "the plugin's own report, not the event's"
    );
    plugin.poll();
    assert_eq!(plugin.param_value(TRIM), Some(0.5));
    // Saved mid-automation, the state has the automated values.
    let state = plugin.save_state().unwrap();
    let mut other = create_instance(&description, &Default::default()).unwrap();
    other.load_state(&state).unwrap();
    assert_eq!(other.param_value(GAIN), Some(2.0));

    // A change queued for a node that goes before its next block reaches the next one.
    plugin.set_param(GAIN, 0.25).unwrap();
    drop(node);
    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    let out = run(node.as_mut(), &impulse());
    assert_eq!(out[3], 0.25 * 0.5, "{out:?}");
}

#[test]
fn the_host_tells_the_plugin_where_its_transport_is_when_it_does_more_than_play_on() {
    use nova_graph::Transport;

    let dir = common::scratch("lv2-transport");
    let (bundle, binary) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let mut plugin = create_instance(&description, &Default::default()).unwrap();
    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    // SAFETY: the fixture's test hook, from the library the host already loaded.
    let library = unsafe { libloading::Library::new(&binary) }.unwrap();
    let heard: libloading::Symbol<unsafe extern "C" fn(*mut f32, *mut f32) -> u32> =
        unsafe { library.get(b"nova_fixture_positions\0") }.unwrap();
    let heard = || {
        let (mut tempo, mut speed) = (0.0, 0.0);
        let count = unsafe { heard(&mut tempo, &mut speed) };
        (count, tempo, speed)
    };
    let mut block = |transport: &Transport| {
        let inputs = vec![impulse()];
        let mut outputs = vec![vec![0.0; BLOCK]];
        let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
        let mut context = ProcessContext::new(
            BLOCK,
            &inputs,
            &mut outputs,
            &events_in,
            &mut events_out,
            Some(transport),
        );
        node.process(&mut context);
    };
    let at = |frame: usize, playing| {
        let seconds = frame as f64 / 48_000.0;
        Transport {
            playing,
            tempo: Some(120.0),
            position_seconds: Some(seconds),
            position_beats: Some(seconds * 2.0),
            time_signature: Some((4, 4)),
            ..Transport::default()
        }
    };
    // Playing on for three blocks: told once, at the start.
    for index in 0..3 {
        block(&at(index * BLOCK, true));
    }
    assert_eq!(heard(), (1, 120.0, 1.0));
    // Stopped: told again.
    block(&at(3 * BLOCK, false));
    block(&at(3 * BLOCK, false));
    assert_eq!(heard(), (2, 120.0, 0.0));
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
        std::num::NonZeroIsize::MAX,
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
    assert!(!plugin.editor_has_own_window());
    assert!(plugin.set_editor_scale(2.0));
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
    let touched: Vec<_> = requests
        .iter()
        .filter(|request| matches!(request, HostRequest::ParamGesture { .. }))
        .collect();
    assert_eq!(
        touched,
        [
            &HostRequest::ParamGesture {
                id: GAIN,
                begin: true
            },
            &HostRequest::ParamGesture {
                id: GAIN,
                begin: false
            }
        ]
    );
    // It takes sizes (ui:resize) and doesn't say it has one: the host resizes it freely.
    let hints = plugin.editor_resize_hints().unwrap();
    assert!(hints.horizontal && hints.vertical);
    assert_eq!(plugin.adjust_editor_size(640, 400), (640, 400));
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
    // The atom the UI sent goes through the plugin, which sends it back to the UI.
    let mut node = node;
    run(node.as_mut(), &impulse());
    assert!(
        !plugin
            .hosted_mut()
            .poll()
            .contains(&HostRequest::GuiClosed { destroyed: true })
    );
    let protocol: libloading::Symbol<
        unsafe extern "C" fn(*mut u32, *mut bool, *mut f32, *mut u8) -> usize,
    > = unsafe { ui.get(b"nova_fixture_ui_protocol\0") }.unwrap();
    let (mut gain_port, mut reached_state, mut scale, mut echoed) = (0, false, 0.0, [0; 16]);
    let length = unsafe {
        protocol(
            &mut gain_port,
            &mut reached_state,
            &mut scale,
            echoed.as_mut_ptr(),
        )
    };
    assert_eq!(&echoed[..length], b"hello\0");
    assert_eq!(gain_port, GAIN, "the port map found the gain port");
    assert!(reached_state, "data access reached the plugin's extensions");
    assert_eq!(scale, 2.0);
    drop(node);
    plugin.close_editor();
    assert_eq!(plugin.editor_size(), None);
}

#[test]
fn a_ui_with_a_window_of_its_own_is_shown_run_and_ended() {
    use nova_plugin_host::InProcessPlugin;
    let dir = common::scratch("lv2-external-ui");
    let (bundle, binary) = common::lv2_gain_with_ui(&dir, "", "a kx:Widget", "external");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    assert!(description.ports.as_ref().unwrap().has_gui);
    let mut plugin = InProcessPlugin::load(&description, &Default::default()).unwrap();
    assert!(plugin.has_editor());
    assert!(plugin.editor_has_own_window());
    // SAFETY: the UI fixture's test hook, as above.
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
    let seen: libloading::Symbol<unsafe extern "C" fn(*mut [u32; 4])> =
        unsafe { ui.get(b"nova_fixture_external_seen\0") }.unwrap();
    let counts = || {
        let mut counts = [0; 4];
        unsafe { seen(&mut counts) };
        counts
    };
    let closed = HostRequest::GuiClosed { destroyed: true };

    // Closed by the host: hidden, then ended.
    plugin.open_editor(parent()).unwrap();
    assert_eq!(counts(), [1, 0, 0, 0], "shown");
    assert!(!plugin.hosted_mut().poll().contains(&closed));
    assert_eq!(counts(), [1, 1, 0, 0], "run when polled");
    plugin.close_editor();
    assert_eq!(counts(), [1, 1, 1, 1]);

    // Closed by the user (on its second run): ended, not hidden again.
    plugin.open_editor(parent()).unwrap();
    assert!(!plugin.hosted_mut().poll().contains(&closed));
    assert!(plugin.hosted_mut().poll().contains(&closed));
    assert_eq!(counts(), [2, 3, 1, 2]);
    assert_eq!(plugin.editor_size(), None);
}

#[cfg(target_os = "linux")]
#[test]
fn a_gtk_ui_opens_out_of_process_in_the_hosts_x11_window() {
    use std::time::{Duration, Instant};

    use nova_plugin_host::{HostInfo, InProcessPlugin, RemoteOptions, RemotePlugin};
    use raw_window_handle::{RawWindowHandle, XlibWindowHandle};
    use x11::xlib;

    if std::env::var_os("DISPLAY").is_none() {
        println!("a Gtk UI needs an X server: run under xvfb-run");
        return;
    }
    let gtk = [
        "/usr/lib/libgtk-3.so.0",
        "/usr/lib64/libgtk-3.so.0",
        "/usr/lib/x86_64-linux-gnu/libgtk-3.so.0",
        "/usr/lib/aarch64-linux-gnu/libgtk-3.so.0",
    ];
    if !gtk.iter().any(|path| std::path::Path::new(path).exists()) {
        println!("skipped: Gtk 3 isn't installed");
        return;
    }
    let dir = common::scratch("lv2-gtk-ui");
    let (bundle, _) = common::lv2_gain_with_ui(&dir, "", "a ui:Gtk3UI", "gtk");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    assert!(description.ports.as_ref().unwrap().has_gui);

    let display = unsafe { xlib::XOpenDisplay(std::ptr::null()) };
    assert!(!display.is_null());
    let window = unsafe {
        let root = xlib::XDefaultRootWindow(display);
        let window = xlib::XCreateSimpleWindow(display, root, 0, 0, 400, 300, 0, 0, 0);
        xlib::XMapWindow(display, window);
        xlib::XSync(display, 0);
        window
    };
    // The host window's children, and how many of them are shown.
    let children = || {
        let (mut root, mut parent) = (0, 0);
        let mut children: *mut xlib::Window = std::ptr::null_mut();
        let mut count = 0;
        let mut shown = 0;
        unsafe {
            xlib::XSync(display, 0);
            xlib::XQueryTree(
                display,
                window,
                &mut root,
                &mut parent,
                &mut children,
                &mut count,
            );
            if !children.is_null() {
                for child in std::slice::from_raw_parts(children, count as usize) {
                    let mut attributes: xlib::XWindowAttributes = std::mem::zeroed();
                    if xlib::XGetWindowAttributes(display, *child, &mut attributes) != 0
                        && attributes.map_state == xlib::IsViewable
                    {
                        shown += 1;
                    }
                }
                xlib::XFree(children.cast());
            }
        }
        (count, shown)
    };
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };

    // The host's own process runs no Gtk.
    let mut local = InProcessPlugin::load(&description, &HostInfo::default()).unwrap();
    let refused = local
        .open_editor(RawWindowHandle::Xlib(XlibWindowHandle::new(window)))
        .unwrap_err();
    assert!(refused.to_string().contains("Gtk"), "{refused}");
    drop(local);

    // The helper does: the label goes in a plug in the host's window.
    let focus = dir.join("focus");
    let mut options = RemoteOptions::new(env!("CARGO_BIN_EXE_nova-plugin-scanner"));
    options
        .envs
        .push(("NOVA_LV2_FIXTURE_FOCUS".into(), focus.clone().into()));
    let mut remote = RemotePlugin::load(&description, &HostInfo::default(), options).unwrap();
    assert!(remote.has_gui());
    let (width, height) = remote.embed_editor(window as u64).unwrap();
    assert!(
        width > 0 && height > 0,
        "the label's size: {width} × {height}"
    );
    assert!(!remote.editor_has_own_window());
    // Shown too: with no Gtk socket to map it, a plug stays unmapped and nothing draws.
    wait_for("the plug shown in the host's window", &|| children().1 > 0);
    // The host told the plug what a Gtk socket would: it takes the keyboard.
    wait_for("the plug to have the focus", &|| {
        std::fs::read_to_string(&focus).is_ok_and(|text| text == "1")
    });
    remote.close_editor().unwrap();
    wait_for("the plug to go", &|| children().0 == 0);
    drop(remote);
    unsafe {
        xlib::XDestroyWindow(display, window);
        xlib::XCloseDisplay(display);
    }
}

/// The fixture's test hook `name`, taking `A`, from the library the host loaded.
#[allow(
    clippy::unwrap_used,
    reason = "a test helper fails by panicking, as the tests calling it do"
)]
fn hook<A>(binary: &std::path::Path, name: &[u8], argument: A) {
    // SAFETY: the fixture's test hooks, from the library the host already loaded.
    let library = unsafe { libloading::Library::new(binary) }.unwrap();
    let call: libloading::Symbol<unsafe extern "C" fn(A)> = unsafe { library.get(name) }.unwrap();
    unsafe { call(argument) };
}

#[test]
fn automation_inside_a_block_takes_effect_at_its_frame() {
    use nova_graph::{Event, EventKind, NoteTarget};

    let dir = common::scratch("lv2-sample-accurate");
    let (bundle, _) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let mut plugin = create_instance(&description, &Default::default()).unwrap();
    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    let mut events_in = EventBuffer::default();
    for (time, param_id, value) in [
        (20, GAIN, 0.5),
        (30, TRIM, 0.5),
        (40, GAIN, 2.0),
        // Past the block: for the next one.
        (BLOCK as u32, DELAY, 7.0),
    ] {
        events_in.push(Event {
            time,
            kind: EventKind::ParamValue {
                param_id,
                note: NoteTarget::ALL,
                value,
            },
        });
    }
    let inputs = vec![vec![1.0; BLOCK]];
    let mut outputs = vec![vec![0.0; BLOCK]];
    let mut events_out = EventBuffer::default();
    let mut context = ProcessContext::new(
        BLOCK,
        &inputs,
        &mut outputs,
        &events_in,
        &mut events_out,
        None,
    );
    node.process(&mut context);
    let out = &outputs[0];
    assert!(out[..20].iter().all(|x| *x == 1.0), "{out:?}");
    assert!(out[20..30].iter().all(|x| *x == 0.5), "{out:?}");
    assert!(
        out[30..40].iter().all(|x| *x == 0.25),
        "the trim too: {out:?}"
    );
    assert!(out[40..].iter().all(|x| *x == 1.0), "{out:?}");
    assert_eq!(plugin.param_value(GAIN), Some(2.0));
    assert_eq!(plugin.param_value(DELAY), Some(7.0), "not lost");
}

#[test]
fn a_state_change_the_plugin_announces_marks_the_state_dirty() {
    let dir = common::scratch("lv2-state-changed");
    let (bundle, binary) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let mut plugin = create_instance(&description, &Default::default()).unwrap();
    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    run(node.as_mut(), &impulse());
    assert!(!plugin.poll().contains(&HostRequest::StateDirty));
    hook(&binary, b"nova_fixture_touch_state\0", ());
    run(node.as_mut(), &impulse());
    assert!(plugin.poll().contains(&HostRequest::StateDirty));
    assert!(!plugin.poll().contains(&HostRequest::StateDirty), "once");
}

#[test]
fn nan_output_is_silenced_and_reported_as_the_other_formats_do() {
    let dir = common::scratch("lv2-nan");
    let (bundle, binary) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let mut plugin = create_instance(&description, &Default::default()).unwrap();
    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    hook(&binary, b"nova_fixture_spew_nan\0", true);
    let out = run(node.as_mut(), &impulse());
    hook(&binary, b"nova_fixture_spew_nan\0", false);
    assert!(out.iter().all(|x| *x == 0.0), "{out:?}");
    let requests = plugin.poll();
    assert!(
        requests.contains(&HostRequest::Fault(
            nova_plugin_host::PluginFault::NonFiniteOutput { blocks: 1 }
        )),
        "{requests:?}"
    );
    assert_eq!(run(node.as_mut(), &impulse())[0], 1.0, "called on after");
}

#[test]
fn an_lv2_plugin_has_the_default_tail_as_an_estimate() {
    let dir = common::scratch("lv2-tail");
    let (bundle, _) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let plugin = create_instance(&description, &Default::default()).unwrap();
    assert_eq!(
        plugin.tail(48_000.0),
        Some(nova_plugin_host::Tail::Samples(96_000))
    );
    assert!(plugin.tail_is_estimate());
}

#[test]
fn typed_text_becomes_a_value_through_the_ports_description() {
    let dir = common::scratch("lv2-text");
    let (bundle, _) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let plugin = create_instance(&description, &Default::default()).unwrap();
    assert_eq!(plugin.text_to_param(DELAY, " 12 "), Some(12.0));
    assert_eq!(plugin.text_to_param(GAIN, "0.5"), Some(0.5));
    assert_eq!(plugin.text_to_param(TRIM, "0.25"), Some(0.25));
    assert_eq!(plugin.text_to_param(GAIN, "loud"), None);
    assert_eq!(plugin.text_to_param(4, "1"), None, "the latency output");
    let gain = plugin
        .params()
        .into_iter()
        .find(|param| param.id == GAIN)
        .unwrap();
    assert!(gain.is_automatable());
}

#[test]
fn a_ui_that_says_it_has_one_size_keeps_it() {
    use nova_plugin_host::InProcessPlugin;
    let dir = common::scratch("lv2-ui-fixed");
    let (bundle, _) = common::lv2_gain(
        &dir,
        "<urn:nova:test:lv2-gain#ui> lv2:optionalFeature \
         <http://lv2plug.in/ns/extensions/ui#fixedSize> .",
    );
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let mut plugin = InProcessPlugin::load(&description, &Default::default()).unwrap();
    assert_eq!(plugin.open_editor(parent()).unwrap(), (320, 200));
    assert_eq!(plugin.editor_resize_hints(), None);
    assert_eq!(
        plugin.adjust_editor_size(640, 400),
        (320, 200),
        "its own size"
    );
    plugin.close_editor();
}

#[test]
fn a_preset_the_user_saves_is_listed_loaded_and_deleted() {
    use nova_plugin_host::{FormatInstance, PresetRef};
    let dir = common::scratch("lv2-save-preset");
    let (bundle, _) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let FormatInstance::Lv2(mut plugin) =
        FormatInstance::load(&description, &Default::default()).unwrap()
    else {
        panic!("an LV2 instance")
    };
    plugin.set_preset_folder(dir.join("user"));
    assert!(nova_plugin_host::HostedPlugin::can_save_presets(&plugin));
    plugin.set_param(GAIN, 0.75).unwrap();
    let saved = plugin.save_preset("Quiet").unwrap();
    assert_eq!((saved.name.as_str(), saved.factory), ("Quiet", false));
    assert!(plugin.presets().contains(&saved));
    plugin.set_param(GAIN, 1.5).unwrap();
    let PresetRef::Lv2 { uri } = &saved.preset else {
        panic!("{saved:?}")
    };
    plugin.load_preset(uri).unwrap();
    assert_eq!(plugin.param_value(GAIN), Some(0.75));
    plugin.delete_preset(uri).unwrap();
    assert!(!plugin.presets().contains(&saved));
    assert!(plugin.delete_preset(uri).is_err(), "gone");
}
