//! The native AAX builds of the examples in a fake Pro Tools (`fake_host`): what they
//! describe, their parameters and the automation handshake, state through chunks, bypass,
//! latency, meters, the side-chain and AudioSuite, and audio rendered bit-identically to
//! the CLAP and native VST3 builds of the same example.
//!
//! Built only with an AAX SDK (`NOVA_AAX_SDK`), so CI without one skips the file. The
//! tests in this file need the examples' bundles and are `#[ignore]`d for that: run them
//! with `cargo test -p nova_aax -- --ignored` once the bundles are built, and a missing
//! one fails its test. The hostile-host tests (`hostile_host`) use a stub plug-in of this
//! test binary and always run. To build the bundles, add `aax` to the example's formats
//! with IDs of your own, for Gain say
//!
//! ```toml
//! aax_manufacturer = "Frql"
//! aax_product = "NvGn"
//! aax_plugin_ids = { stereo = "NvGS", mono = "NvGM", "5.1" = "NvG5" }
//! ```
//!
//! (Ducker: a `stereo` ID), then `nova build -t clap,vst3,aax --backend
//! vst3=native,aax=native` in the example.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
#![cfg(nova_aax_sdk)]
#![deny(clippy::undocumented_unsafe_blocks)]
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "the fake host and the render helpers are test code outside any `#[test]`: a failed call fails the test"
)]

mod fake_host;
mod hostile_host;
mod stub_plugin;

use std::path::{Path, PathBuf};

use fake_host::{Automation, Field, Options, Plugin};
use nova_aax::sys::*;
use nova_graph::{Event, EventBuffer, EventKind, NoteTarget};
use nova_plugin_host::{ClapInstance, HostInfo};

const GAIN: (&str, &str, &str) = ("gain", "Nova Gain", "com.freqlab.nova-gain");
const DUCKER: (&str, &str, &str) = ("ducker", "Nova Ducker", "com.freqlab.nova-ducker");

fn aax((project, name, _): (&str, &str, &str)) -> Plugin {
    Plugin::load(&fake_host::bundle(project, name, "aaxplugin", true))
}

/// A four-character code of printable ASCII.
fn is_fourcc(value: i64) -> bool {
    u32::try_from(value).is_ok_and(|code| {
        code.to_be_bytes()
            .iter()
            .all(|byte| byte.is_ascii_graphic())
    })
}

