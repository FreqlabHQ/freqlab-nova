//! The native VST3 builds against the clap-wrapper builds of the same examples: the
//! parameter IDs both show (and the list committed for each example), state that loads
//! from one into the other, and audio rendered bit-identically from the same input and
//! automation.
//!
//! Each test uses the release bundles that are there (`nova build --release --target vst3`
//! with and without `--backend vst3=wrapper`) and skips, with a note, what isn't.
//! `NOVA_UPDATE_VST3_IDS=1` rewrites the committed ID lists from the native builds.

#![expect(
    clippy::unwrap_used,
    clippy::print_stderr,
    reason = "test helpers fail by panicking and report by printing, as the tests calling \
              them do (clippy.toml exempts only the tests)"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use std::path::{Path, PathBuf};

use clap_sys::ext::params::{CLAP_PARAM_IS_BYPASS, CLAP_PARAM_IS_HIDDEN, CLAP_PARAM_IS_READONLY};
use nova_graph::{Event, EventBuffer, EventKind, NoteTarget};
use nova_plugin_host::vst3::Vst3Instance;

const EXAMPLES: [(&str, &str); 6] = [
    ("gain", "Nova Gain"),
    ("synth", "Nova Synth"),
    ("arp", "Nova Arp"),
    ("ducker", "Nova Ducker"),
    ("latency-probe", "Nova Latency Probe"),
    ("drive", "Nova Drive"),
];

const BLOCK: usize = 256;
/// Parameters the render doesn't automate: meters, hidden ones, bypass.
const SKIPPED: u32 = CLAP_PARAM_IS_READONLY | CLAP_PARAM_IS_HIDDEN | CLAP_PARAM_IS_BYPASS;

fn bundle(project: &str, name: &str, native: bool) -> Option<PathBuf> {
    let path = common::bundle_of(project, name, "vst3", native);
    if path.is_none() {
        eprintln!(
            "SKIP: no {} VST3 of {project}",
            if native { "native" } else { "wrapper" }
        );
    }
    path
}

fn both(project: &str, name: &str) -> Option<(PathBuf, PathBuf)> {
    Some((bundle(project, name, false)?, bundle(project, name, true)?))
}

/// One line per parameter, by ID: what a session or a mapping depends on.
fn id_list(path: &Path) -> String {
    let instance = Vst3Instance::load(path, None).unwrap();
    let mut params = instance.params();
    params.sort_by_key(|param| param.id);
    params
        .iter()
        .map(|param| {
            format!(
                "{:#010x} {:?} flags={:#06x} default={:.6} unit={:?}\n",
                param.id, param.name, param.flags, param.default, param.module
            )
        })
        .collect()
}

fn fixture(project: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/vst3-ids")
        .join(format!("{project}.txt"))
}

#[test]
fn both_builds_show_the_committed_parameter_ids() {
    let update = std::env::var_os("NOVA_UPDATE_VST3_IDS").is_some_and(|value| value == "1");
    for (project, name) in EXAMPLES {
        let committed = fixture(project);
        if update && let Some(native) = bundle(project, name, true) {
            std::fs::create_dir_all(committed.parent().unwrap()).unwrap();
            std::fs::write(&committed, id_list(&native)).unwrap();
        }
        let Ok(expected) = std::fs::read_to_string(&committed) else {
            panic!("no committed ID list {}", committed.display());
        };
        for native in [false, true] {
            if let Some(path) = bundle(project, name, native) {
                assert_eq!(
                    id_list(&path),
                    expected,
                    "{project} ({}) differs from {}",
                    if native { "native" } else { "wrapper" },
                    committed.display()
                );
            }
        }
    }
}

/// The plugin's own parameters: not the MIDI proxies or the preset selector, whose
/// values aren't state. Sorted by ID: the native build lists remote-control pages first,
/// so the builds' orders differ.
fn state_params(instance: &Vst3Instance) -> Vec<(u32, String)> {
    let mut params: Vec<(u32, String)> = instance
        .params()
        .into_iter()
        .filter(|param| param.name != "MIDI/controller" && param.name != "Preset")
        .map(|param| (param.id, param.name))
        .collect();
    params.sort_by_key(|(id, _)| *id);
    params
}

