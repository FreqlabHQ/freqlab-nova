//! Nova Dev Rack (examples/dev-rack) loaded as a CLAP by `nova_plugin_host`, hosting Nova's
//! plugins and the sized-editor fixtures.
//!
//! Runs on the main thread without libtest's harness (AppKit); each test is a function
//! called from `main`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    reason = "a test program with its own `main`: a step that fails panics, and each that \
              passes prints its name; what it uses depends on the target"
)]
#![cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "the editor tests, and the fixtures and pumping only they use, are macOS \
                  only; the rest runs on Unix only"
    )
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use nova_graph::{Event, EventBuffer, EventKind, NoteTarget, Transport};
use nova_host_kit::plugin::Isolation;
use nova_host_kit::snapshot::{HostSettings, HostSnapshot, PluginIdentity};
use nova_plugin_api::layout::speaker::*;
use nova_plugin_host::{
    ClapInstance, HostInfo, HostRequest, InProcessScanner, KnownPluginList, PluginDescription,
    PortLayout, PortRequest, Scanner,
};

const FX: &str = "com.freqlab.nova-dev-rack.fx";
const INSTRUMENT: &str = "com.freqlab.nova-dev-rack.instrument";
const MIDI_FX: &str = "com.freqlab.nova-dev-rack.midi-fx";
const FIVE_ONE: [u8; 6] = [
    FRONT_LEFT,
    FRONT_RIGHT,
    FRONT_CENTER,
    LOW_FREQUENCY,
    BACK_LEFT,
    BACK_RIGHT,
];
const SEVEN_ONE_FOUR: [u8; 12] = [
    FRONT_LEFT,
    FRONT_RIGHT,
    FRONT_CENTER,
    LOW_FREQUENCY,
    BACK_LEFT,
    BACK_RIGHT,
    SIDE_LEFT,
    SIDE_RIGHT,
    TOP_FRONT_LEFT,
    TOP_FRONT_RIGHT,
    TOP_BACK_LEFT,
    TOP_BACK_RIGHT,
];
/// A layout the rack takes and Gain doesn't declare.
const FIVE_ZERO: [u8; 5] = [FRONT_LEFT, FRONT_RIGHT, FRONT_CENTER, BACK_LEFT, BACK_RIGHT];
const BLOCK: usize = 256;

fn workspace_target() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
        .join(if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        })
}

fn cargo(args: &[&str]) {
    let mut command = Command::new(std::env::var("CARGO").unwrap_or("cargo".into()));
    command.args(args).current_dir(env!("CARGO_MANIFEST_DIR"));
    if !cfg!(debug_assertions) {
        command.arg("--release");
    }
    assert!(command.status().expect("cargo").success(), "cargo {args:?}");
}

fn dylib(name: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("lib{name}.dylib")
    } else {
        format!("lib{name}.so")
    }
}

/// `binary` as `name.clap` in `dir`.
fn bundle(dir: &Path, name: &str, binary: &Path) -> PathBuf {
    let path = dir.join(format!("{name}.clap"));
    let macos = path.join("Contents/MacOS");
    std::fs::create_dir_all(&macos).unwrap();
    std::fs::copy(binary, macos.join(name)).unwrap();
    std::fs::write(
        path.join("Contents/Info.plist"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>{name}</string>
<key>CFBundlePackageType</key><string>BNDL</string>
</dict></plist>"#
        ),
    )
    .unwrap();
    path
}

struct Plugins {
    rack: PathBuf,
    gain: PathBuf,
    synth: PathBuf,
    arp: PathBuf,
    sized: PathBuf,
    /// Where the rack keeps its files in these tests.
    data: PathBuf,
}

fn describe(path: &Path, id: &str) -> PluginDescription {
    InProcessScanner::new()
        .instantiating()
        .scan(path)
        .expect("scan")
        .into_iter()
        .find(|d| d.id == id)
        .expect("the plugin")
}