#[test]
#[ignore = "needs the examples' native AAX bundles (see the top of this file)"]
fn gain_describes_its_effect_with_a_component_per_stem() {
    let plugin = aax(GAIN);
    assert_eq!(plugin.collection.manufacturer, "Freqlab");
    assert_eq!(plugin.collection.package_names, ["Nova Gain"]);
    assert_ne!(plugin.collection.package_version, 0);
    assert_eq!(plugin.sdk_version() >> 32, u64::from(AAX_SDK_VERSION));
    let effect = plugin.effect(GAIN.2);
    assert_eq!(effect.names[0], "Nova Gain");
    assert!(
        effect
            .proc(kAAX_ProcPtrID_Create_EffectParameters)
            .is_some()
    );
    assert!(
        effect.proc(kAAX_ProcPtrID_Create_EffectGUI).is_some(),
        "Gain has an editor"
    );
    // A component per stem plugin.toml lists: stereo among them, each with its own
    // four-character Native ID.
    let stems: Vec<i64> = effect
        .components
        .iter()
        .map(|component| {
            component
                .properties
                .get(AAX_eProperty_OutputStemFormat)
                .unwrap()
        })
        .collect();
    assert!(
        stems.contains(&i64::from(AAX_eStemFormat_Stereo)),
        "{stems:x?}"
    );
    let mut native_ids: Vec<i64> = effect
        .components
        .iter()
        .map(|component| {
            component
                .properties
                .get(AAX_eProperty_PlugInID_Native)
                .unwrap()
        })
        .collect();
    assert!(
        native_ids.iter().all(|&id| is_fourcc(id)),
        "{native_ids:x?}"
    );
    native_ids.sort_unstable();
    native_ids.dedup();
    assert_eq!(
        native_ids.len(),
        effect.components.len(),
        "one Native ID per stem"
    );
    let first = &effect.components[0].properties;
    let (manufacturer, product) = (
        first.get(AAX_eProperty_ManufacturerID).unwrap(),
        first.get(AAX_eProperty_ProductID).unwrap(),
    );
    assert!(is_fourcc(manufacturer) && is_fourcc(product));
    let mut audiosuite_ids: Vec<i64> = Vec::new();
    for component in &effect.components {
        let properties = &component.properties;
        assert_eq!(
            properties.get(AAX_eProperty_ManufacturerID),
            Some(manufacturer)
        );
        assert_eq!(properties.get(AAX_eProperty_ProductID), Some(product));
        assert_eq!(properties.get(AAX_eProperty_CanBypass), Some(1));
        assert_eq!(properties.get(AAX_eProperty_UsesClientGUI), Some(0));
        assert_eq!(
            properties.get(AAX_eProperty_RequiresChunkCallsOnMainThread),
            Some(1)
        );
        assert_eq!(
            properties.get(AAX_eProperty_InputStemFormat),
            properties.get(AAX_eProperty_OutputStemFormat)
        );
        audiosuite_ids.push(
            properties
                .get(AAX_eProperty_PlugInID_AudioSuite)
                .expect("an AudioSuite ID"),
        );
        assert!(component.process.is_some());
        let kinds: Vec<&Field> = component.fields.iter().map(|(_, field)| field).collect();
        assert!(kinds.contains(&&Field::AudioIn) && kinds.contains(&&Field::AudioOut));
        assert!(kinds.contains(&&Field::BufferLength));
        assert!(
            !kinds
                .iter()
                .any(|field| matches!(field, Field::SideChain | Field::Meters { .. }))
        );
        assert!(component.aux_outputs.is_empty());
    }
    audiosuite_ids.sort_unstable();
    audiosuite_ids.dedup();
    assert_eq!(
        audiosuite_ids.len(),
        effect.components.len(),
        "one AudioSuite ID per stem"
    );
}

#[test]
#[ignore = "needs the examples' native AAX bundles (see the top of this file)"]
fn ducker_describes_its_sidechain_and_gain_reduction_meter() {
    let plugin = aax(DUCKER);
    let effect = plugin.effect(DUCKER.2);
    assert_eq!(effect.meters.len(), 1, "{:?}", effect.meters);
    let meter = &effect.meters[0];
    assert!(!meter.name.is_empty(), "the meter is named");
    assert_eq!(
        meter.properties.get(AAX_eProperty_Meter_Type),
        Some(i64::from(AAX_eMeterType_CLGain))
    );
    assert_eq!(
        meter.properties.get(AAX_eProperty_Meter_Orientation),
        Some(i64::from(AAX_eMeterOrientation_TopRight))
    );
    for component in &effect.components {
        assert_eq!(
            component
                .properties
                .get(AAX_eProperty_SupportsSideChainInput),
            Some(1)
        );
        assert!(
            component
                .fields
                .iter()
                .any(|(_, field)| *field == Field::SideChain)
        );
        assert!(component.fields.iter().any(|(_, field)| *field
            == Field::Meters {
                ids: vec![meter.id]
            }));
    }
}

