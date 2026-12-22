//! The scenarios the AU parity tests run in a child process on one build: open it, edit and
//! save its state, load a state, render a fixed block of input, notes and automation. The
//! AU v2 parity test (`au_parity`, every build by its bundle) and the AUv3 one
//! (`auv3_parity`, the registered extension by its codes) compare their results.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]
#![allow(dead_code, reason = "each test binary uses part of this")]

use std::path::Path;

use nova_graph::{Event, EventBuffer, EventKind, NoteTarget};
use nova_plugin_host::au::{AuApi, AuDescription, AuInstance, AuInstantiateOptions};

pub(crate) const BLOCK: usize = 256;

/// What a child opens: a bundle by path, or (`auv3:<type>:<subtype>:<manufacturer>`) the
/// registered AUv3 of that description.
pub(crate) fn open(spec: &Path) -> AuInstance {
    let text = spec.to_string_lossy();
    match text.strip_prefix("auv3:") {
        Some(id) => {
            let description = AuDescription::from_id(id).expect("a component description");
            let options = AuInstantiateOptions {
                api: AuApi::V3,
                ..AuInstantiateOptions::default()
            };
            AuInstance::instantiate(description, options).unwrap()
        }
        None => AuInstance::from_bundle(spec, None).unwrap(),
    }
}

/// The writable parameters, by name: the order every build agrees on (an AUv3 lists its
/// parameter tree's order through the v2 bridge, with IDs the bridge makes).
pub(crate) fn state_params(instance: &AuInstance) -> Vec<(u32, String, f64, f64)> {
    let mut params: Vec<(u32, String, f64, f64)> = instance
        .params()
        .into_iter()
        .filter(|param| {
            param.flags
                & (clap_sys::ext::params::CLAP_PARAM_IS_READONLY
                    | clap_sys::ext::params::CLAP_PARAM_IS_HIDDEN)
                == 0
        })
        .map(|param| (param.id, param.name, param.min, param.max))
        .collect();
    params.sort_by(|a, b| a.1.cmp(&b.1));
    params
}

pub(crate) fn run_blocks(instance: &mut AuInstance, blocks: usize) {
    let inputs =
        vec![vec![0.0_f32; BLOCK]; instance.bus_channels(true).iter().sum::<u32>() as usize];
    let mut outputs =
        vec![vec![0.0_f32; BLOCK]; instance.bus_channels(false).iter().sum::<u32>() as usize];
    let mut processor = instance.activate(48_000.0, BLOCK as u32).unwrap();
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    for _ in 0..blocks {
        events_out.clear();
        processor.process_block(
            BLOCK,
            &inputs,
            &mut outputs,
            (&events_in, &mut events_out),
            None,
        );
    }
    instance.deactivate(processor).unwrap();
}

/// Sets every parameter to a value of its own, renders so the plugin takes them, and
/// saves.
pub(crate) fn save_edited(path: &Path) -> Vec<u8> {
    let mut source = open(path);
    for (index, (id, _, min, max)) in state_params(&source).into_iter().enumerate() {
        let position = ((index as f64 * 0.37) + 0.11).fract();
        source
            .set_param(id, (min + (max - min) * position) as f32)
            .unwrap();
    }
    run_blocks(&mut source, 2);
    source.poll();
    source.save_state().unwrap()
}

/// Loads a state; the values the unit then reports, and the state it saves back.
pub(crate) fn load(path: &Path, state: &[u8]) -> String {
    let mut target = open(path);
    target.load_state(state).unwrap();
    let values: String = state_params(&target)
        .into_iter()
        .map(|(id, name, _, _)| format!("{name} ({id:#x}) = {:?}\n", target.param_value(id)))
        .collect();
    format!("{values}saved back: {:?}\n", target.save_state().unwrap())
}

/// Loads a state; the values the unit then reports, by parameter name. An AUv3 hosted
/// through AudioToolbox's v2 bridge has parameter IDs the bridge derives from its key paths,
/// and a state dictionary that crossed XPC is re-encoded, so a comparison with an AU v2
/// build goes by name and value.
pub(crate) fn load_values(path: &Path, state: &[u8]) -> String {
    let mut target = open(path);
    target.load_state(state).unwrap();
    state_params(&target)
        .into_iter()
        .map(|(id, name, _, _)| format!("{name} = {:?}\n", target.param_value(id)))
        .collect()
}

/// Renders `blocks` blocks of deterministic noise, a note for instruments, and one
/// automation point per parameter every few blocks, at an offset that moves.
pub(crate) fn render(path: &Path, blocks: usize) -> Vec<Vec<f32>> {
    let mut instance = open(path);
    let all = instance.params();
    // By name, as in `state_params`.
    let mut params: Vec<(u32, f64, f64, &str)> = all
        .iter()
        .filter(|param| {
            param.flags
                & (clap_sys::ext::params::CLAP_PARAM_IS_READONLY
                    | clap_sys::ext::params::CLAP_PARAM_IS_HIDDEN
                    | clap_sys::ext::params::CLAP_PARAM_IS_BYPASS)
                == 0
        })
        .map(|param| (param.id, param.min, param.max, param.name.as_str()))
        .collect();
    params.sort_by(|a, b| a.3.cmp(b.3));
    let instrument = instance.description().is_instrument();
    let inputs_count = instance.bus_channels(true).iter().sum::<u32>() as usize;
    let outputs_count = instance.bus_channels(false).iter().sum::<u32>() as usize;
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
            for (index, &(param_id, min, max, _)) in params.iter().enumerate() {
                let position = ((block as f64 * 0.13) + index as f64 * 0.29).fract();
                events_in.push(Event {
                    time: ((block * 31 + index * 17) % BLOCK) as u32,
                    kind: EventKind::ParamValue {
                        param_id,
                        note: NoteTarget::ALL,
                        value: min + (max - min) * position,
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
    rendered
}

pub(crate) fn samples(bytes: Vec<u8>) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_bits(u32::from_le_bytes(chunk.try_into().unwrap())))
        .collect()
}

pub(crate) fn assert_same_samples(project: &str, expected: &[f32], actual: &[f32]) {
    assert_eq!(expected.len(), actual.len(), "{project}: sample counts");
    let first = expected
        .iter()
        .zip(actual)
        .position(|(a, b)| a.to_bits() != b.to_bits());
    assert_eq!(
        first,
        None,
        "{project}: differs from sample {first:?}: {:?} against {:?}",
        first.map(|at| &expected[at..(at + 4).min(expected.len())]),
        first.map(|at| &actual[at..(at + 4).min(actual.len())]),
    );
    let energy: f32 = actual.iter().map(|sample| sample * sample).sum();
    assert!(energy > 0.0, "{project}: rendered silence");
}