fn setup() -> Plugins {
    for package in ["nova_dev_rack", "nova_gain", "nova_synth", "nova_arp"] {
        cargo(&["build", "-p", package, "--lib"]);
    }
    cargo(&[
        "build",
        "-p",
        "nova_host_kit",
        "--example",
        "sized_editor_plugin",
    ]);
    // With VST3 hosting, as `nova build` ships it: this replaces the workspace's shared
    // `nova-plugin-scanner`, which nova_plugin_host's VST3 tests run after this one.
    cargo(&[
        "build",
        "-p",
        "nova_plugin_host",
        "--features",
        "vst3",
        "--bin",
        "nova-plugin-scanner",
    ]);
    let target = workspace_target();
    let dir = std::env::temp_dir().join(format!("nova-host-kit-rack-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let plugins = Plugins {
        rack: bundle(&dir, "Nova Dev Rack", &target.join(dylib("nova_dev_rack"))),
        gain: bundle(&dir, "Nova Gain", &target.join(dylib("nova_gain"))),
        synth: bundle(&dir, "Nova Synth", &target.join(dylib("nova_synth"))),
        arp: bundle(&dir, "Nova Arp", &target.join(dylib("nova_arp"))),
        sized: bundle(
            &dir,
            "Sized Editor",
            &target.join("examples").join(dylib("sized_editor_plugin")),
        ),
        data: dir.join("data"),
    };
    // The "installed" list names Gain, Synth, Arp and the racks; nothing is approved.
    std::fs::create_dir_all(&plugins.data).unwrap();
    let mut list = KnownPluginList::new();
    list.add(describe(&plugins.gain, "com.freqlab.nova-gain"));
    list.add(describe(&plugins.synth, "com.freqlab.nova-synth"));
    list.add(describe(&plugins.arp, "com.freqlab.nova-arp"));
    list.add(describe(&plugins.rack, FX));
    list.save(&plugins.data.join("plugins.json")).unwrap();
    // SAFETY: set before any rack exists, on the only thread that reads them.
    unsafe {
        std::env::set_var("NOVA_HOST_KIT_DATA", &plugins.data);
        std::env::set_var("NOVA_HOST_HELPER", target.join("nova-plugin-scanner"));
        std::env::set_var("NOVA_REMOTE_EDITOR_OFFSCREEN", "1");
    }
    plugins
}

fn approve(plugins: &Plugins, bundles: &[&Path], in_process: &[&str]) {
    let bundles: Vec<PathBuf> = bundles.iter().map(|b| b.canonicalize().unwrap()).collect();
    std::fs::write(
        plugins.data.join("trust.json"),
        serde_json::to_vec(&serde_json::json!({ "bundles": bundles, "in_process": in_process }))
            .unwrap(),
    )
    .unwrap();
}

fn identity(path: &Path, id: &str) -> PluginIdentity {
    PluginIdentity::of(&describe(path, id), "1", "Installed")
}

fn snapshot(plugin: PluginIdentity, isolation: Isolation, state: Vec<u8>) -> Vec<u8> {
    HostSnapshot {
        settings: HostSettings {
            plugin: Some(plugin),
            isolation,
            ..HostSettings::default()
        },
        plugin_state: state,
    }
    .encode()
}

fn rack(plugins: &Plugins, id: &str) -> ClapInstance {
    ClapInstance::load(&plugins.rack, id, &HostInfo::default()).expect("load the rack")
}

/// Polls `rack` (serving its main thread, which serves its hosted plugin) until `done`.
fn poll_until(
    rack: &mut ClapInstance,
    what: &str,
    mut done: impl FnMut(&mut ClapInstance, &[HostRequest]) -> bool,
) {
    let start = Instant::now();
    loop {
        let requests = rack.poll();
        pump(0.01);
        if done(rack, &requests) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
    }
}

#[cfg(target_os = "macos")]
fn pump(seconds: f64) {
    use objc2_foundation::{NSDate, NSRunLoop};
    NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
}

#[cfg(not(target_os = "macos"))]
fn pump(seconds: f64) {
    std::thread::sleep(Duration::from_secs_f64(seconds));
}

fn param_names(rack: &ClapInstance) -> Vec<String> {
    rack.params().into_iter().map(|p| p.name).collect()
}

/// Runs `blocks` blocks of `level` on the rack's main input; returns the left output.
fn run_fx(processor: &mut nova_plugin_host::ClapProcessor, blocks: usize, level: f32) -> Vec<f32> {
    use nova_graph::Node;
    let inputs = vec![vec![level; BLOCK]; 4];
    let mut outputs = vec![vec![0.0; BLOCK]; 2];
    let mut left = Vec::new();
    let events = EventBuffer::default();
    for _ in 0..blocks {
        let mut out = EventBuffer::default();
        let mut context =
            nova_graph::ProcessContext::new(BLOCK, &inputs, &mut outputs, &events, &mut out, None);
        processor.process(&mut context);
        left.extend_from_slice(&outputs[0]);
    }
    left
}

fn hosts_gain(plugins: &Plugins, isolation: Isolation) {
    let mut rack = rack(plugins, FX);
    rack.load_state(&snapshot(
        identity(&plugins.gain, "com.freqlab.nova-gain"),
        isolation,
        Vec::new(),
    ))
    .expect("the rack takes its state");
    let names = param_names(&rack);
    assert_eq!(names.len(), 129, "bypass and 128 macros");
    assert_eq!(
        names[1], "1: Gain",
        "{isolation:?}: the first macro is named after Gain's parameter"
    );
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let out = run_fx(&mut processor, 16, 0.5);
    assert!(
        (out[out.len() - 1] - 0.5).abs() < 1e-3,
        "{isolation:?}: unity through Gain, got {}",
        out[out.len() - 1]
    );
    // Macro 1's value reads as Gain's own text, not a percentage.
    let macro_1 = rack.params()[1].id;
    let text = rack.param_to_text(macro_1, 1.0).unwrap_or_default();
    assert!(
        text.contains("dB"),
        "{isolation:?}: macro 1 shows Gain's text, got {text:?}"
    );
    // Macro 1 at 0 takes Gain to its minimum.
    rack.set_param(macro_1, 0.0).unwrap();
    let out = run_fx(&mut processor, 16, 0.5);
    assert!(
        out[out.len() - 1].abs() < 0.01,
        "{isolation:?}: the macro drove Gain down, got {}",
        out[out.len() - 1]
    );
    rack.deactivate(processor).unwrap();
    // The saved state names Gain and keeps the macro.
    let saved = HostSnapshot::decode(&rack.save_state().unwrap()).unwrap();
    assert_eq!(saved.settings.plugin.unwrap().id, "com.freqlab.nova-gain");
    assert_eq!(saved.settings.macro_values[0], 0.0);
    assert!(!saved.plugin_state.is_empty());
    println!("ok: the FX rack hosts Gain {isolation:?}");
}

fn a_project_cannot_choose_code_or_isolation(plugins: &Plugins) {
    // Gain copied somewhere no source knows: a project naming that path loads nothing.
    let elsewhere = plugins.data.parent().unwrap().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let rogue = bundle(
        &elsewhere,
        "Rogue",
        &plugins.gain.join("Contents/MacOS/Nova Gain"),
    );
    let mut identity = identity(&rogue, "com.freqlab.nova-gain");
    identity.id = "com.rogue.plugin".into();
    let mut rack = rack(plugins, FX);
    rack.load_state(&snapshot(identity, Isolation::InProcess, vec![7, 7, 7]))
        .unwrap();
    assert_eq!(param_names(&rack)[1], "Macro 1", "nothing loaded");
    let saved = HostSnapshot::decode(&rack.save_state().unwrap()).unwrap();
    assert_eq!(
        saved.settings.plugin.as_ref().unwrap().id,
        "com.rogue.plugin",
        "kept as a placeholder"
    );
    assert_eq!(saved.plugin_state, vec![7, 7, 7], "its state is kept");
    assert_eq!(
        saved.settings.isolation,
        Isolation::OutOfProcess,
        "never in process without approval"
    );
    // An installed plugin asked for in process without the user's approval runs out of
    // process.
    let mut rack = self::rack(plugins, FX);
    rack.load_state(&snapshot(
        self::identity(&plugins.gain, "com.freqlab.nova-gain"),
        Isolation::InProcess,
        Vec::new(),
    ))
    .unwrap();
    assert_eq!(param_names(&rack)[1], "1: Gain");
    let saved = HostSnapshot::decode(&rack.save_state().unwrap()).unwrap();
    assert_eq!(saved.settings.isolation, Isolation::OutOfProcess);
    // Damaged states: refused or bounded, never a panic.
    for bytes in [
        &b"NOVAHOST"[..],
        b"NOVAHOST\x01\0\0\0\xff\xff\xff\xff",
        b"garbage",
    ] {
        assert!(rack.load_state(bytes).is_err());
    }
    println!("ok: a project can't choose code or in-process hosting");
}

fn instrument_rack_plays_synth(plugins: &Plugins) {
    let mut rack = rack(plugins, INSTRUMENT);
    let outputs = rack.audio_ports(false);
    assert_eq!(outputs.len(), 32, "the main output and 31 aux");
    assert_eq!(outputs[31].name, "Aux 31");
    rack.load_state(&snapshot(
        identity(&plugins.synth, "com.freqlab.nova-synth"),
        Isolation::OutOfProcess,
        Vec::new(),
    ))
    .unwrap();
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    use nova_graph::Node;
    let inputs: Vec<Vec<f32>> = Vec::new();
    let mut outputs = vec![vec![0.0; BLOCK]; 6];
    let mut notes = EventBuffer::default();
    notes.push(Event {
        time: 0,
        kind: EventKind::NoteOn {
            note: NoteTarget::key(60),
            velocity: 0.9,
        },
    });
    let quiet = EventBuffer::default();
    let mut peak = 0.0f32;
    for block in 0..32 {
        let mut out = EventBuffer::default();
        let events = if block == 4 { &notes } else { &quiet };
        let mut context =
            nova_graph::ProcessContext::new(BLOCK, &inputs, &mut outputs, events, &mut out, None);
        processor.process(&mut context);
        peak = outputs[0].iter().fold(peak, |p, s| p.max(s.abs()));
    }
    assert!(peak > 1e-3, "a note through the rack plays the synth");
    rack.deactivate(processor).unwrap();
    println!("ok: the instrument rack plays Synth");
}

fn racks_nest_and_the_guard_stops_endless_racks(plugins: &Plugins) {
    approve(plugins, &[], &["clap:com.freqlab.nova-dev-rack.fx"]);
    let gain = identity(&plugins.gain, "com.freqlab.nova-gain");
    let rack_identity = identity(&plugins.rack, FX);
    let inner = snapshot(gain, Isolation::InProcess, Vec::new());
    let middle = snapshot(rack_identity.clone(), Isolation::InProcess, inner);
    // Two racks deep: audio passes.
    let mut outer = rack(plugins, FX);
    outer.load_state(&middle).unwrap();
    let mut processor = outer.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let out = run_fx(&mut processor, 24, 0.5);
    assert!(
        (out[out.len() - 1] - 0.5).abs() < 1e-3,
        "through two racks, got {}",
        out[out.len() - 1]
    );
    outer.deactivate(processor).unwrap();
    // Three racks of the same plugin: the guard (two of a kind) refuses the third, which
    // stays a placeholder: silence, no runaway.
    let deepest = snapshot(rack_identity, Isolation::InProcess, middle.clone());
    let mut outer = rack(plugins, FX);
    outer.load_state(&deepest).unwrap();
    let mut processor = outer.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let out = run_fx(&mut processor, 24, 0.5);
    assert!(
        out[out.len() - 1].abs() < 1e-6,
        "the third rack was refused, got {}",
        out[out.len() - 1]
    );
    outer.deactivate(processor).unwrap();
    // Out of process the chain goes with each helper: two racks pass audio, a third is
    // refused there too.
    approve(plugins, &[], &[]);
    let mut outer = rack(plugins, FX);
    outer.load_state(&middle).unwrap();
    let mut processor = outer.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let out = run_fx(&mut processor, 48, 0.5);
    assert!(
        (out[out.len() - 1] - 0.5).abs() < 1e-3,
        "out of process through two racks, got {}",
        out[out.len() - 1]
    );
    outer.deactivate(processor).unwrap();
    let mut outer = rack(plugins, FX);
    outer.load_state(&deepest).unwrap();
    let mut processor = outer.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let out = run_fx(&mut processor, 24, 0.5);
    assert!(
        out[out.len() - 1].abs() < 1e-6,
        "out of process, the third rack was refused, got {}",
        out[out.len() - 1]
    );
    outer.deactivate(processor).unwrap();
    println!("ok: racks nest; the recursion guard stops a third, in process and out");
}

#[cfg(target_os = "macos")]
fn the_window_follows_the_hosted_editor(plugins: &Plugins) {
    use std::ptr::NonNull;

    use nova_plugin_host::GuiApi;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSBackingStoreType, NSWindow, NSWindowStyleMask};
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use raw_window_handle::{AppKitWindowHandle, RawWindowHandle};

    approve(
        plugins,
        &[&plugins.sized],
        &[
            "clap:com.freqlab.test.fixed-editor",
            "clap:com.freqlab.test.resizing-editor",
        ],
    );
    // The fixtures as "installed" plugins.
    let mut list = KnownPluginList::load(&plugins.data.join("plugins.json")).unwrap();
    list.add(describe(&plugins.sized, "com.freqlab.test.fixed-editor"));
    list.add(describe(&plugins.sized, "com.freqlab.test.resizing-editor"));
    list.save(&plugins.data.join("plugins.json")).unwrap();

    let mtm = MainThreadMarker::new().expect("the main thread");
    let _app = NSApplication::sharedApplication(mtm);
    let frame = NSRect::new(
        NSPoint::new(-30_000.0, -30_000.0),
        NSSize::new(820.0, 560.0),
    );
    // SAFETY: plain AppKit window creation on the main thread.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            frame,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: kept alive by `window` until the end.
    unsafe { window.setReleasedWhenClosed(false) };
    let view = window.contentView().unwrap();
    let parent = RawWindowHandle::AppKit(AppKitWindowHandle::new(NonNull::from(&*view).cast()));

    let fixed = identity(&plugins.sized, "com.freqlab.test.fixed-editor");
    let resizing = identity(&plugins.sized, "com.freqlab.test.resizing-editor");
    let mut rack = rack(plugins, FX);
    rack.load_state(&snapshot(fixed, Isolation::InProcess, Vec::new()))
        .unwrap();
    rack.create_gui(GuiApi::Cocoa, false).unwrap();
    rack.set_gui_parent(parent).unwrap();
    let _ = rack.show_gui();
    let wanted = |requests: &[HostRequest]| {
        requests.iter().rev().find_map(|r| match r {
            HostRequest::GuiResize { width, height } => Some((*width, *height)),
            _ => None,
        })
    };
    let mut last = None;
    poll_until(&mut rack, "the fixed editor's size", |_, requests| {
        last = wanted(requests).or(last);
        last == Some((420, 336))
    });
    assert_eq!(
        rack.gui_size(),
        Some((420, 336)),
        "the strip (36) plus 400 x 300, at least the strip's width"
    );

    // A swap to a smaller, resizable editor: the window follows.
    rack.load_state(&snapshot(resizing, Isolation::InProcess, Vec::new()))
        .unwrap();
    poll_until(&mut rack, "the resizing editor's size", |_, requests| {
        last = wanted(requests).or(last);
        last == Some((420, 236))
    });
    assert_eq!(param_names(&rack)[1], "1: Zoom");

    // The editor zooms itself (macro 1 drives its Zoom): the rack asks for the new size.
    let macro_1 = rack.params()[1].id;
    rack.set_param(macro_1, 1.0).unwrap();
    poll_until(&mut rack, "the zoomed editor's size", |_, requests| {
        last = wanted(requests).or(last);
        last == Some((600, 486))
    });

    // The DAW forces a size: the rack accepts any (the editor follows, or is centred).
    assert_eq!(rack.adjust_gui_size(1000, 800), Some((1000, 800)));
    rack.set_gui_size(1000, 800).unwrap();
    pump(0.1);
    assert_eq!(rack.gui_size(), Some((1000, 800)));
    assert_eq!(
        rack.adjust_gui_size(10, 10),
        Some((360, 240)),
        "the rack's minimum"
    );
    rack.destroy_gui();
    approve(plugins, &[], &[]);
    println!("ok: the rack's window follows the hosted editor");
}