#[test]
#[ignore = "needs the examples' native AAX bundles (see the top of this file)"]
fn parameters_go_through_the_automation_handshake() {
    let plugin = aax(GAIN);
    let mut instance = plugin.instantiate(GAIN.2, plugin.stereo(GAIN.2), Options::default());
    let params = instance.params();
    let gain = params
        .iter()
        .find(|param| param.name == "Gain")
        .expect("Gain");
    assert_eq!(gain.id.len(), 8, "the core ID in hex: {}", gain.id);
    assert!(gain.automatable);
    assert_eq!(gain.steps, 2048);
    assert_eq!(gain.short_name, "Gain");
    assert!((gain.default - 60.0 / 72.0).abs() < 1e-9, "0 dB of -60..12");
    // Every automatable parameter was registered with the host.
    let registered: Vec<String> = instance
        .state
        .lock()
        .automation
        .iter()
        .filter_map(|call| match call {
            Automation::Register(id) => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert!(registered.contains(&gain.id));
    // The plug-in's own bypass parameter is the master bypass.
    let bypass = instance.master_bypass();
    assert_eq!(bypass, cDefaultMasterBypassID);
    assert!(
        params
            .iter()
            .any(|param| param.id == bypass && param.steps == 2)
    );

    let changes = instance.changes();
    instance.state.lock().automation.clear();
    instance.set_param(&gain.id, 0.25);
    let calls = instance.state.lock().automation.clone();
    assert_eq!(
        calls,
        [
            Automation::Touch(gain.id.clone()),
            Automation::Request(gain.id.clone(), 0.25),
            Automation::Release(gain.id.clone()),
            Automation::Current(gain.id.clone(), 0.25),
        ]
    );
    assert_eq!(instance.param_value(&gain.id), 0.25);
    assert_eq!(instance.changes(), changes + 1, "the compare light");
    // Text both ways, in the plug-in's units.
    assert_eq!(
        instance.value_to_text(&gain.id, 60.0 / 72.0).as_deref(),
        Some("0.0 dB")
    );
    let parsed = instance
        .text_to_value(&gain.id, "-24 dB")
        .expect("text to value");
    assert!((parsed - 0.5).abs() < 1e-9, "{parsed}");
    assert!(instance.text_to_value(&gain.id, "loud").is_none());
}

#[test]
#[ignore = "needs the examples' native AAX bundles (see the top of this file)"]
fn the_plugins_own_edits_reach_the_host_as_touch_request_release() {
    let plugin = aax(GAIN);
    let mut instance = plugin.instantiate(GAIN.2, plugin.stereo(GAIN.2), Options::default());
    // The DSP of Gain makes no edits; the queue is checked to stay quiet.
    instance.timer();
    let calls = instance.state.lock().automation.clone();
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Automation::Touch(_) | Automation::Request(..))),
        "{calls:?}"
    );
}

#[test]
#[ignore = "needs the examples' native AAX bundles (see the top of this file)"]
fn state_round_trips_through_a_chunk_and_compares() {
    let plugin = aax(GAIN);
    let mut first = plugin.instantiate(GAIN.2, plugin.stereo(GAIN.2), Options::default());
    let gain = first
        .params()
        .into_iter()
        .find(|param| param.name == "Gain")
        .unwrap();
    first.set_param(&gain.id, 0.3125);
    let (id, chunk) = first.save_chunk();
    assert_eq!(id, u32::from_be_bytes(*b"clap"));
    assert!(
        first.compare_chunk(id, &chunk),
        "a chunk compares equal to the state it saved"
    );

    let mut second = plugin.instantiate(GAIN.2, plugin.stereo(GAIN.2), Options::default());
    assert!(!second.compare_chunk(id, &chunk));
    second.state.lock().automation.clear();
    assert_eq!(second.load_chunk(id, &chunk), AAX_SUCCESS);
    assert_eq!(second.param_value(&gain.id), 0.3125);
    // The host hears the value the chunk changed.
    assert!(
        second
            .state
            .lock()
            .automation
            .contains(&Automation::Current(gain.id.clone(), 0.3125))
    );
    assert_eq!(second.save_chunk().1, chunk);
    assert_eq!(
        second.load_chunk(u32::from_be_bytes(*b"nope"), &chunk),
        AAX_ERROR_INVALID_CHUNK_ID
    );
    assert_ne!(second.load_chunk(id, b"not a nova state"), AAX_SUCCESS);
}

/// Deterministic noise.
fn noise(seed: &mut u32) -> f32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    (*seed as f32 / u32::MAX as f32) * 2.0 - 1.0
}