/// Sets every parameter to a value of its own, saves, loads into the other build, and
/// compares the values both report.
fn cross_load(from: &Path, into: &Path) {
    let mut source = Vst3Instance::load(from, None).unwrap();
    let params = state_params(&source);
    for (index, (id, _)) in params.iter().enumerate() {
        let value = ((index as f64 * 0.37) + 0.11).fract();
        source.set_param(*id, value).unwrap();
    }
    // Values the host sets reach the plugin in a block (or a flush).
    let mut processor = source.activate(48_000.0, BLOCK as u32).unwrap();
    let inputs =
        vec![vec![0.0_f32; BLOCK]; source.active_bus_channels(true).iter().sum::<u32>() as usize];
    let mut outputs =
        vec![vec![0.0_f32; BLOCK]; source.active_bus_channels(false).iter().sum::<u32>() as usize];
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    processor.process_block(
        BLOCK,
        &inputs,
        &mut outputs,
        (&events_in, &mut events_out),
        None,
    );
    source.poll();
    let state = source.save_state().unwrap();
    drop(processor);
    // The values the source build shows after loading its own state (stepped
    // parameters snap to their steps) are what the other build must show.
    let mut reference = Vst3Instance::load(from, None).unwrap();
    reference.load_state(&state).unwrap();
    let mut target = Vst3Instance::load(into, None).unwrap();
    target.load_state(&state).unwrap();
    for (id, name) in params {
        let (expected, loaded) = (reference.param_value(id), target.param_value(id));
        assert!(
            (expected - loaded).abs() < 1e-9,
            "{name} ({id:#x}): {expected} from {}'s own state, {loaded} after loading it into {}",
            from.display(),
            into.display()
        );
    }
    assert_eq!(
        target.save_state().unwrap(),
        reference.save_state().unwrap(),
        "the state saved back differs"
    );
}

#[test]
fn state_saved_by_either_build_loads_in_the_other() {
    for (project, name) in EXAMPLES {
        let Some((wrapper, native)) = both(project, name) else {
            continue;
        };
        cross_load(&wrapper, &native);
        cross_load(&native, &wrapper);
    }
}

/// Renders `blocks` blocks of deterministic noise, a note for instruments, and one
/// automation point per parameter every few blocks, at an offset that moves.
fn render(path: &Path, blocks: usize) -> Vec<Vec<f32>> {
    let mut instance = Vst3Instance::load(path, None).unwrap();
    let params: Vec<u32> = state_params(&instance)
        .into_iter()
        .map(|(id, _)| id)
        .filter(|&id| {
            instance
                .params()
                .iter()
                .any(|param| param.id == id && param.flags & SKIPPED == 0)
        })
        .collect();
    let instrument = instance.info().is_instrument();
    let inputs_count = instance.active_bus_channels(true).iter().sum::<u32>() as usize;
    let outputs_count = instance.active_bus_channels(false).iter().sum::<u32>() as usize;
    let mut processor = instance.activate(48_000.0, BLOCK as u32).unwrap();
    let mut seed = 0x1234_5678_u32;
    let mut noise = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed as f32 / u32::MAX as f32) * 2.0 - 1.0
    };
    let mut rendered = vec![Vec::new(); outputs_count];
    let mut events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    for block in 0..blocks {
        let inputs: Vec<Vec<f32>> = (0..inputs_count)
            .map(|_| (0..BLOCK).map(|_| noise() * 0.5).collect())
            .collect();
        let mut outputs = vec![vec![0.0_f32; BLOCK]; outputs_count];
        events_in.clear();
        if instrument && block % 16 == 0 {
            events_in.push(Event {
                time: (block as u32 * 7) % BLOCK as u32,
                kind: EventKind::NoteOn {
                    note: NoteTarget::key(48 + (block / 16) as i16 * 5),
                    velocity: 0.8,
                },
            });
        }
        if block % 4 == 1 {
            for (index, &param_id) in params.iter().enumerate() {
                events_in.push(Event {
                    time: ((block * 31 + index * 17) % BLOCK) as u32,
                    kind: EventKind::ParamValue {
                        param_id,
                        note: NoteTarget::ALL,
                        value: ((block as f64 * 0.13) + index as f64 * 0.29).fract(),
                    },
                });
            }
        }
        events_out.clear();
        processor.process_block(
            BLOCK,
            &inputs,
            &mut outputs,
            (&events_in, &mut events_out),
            None,
        );
        for (channel, output) in rendered.iter_mut().zip(outputs) {
            channel.extend(output);
        }
    }
    assert_eq!(processor.process_errors(), 0);
    rendered
}

#[test]
fn both_builds_render_the_same_samples() {
    for (project, name) in [
        ("gain", "Nova Gain"),
        ("synth", "Nova Synth"),
        ("ducker", "Nova Ducker"),
        ("drive", "Nova Drive"),
    ] {
        let Some((wrapper, native)) = both(project, name) else {
            continue;
        };
        let (expected, actual) = (render(&wrapper, 64), render(&native, 64));
        assert_eq!(expected.len(), actual.len(), "{project}: channel counts");
        for (channel, (expected, actual)) in expected.iter().zip(&actual).enumerate() {
            let first = expected
                .iter()
                .zip(actual)
                .position(|(a, b)| a.to_bits() != b.to_bits());
            assert_eq!(
                first,
                None,
                "{project}: channel {channel} differs from sample {first:?}: {:?} against {:?}",
                first.map(|at| &expected[at..(at + 4).min(expected.len())]),
                first.map(|at| &actual[at..(at + 4).min(actual.len())]),
            );
        }
        let energy: f32 = actual.iter().flatten().map(|sample| sample * sample).sum();
        assert!(energy > 0.0, "{project}: rendered silence");
    }
}