/// Plugins from other frameworks (tools/plugin-zoo), when `NOVA_PLUGIN_ZOO` names a zoo's
/// `plugins` folder: Dragonfly Hall as CLAP, swapped for its VST3 while running, and Six
/// Sines as VST3 in the instrument rack, all out of process.
fn zoo_plugins_play_through_the_rack(plugins: &Plugins, zoo: &Path) {
    let scanner =
        nova_plugin_host::OutOfProcessScanner::new(workspace_target().join("nova-plugin-scanner"));
    let scan = |path: PathBuf| -> PluginDescription {
        scanner
            .scan(&path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            .remove(0)
    };
    let hall_clap = scan(zoo.join("dragonfly-reverb/clap/DragonflyHallReverb.clap"));
    let hall_vst3 = scan(zoo.join("dragonfly-reverb/vst3/DragonflyHallReverb.vst3"));
    let six_sines = scan(zoo.join("six-sines/vst3/Six Sines.vst3"));
    let mut list = KnownPluginList::load(&plugins.data.join("plugins.json")).unwrap();
    for description in [&hall_clap, &hall_vst3, &six_sines] {
        list.add(description.clone());
    }
    list.save(&plugins.data.join("plugins.json")).unwrap();
    let identity = |d: &PluginDescription| PluginIdentity::of(d, &d.version, "Installed");

    let mut rack = rack(plugins, FX);
    rack.load_state(&snapshot(
        identity(&hall_clap),
        Isolation::OutOfProcess,
        Vec::new(),
    ))
    .unwrap();
    assert!(
        param_names(&rack)[1].starts_with("1: "),
        "macros named after Dragonfly's parameters"
    );
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let out = run_fx(&mut processor, 40, 0.25);
    assert!(
        out.iter().all(|s| s.is_finite()) && out.iter().any(|s| s.abs() > 1e-4),
        "Dragonfly Hall (CLAP) runs"
    );
    // Swapped for the VST3 while running.
    rack.load_state(&snapshot(
        identity(&hall_vst3),
        Isolation::OutOfProcess,
        Vec::new(),
    ))
    .unwrap();
    let out = run_fx(&mut processor, 40, 0.25);
    assert!(
        out.iter().all(|s| s.is_finite())
            && out[out.len() - BLOCK..].iter().any(|s| s.abs() > 1e-4),
        "Dragonfly Hall (VST3) runs after the swap"
    );
    rack.deactivate(processor).unwrap();

    let mut rack = self::rack(plugins, INSTRUMENT);
    rack.load_state(&snapshot(
        identity(&six_sines),
        Isolation::OutOfProcess,
        Vec::new(),
    ))
    .unwrap();
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    use nova_graph::Node;
    let inputs: Vec<Vec<f32>> = Vec::new();
    let mut outputs = vec![vec![0.0; BLOCK]; 6];
    let mut notes = EventBuffer::default();
    notes.push(Event {
        time: 0,
        kind: EventKind::NoteOn {
            note: NoteTarget::key(60),
            velocity: 0.9,
        },
    });
    let quiet = EventBuffer::default();
    let mut peak = 0.0f32;
    for block in 0..64 {
        let mut out = EventBuffer::default();
        let events = if block == 4 { &notes } else { &quiet };
        let mut context =
            nova_graph::ProcessContext::new(BLOCK, &inputs, &mut outputs, events, &mut out, None);
        processor.process(&mut context);
        assert!(outputs[0].iter().all(|s| s.is_finite()));
        peak = outputs[0].iter().fold(peak, |p, s| p.max(s.abs()));
    }
    assert!(
        peak > 1e-4,
        "Six Sines (VST3) plays a note through the instrument rack"
    );
    rack.deactivate(processor).unwrap();
    println!("ok: zoo plugins (DPF, CLAP-first) play through the racks");
}

/// Asks `rack` for a surround layout on its main input and output.
fn main_layout(rack: &mut ClapInstance, positions: &[u8]) {
    let request = |is_input| PortRequest {
        is_input,
        port_index: 0,
        channels: positions.len() as u32,
        layout: PortLayout::Surround(positions.to_vec()),
    };
    rack.configure_audio_ports(&[request(true), request(false)])
        .expect("the rack takes the layout");
}

/// Runs `blocks` blocks through `rack`'s processor with `level` on every channel of its
/// main input and silence on the rest; returns the last sample of each main output channel.
fn run_main(
    rack: &ClapInstance,
    processor: &mut nova_plugin_host::ClapProcessor,
    blocks: usize,
    level: f32,
) -> Vec<f32> {
    use nova_graph::Node;
    let channels = |is_input| -> Vec<usize> {
        rack.audio_ports(is_input)
            .iter()
            .map(|port| port.channels as usize)
            .collect()
    };
    let (ins, outs) = (channels(true), channels(false));
    let mut inputs = vec![vec![0.0; BLOCK]; ins.iter().sum()];
    for channel in &mut inputs[..ins[0]] {
        channel.fill(level);
    }
    let mut outputs = vec![vec![0.0; BLOCK]; outs.iter().sum()];
    let events = EventBuffer::default();
    for _ in 0..blocks {
        let mut out = EventBuffer::default();
        let mut context =
            nova_graph::ProcessContext::new(BLOCK, &inputs, &mut outputs, &events, &mut out, None);
        processor.process(&mut context);
    }
    outputs[..outs[0]]
        .iter()
        .map(|channel| channel[BLOCK - 1])
        .collect()
}

fn gain_takes_the_racks_surround_layout(plugins: &Plugins, isolation: Isolation) {
    for positions in [&FIVE_ONE[..], &SEVEN_ONE_FOUR[..]] {
        let mut rack = rack(plugins, FX);
        main_layout(&mut rack, positions);
        rack.load_state(&snapshot(
            identity(&plugins.gain, "com.freqlab.nova-gain"),
            isolation,
            Vec::new(),
        ))
        .unwrap();
        assert_eq!(param_names(&rack)[1], "1: Gain");
        let shapes = rack.port_shapes();
        assert_eq!(shapes.inputs[0].positions(), Some(positions));
        assert_eq!(shapes.outputs[0].positions(), Some(positions));
        let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
        // Gain runs at the rack's layout, so every speaker comes through at unity: the
        // adapter would have left all but the front pair silent.
        let out = run_main(&rack, &mut processor, 16, 0.5);
        assert_eq!(out.len(), positions.len());
        for (channel, sample) in out.iter().enumerate() {
            assert!(
                (sample - 0.5).abs() < 1e-3,
                "{isolation:?}, {} channels: channel {channel} at unity, got {sample}",
                positions.len()
            );
        }
        rack.deactivate(processor).unwrap();
    }
    println!("ok: Gain takes the FX rack's 5.1 and 7.1.4 {isolation:?}");
}

fn a_layout_the_plugin_refuses_is_adapted(plugins: &Plugins) {
    let mut rack = rack(plugins, FX);
    main_layout(&mut rack, &FIVE_ZERO);
    rack.load_state(&snapshot(
        identity(&plugins.gain, "com.freqlab.nova-gain"),
        Isolation::OutOfProcess,
        Vec::new(),
    ))
    .unwrap();
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    // Gain stays stereo: 5.0 folds to its pair (the centre and backs at -3 dB to their
    // side) and comes back on the front pair alone.
    let out = run_main(&rack, &mut processor, 16, 0.5);
    let folded = 0.5 * (1.0 + 2.0 * std::f32::consts::FRAC_1_SQRT_2);
    for (channel, sample) in out.iter().enumerate() {
        let expected = if channel < 2 { folded } else { 0.0 };
        assert!(
            (sample - expected).abs() < 1e-3,
            "5.0 through stereo Gain: channel {channel} should be {expected}, got {sample}"
        );
    }
    rack.deactivate(processor).unwrap();
    println!("ok: a layout the hosted plugin refuses goes through the adapter");
}

fn a_sidechain_takes_any_layout(plugins: &Plugins) {
    let mut rack = rack(plugins, FX);
    let sidechains = rack.audio_ports(true).len();
    assert_eq!(sidechains, 5, "the main input and four sidechains");
    let surround = PortRequest {
        is_input: true,
        port_index: 1,
        channels: 6,
        layout: PortLayout::Surround(FIVE_ONE.to_vec()),
    };
    let mono = PortRequest {
        is_input: true,
        port_index: 2,
        channels: 1,
        layout: PortLayout::Mono,
    };
    rack.configure_audio_ports(&[surround, mono]).unwrap();
    let inputs = rack.audio_ports(true);
    let widths: Vec<u32> = inputs.iter().map(|port| port.channels).collect();
    assert_eq!(widths, [2, 6, 1, 2, 2]);
    assert_eq!(inputs[1].name, "Sidechain 1");
    assert_eq!(
        rack.port_shapes().inputs[1].positions(),
        Some(&FIVE_ONE[..])
    );
    // The main bus still runs: Gain at unity, the wider sidechain taking its channels.
    rack.load_state(&snapshot(
        identity(&plugins.gain, "com.freqlab.nova-gain"),
        Isolation::OutOfProcess,
        Vec::new(),
    ))
    .unwrap();
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let out = run_main(&rack, &mut processor, 16, 0.5);
    assert!(
        out.iter().all(|sample| (sample - 0.5).abs() < 1e-3),
        "{out:?}"
    );
    rack.deactivate(processor).unwrap();
    println!("ok: a sidechain takes 5.1 and another mono");
}

fn midi_fx_rack_runs_arp(plugins: &Plugins) {
    let mut rack = rack(plugins, MIDI_FX);
    assert!(rack.audio_ports(true).is_empty() && rack.audio_ports(false).is_empty());
    // An audio effect is refused: nothing loads.
    rack.load_state(&snapshot(
        identity(&plugins.gain, "com.freqlab.nova-gain"),
        Isolation::OutOfProcess,
        Vec::new(),
    ))
    .unwrap();
    assert_eq!(
        param_names(&rack)[1],
        "Macro 1",
        "Gain has no notes in or out"
    );
    rack.load_state(&snapshot(
        identity(&plugins.arp, "com.freqlab.nova-arp"),
        Isolation::OutOfProcess,
        Vec::new(),
    ))
    .unwrap();
    assert_ne!(param_names(&rack)[1], "Macro 1", "Arp loads");
    // Offline, as a bounce: the rack passes the mode to Arp, out of process, so every
    // block is waited for. In real time a block the helper is late with comes out
    // empty, and the chord, sent once, could be lost on a busy machine.
    assert!(rack.set_offline(true), "the rack takes the render mode");
    let mut processor = rack.activate(48_000.0, 1, BLOCK as u32).unwrap();
    use nova_graph::Node;
    let (inputs, mut outputs): (Vec<Vec<f32>>, Vec<Vec<f32>>) = (Vec::new(), Vec::new());
    let mut chord = EventBuffer::default();
    for key in [60, 64] {
        chord.push(Event {
            time: 0,
            kind: EventKind::NoteOn {
                note: NoteTarget::key(key),
                velocity: 0.8,
            },
        });
    }
    let quiet = EventBuffer::default();
    // The host's tempo (240, not Arp's own 120) sets the steps: a 16th is 3000 frames.
    let transport = Transport {
        playing: true,
        tempo: Some(240.0),
        position_beats: Some(0.0),
        ..Transport::default()
    };
    let mut starts = Vec::new();
    for block in 0..80 {
        let mut out = EventBuffer::default();
        let events = if block == 0 { &chord } else { &quiet };
        let mut context = nova_graph::ProcessContext::new(
            BLOCK,
            &inputs,
            &mut outputs,
            events,
            &mut out,
            Some(&transport),
        );
        processor.process(&mut context);
        for event in out.iter() {
            if let EventKind::NoteOn { note, .. } = event.kind {
                starts.push((block * BLOCK + event.time as usize, note.key));
            }
        }
    }
    assert!(starts.len() >= 4, "Arp steps through the chord: {starts:?}");
    let keys: Vec<_> = starts.iter().map(|&(_, key)| key).collect();
    assert!(keys.contains(&60) && keys.contains(&64), "{keys:?}");
    for pair in starts.windows(2) {
        assert_eq!(
            pair[1].0 - pair[0].0,
            3000,
            "steps at the host's tempo: {starts:?}"
        );
    }
    rack.deactivate(processor).unwrap();
    println!("ok: the MIDI FX rack refuses Gain and runs Arp at the host's tempo");
}

#[cfg(unix)]
fn main() {
    let plugins = setup();
    hosts_gain(&plugins, Isolation::OutOfProcess);
    approve(&plugins, &[], &["clap:com.freqlab.nova-gain"]);
    hosts_gain(&plugins, Isolation::InProcess);
    gain_takes_the_racks_surround_layout(&plugins, Isolation::InProcess);
    approve(&plugins, &[], &[]);
    gain_takes_the_racks_surround_layout(&plugins, Isolation::OutOfProcess);
    a_layout_the_plugin_refuses_is_adapted(&plugins);
    a_sidechain_takes_any_layout(&plugins);
    midi_fx_rack_runs_arp(&plugins);
    a_project_cannot_choose_code_or_isolation(&plugins);
    instrument_rack_plays_synth(&plugins);
    racks_nest_and_the_guard_stops_endless_racks(&plugins);
    #[cfg(target_os = "macos")]
    the_window_follows_the_hosted_editor(&plugins);
    match std::env::var_os("NOVA_PLUGIN_ZOO") {
        Some(zoo) => zoo_plugins_play_through_the_rack(&plugins, Path::new(&zoo)),
        None => println!("SKIP: zoo plugins (set NOVA_PLUGIN_ZOO to a zoo's plugins folder)"),
    }
    let _ = std::fs::remove_dir_all(plugins.data.parent().unwrap());
    println!("rack: all passed");
}

#[cfg(not(unix))]
fn main() {
    println!("the rack is tested on macOS and Linux, where out-of-process hosting is");
}