#[test]
#[ignore = "needs the examples' native AAX bundles (see the top of this file)"]
fn bypass_passes_the_input_through_and_latency_is_reported() {
    let plugin = aax(GAIN);
    let mut instance = plugin.instantiate(GAIN.2, plugin.stereo(GAIN.2), Options::default());
    assert_eq!(
        instance.state.lock().latency,
        Some(0),
        "the latency at initialisation"
    );
    let gain = instance
        .params()
        .into_iter()
        .find(|param| param.name == "Gain")
        .unwrap();
    instance.set_param(&gain.id, 0.0);
    let mut seed = 7;
    let input: Vec<Vec<f32>> = (0..2)
        .map(|_| (0..256).map(|_| noise(&mut seed)).collect())
        .collect();
    for _ in 0..64 {
        instance.process(&input, None);
    }
    let processed = instance.process(&input, None);
    let level = processed[0].iter().map(|s| s.abs()).sum::<f32>();
    assert!(level < 1.0, "-60 dB is nearly silent: {level}");
    let bypass = instance.master_bypass();
    instance.set_param(&bypass, 1.0);
    // Everything reaches the algorithm through the instance: no component has a data port.
    assert!(
        !instance
            .component
            .fields
            .iter()
            .any(|(_, field)| matches!(field, Field::DataIn { .. }))
    );
    // The plug-in ramps into its bypass; once there, the input passes through.
    let mut bypassed = Vec::new();
    for _ in 0..16 {
        bypassed = instance.process(&input, None);
    }
    assert_eq!(
        bypassed, input,
        "the master bypass passes the input through"
    );
    instance.set_param(&bypass, 0.0);
    let resumed = instance.process(&input, None);
    assert_ne!(resumed, input);
}

#[test]
#[ignore = "needs the examples' native AAX bundles (see the top of this file)"]
fn the_ducker_meters_gain_reduction_from_its_sidechain() {
    let plugin = aax(DUCKER);
    let mut instance = plugin.instantiate(DUCKER.2, plugin.stereo(DUCKER.2), Options::default());
    let mut seed = 99;
    let music: Vec<Vec<f32>> = (0..2)
        .map(|_| (0..256).map(|_| noise(&mut seed) * 0.5).collect())
        .collect();
    let quiet = vec![0.0f32; 256];
    let loud: Vec<f32> = (0..256).map(|_| noise(&mut seed)).collect();
    let mut unducked = Vec::new();
    for _ in 0..32 {
        unducked = instance.process(&music, Some(&quiet));
    }
    let resting = instance.meters()[0];
    let mut ducked = Vec::new();
    for _ in 0..64 {
        ducked = instance.process(&music, Some(&loud));
    }
    let reducing = instance.meters()[0];
    let energy = |channels: &[Vec<f32>]| channels.iter().flatten().map(|s| s * s).sum::<f32>();
    assert!(
        energy(&ducked) < energy(&unducked) * 0.9,
        "a loud side-chain ducks the music"
    );
    assert!(
        reducing > resting,
        "the meter shows the reduction: {resting} -> {reducing}"
    );
    // Nothing connected: the side-chain reads silence.
    for _ in 0..64 {
        instance.process(&music, None);
    }
    assert!(instance.meters()[0] < reducing);
}

#[test]
#[ignore = "needs the examples' native AAX bundles (see the top of this file)"]
fn audiosuite_instances_initialise() {
    let plugin = aax(GAIN);
    let mut instance = plugin.instantiate(
        GAIN.2,
        plugin.stereo(GAIN.2),
        Options {
            audiosuite: true,
            ..Options::default()
        },
    );
    let input = vec![vec![0.5f32; 64]; 2];
    let output = instance.process(&input, None);
    assert_eq!(output.len(), 2);
}

#[test]
#[ignore = "needs the examples' native AAX bundles (see the top of this file)"]
fn every_object_is_released() {
    let plugin = aax(GAIN);
    {
        let instance = plugin.instantiate(GAIN.2, plugin.stereo(GAIN.2), Options::default());
        let gui = instance.create_gui().expect("Gain has a GUI");
        let (width, height) = gui.view_size().expect("a view size");
        assert!(width > 0.0 && height > 0.0);
        let (min_width, min_height) = gui.minimum_view_size().expect("a minimum size");
        assert!(min_width <= width && min_height <= height);
        assert_eq!(gui.detach(), AAX_SUCCESS);
    }
    assert_eq!(plugin.live_objects(), 0, "ACFCanUnloadNow");
}

const BLOCK: usize = 256;

/// The example's CLAP, native VST3 and native AAX bundles.
fn builds((project, name, _): (&str, &str, &str)) -> (PathBuf, PathBuf, PathBuf) {
    (
        fake_host::bundle(project, name, "clap", false),
        fake_host::bundle(project, name, "vst3", true),
        fake_host::bundle(project, name, "aaxplugin", true),
    )
}

/// Normalized values per block for each automated parameter (`None`: unchanged).
fn automation(params: usize, block: usize) -> Vec<Option<f64>> {
    (0..params)
        .map(|index| {
            (block % 4 == 1).then(|| ((block as f64 * 0.13) + index as f64 * 0.29).fract())
        })
        .collect()
}

fn render_clap(
    path: &Path,
    plugin_id: &str,
    ids: &[(u32, f64, f64)],
    sidechain: bool,
    blocks: usize,
) -> Vec<Vec<f32>> {
    let mut instance = ClapInstance::load(path, plugin_id, &HostInfo::default()).unwrap();
    let inputs_count: usize = instance
        .audio_ports(true)
        .iter()
        .map(|port| port.channels as usize)
        .sum();
    let outputs_count: usize = instance
        .audio_ports(false)
        .iter()
        .map(|port| port.channels as usize)
        .sum();
    let mut processor = instance.activate(48_000.0, 1, BLOCK as u32).unwrap();
    render(
        blocks,
        inputs_count,
        outputs_count,
        sidechain,
        |block, inputs, outputs| {
            let mut events = EventBuffer::default();
            for ((id, min, max), value) in ids.iter().zip(automation(ids.len(), block)) {
                if let Some(value) = value {
                    events.push(Event {
                        time: 0,
                        kind: EventKind::ParamValue {
                            param_id: *id,
                            note: NoteTarget::ALL,
                            value: value * (max - min) + min,
                        },
                    });
                }
            }
            let mut out_events = EventBuffer::default();
            processor.process_block(BLOCK, inputs, outputs, (&events, &mut out_events), None);
        },
    )
}

fn render_vst3(
    path: &Path,
    ids: &[(u32, f64, f64)],
    sidechain: bool,
    blocks: usize,
) -> Vec<Vec<f32>> {
    let mut instance = nova_plugin_host::vst3::Vst3Instance::load(path, None).unwrap();
    let inputs_count = instance.active_bus_channels(true).iter().sum::<u32>() as usize;
    let outputs_count = instance.active_bus_channels(false).iter().sum::<u32>() as usize;
    let mut processor = instance.activate(48_000.0, BLOCK as u32).unwrap();
    render(
        blocks,
        inputs_count,
        outputs_count,
        sidechain,
        |block, inputs, outputs| {
            let mut events = EventBuffer::default();
            for ((id, _, _), value) in ids.iter().zip(automation(ids.len(), block)) {
                if let Some(value) = value {
                    events.push(Event {
                        time: 0,
                        kind: EventKind::ParamValue {
                            param_id: *id,
                            note: NoteTarget::ALL,
                            value,
                        },
                    });
                }
            }
            let mut out_events = EventBuffer::default();
            processor.process_block(BLOCK, inputs, outputs, (&events, &mut out_events), None);
        },
    )
}

/// `bypass` is the CLAP ID of the plug-in's bypass, which AAX knows as its master bypass.
fn render_aax(
    path: &Path,
    effect_id: &str,
    ids: &[(u32, f64, f64)],
    bypass: Option<u32>,
    sidechain: bool,
    blocks: usize,
) -> Vec<Vec<f32>> {
    let plugin = Plugin::load(path);
    let mut instance = plugin.instantiate(effect_id, plugin.stereo(effect_id), Options::default());
    let master_bypass = instance.master_bypass();
    let aax_ids: Vec<String> = ids
        .iter()
        .map(|&(id, _, _)| {
            if Some(id) == bypass {
                master_bypass.clone()
            } else {
                format!("{id:08x}")
            }
        })
        .collect();
    let (main_in, main_out, _) = instance.stem_channels();
    let inputs_count = main_in + usize::from(sidechain) * 2;
    render(
        blocks,
        inputs_count,
        main_out,
        sidechain,
        |block, inputs, outputs| {
            for (id, value) in aax_ids.iter().zip(automation(ids.len(), block)) {
                if let Some(value) = value {
                    instance.automate(id, value);
                }
            }
            // AAX side-chains are mono: the side-chain bus's first channel (the renders feed
            // every side-chain channel the same signal).
            let sidechain = sidechain.then(|| inputs[main_in].clone());
            let rendered = instance.process(&inputs[..main_in], sidechain.as_deref());
            for (output, rendered) in outputs.iter_mut().zip(rendered) {
                *output = rendered;
            }
        },
    )
}

/// `blocks` blocks of noise (the side-chain bus, after the main inputs, gets one signal on
/// each of its two channels), each processed by `process`.
fn render(
    blocks: usize,
    inputs_count: usize,
    outputs_count: usize,
    sidechain: bool,
    mut process: impl FnMut(usize, &[Vec<f32>], &mut [Vec<f32>]),
) -> Vec<Vec<f32>> {
    let mut seed = 0x1234_5678_u32;
    let mut rendered = vec![Vec::new(); outputs_count];
    let main = if sidechain {
        inputs_count - 2
    } else {
        inputs_count
    };
    for block in 0..blocks {
        let mut inputs: Vec<Vec<f32>> = (0..main)
            .map(|_| (0..BLOCK).map(|_| noise(&mut seed) * 0.5).collect())
            .collect();
        if sidechain {
            let key: Vec<f32> = (0..BLOCK)
                .map(|_| {
                    if (block / 8) % 2 == 1 {
                        noise(&mut seed)
                    } else {
                        0.0
                    }
                })
                .collect();
            inputs.push(key.clone());
            inputs.push(key);
        }
        let mut outputs = vec![vec![0.0f32; BLOCK]; outputs_count];
        process(block, &inputs, &mut outputs);
        for (channel, output) in rendered.iter_mut().zip(outputs) {
            channel.extend(output);
        }
    }
    rendered
}

fn assert_identical(project: &str, what: &str, expected: &[Vec<f32>], actual: &[Vec<f32>]) {
    assert_eq!(
        expected.len(),
        actual.len(),
        "{project} ({what}): channel counts"
    );
    for (channel, (expected, actual)) in expected.iter().zip(actual).enumerate() {
        let first = expected
            .iter()
            .zip(actual)
            .position(|(a, b)| a.to_bits() != b.to_bits());
        assert_eq!(
            first,
            None,
            "{project} ({what}): channel {channel} differs from sample {first:?}: {:?} against {:?}",
            first.map(|at| &expected[at..(at + 4).min(expected.len())]),
            first.map(|at| &actual[at..(at + 4).min(actual.len())]),
        );
    }
    let energy: f32 = actual.iter().flatten().map(|sample| sample * sample).sum();
    assert!(energy > 0.0, "{project}: rendered silence");
}

fn parity(example: (&str, &str, &str), sidechain: bool) {
    let (clap, vst3, aax) = builds(example);
    let (project, _, plugin_id) = example;
    // The automatable parameters, as the CLAP build lists them.
    let instance = ClapInstance::load(&clap, plugin_id, &HostInfo::default()).unwrap();
    let ids: Vec<(u32, f64, f64)> = instance
        .params()
        .iter()
        .filter(|param| param.flags & clap_sys::ext::params::CLAP_PARAM_IS_AUTOMATABLE != 0)
        .filter(|param| param.flags & clap_sys::ext::params::CLAP_PARAM_IS_READONLY == 0)
        .map(|param| (param.id, param.min, param.max))
        .collect();
    let bypass = instance
        .params()
        .iter()
        .find(|param| param.flags & clap_sys::ext::params::CLAP_PARAM_IS_BYPASS != 0)
        .map(|param| param.id);
    drop(instance);
    assert!(!ids.is_empty());
    let blocks = 64;
    let from_clap = render_clap(&clap, plugin_id, &ids, sidechain, blocks);
    let from_vst3 = render_vst3(&vst3, &ids, sidechain, blocks);
    let from_aax = render_aax(&aax, plugin_id, &ids, bypass, sidechain, blocks);
    // The renders' main outputs (the CLAP and VST3 builds may have more ports).
    let main = from_aax.len();
    assert_identical(project, "AAX against CLAP", &from_clap[..main], &from_aax);
    assert_identical(
        project,
        "AAX against native VST3",
        &from_vst3[..main],
        &from_aax,
    );
}

#[test]
#[ignore = "needs the examples' native AAX bundles (see the top of this file)"]
fn gain_renders_the_same_samples_as_its_clap_and_vst3_builds() {
    parity(GAIN, false);
}

#[test]
#[ignore = "needs the examples' native AAX bundles (see the top of this file)"]
fn ducker_renders_the_same_samples_as_its_clap_and_vst3_builds() {
    parity(DUCKER, true);
}
