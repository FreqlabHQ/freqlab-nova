//! One plugin in three formats through one interface: Nova Gain's CLAP build, its VST3
//! build and its AU build (macOS), each scanned in a child process, created from its
//! description with `create_instance`, and chained in one graph. Skipped (with a note)
//! when the VST3 and AU bundles haven't been built.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use nova_graph::{EventBuffer, Graph, GraphConfig, NodeId};
use nova_plugin_host::{HostInfo, KnownPluginList, PluginFormat, create_instance};

const BLOCK: usize = 256;

#[test]
fn the_same_plugin_in_every_format_chains_in_one_graph() {
    let dir = common::scratch("formats");
    let clap = common::gain(&dir);
    #[cfg_attr(
        not(any(feature = "vst3", target_os = "macos")),
        allow(unused_mut, reason = "CLAP alone: nothing is added to the list")
    )]
    let mut files = vec![clap];
    #[cfg(feature = "vst3")]
    files.extend(common::wrapped_bundle("gain", "Nova Gain", "vst3"));
    #[cfg(target_os = "macos")]
    files.extend(common::wrapped_bundle("gain", "Nova Gain", "component"));
    let mut list = KnownPluginList::new();
    let scanner = common::scanner();
    for file in &files {
        list.scan_file(&scanner, file).expect("scan");
    }
    let formats: Vec<PluginFormat> = list.plugins().iter().map(|p| p.format).collect();
    assert_eq!(formats.len(), files.len(), "{formats:?}");

    let (mut graph, mut processor) = Graph::new(GraphConfig::new(48_000.0, BLOCK));
    let mut instances = Vec::new();
    let mut previous = NodeId::INPUT;
    for description in list.plugins() {
        let mut instance = create_instance(description, &HostInfo::default()).expect("create");
        assert_eq!(instance.format(), description.format);
        assert_eq!(instance.name(), "Nova Gain");
        let level = instance
            .params()
            .into_iter()
            .find(|p| p.name == "Gain")
            .expect("Gain")
            .id;
        // Every format sees Nova Gain's 0..1 host value for -60..12 dB.
        instance.set_param(level, (-6.0 + 60.0) / 72.0).unwrap();
        let text = instance
            .param_to_text(level, (-6.0 + 60.0) / 72.0)
            .unwrap_or_default();
        assert!(text.contains("-6"), "{:?}: {text}", description.format);
        let node = graph.add_boxed(instance.activate(48_000.0, BLOCK as u32).unwrap());
        assert!(instance.is_active());
        graph.connect_audio(previous, node).unwrap();
        previous = node;
        instances.push(instance);
    }
    graph.connect_audio(previous, NodeId::OUTPUT).unwrap();
    graph.commit();
    let input = vec![vec![1.0_f32; BLOCK]; 2];
    let mut output = vec![vec![0.0_f32; BLOCK]; 2];
    let events_in = EventBuffer::default();
    let mut events_out = EventBuffer::default();
    for _ in 0..40 {
        events_out.clear();
        processor.process_block(
            BLOCK,
            &input,
            &mut output,
            (&events_in, &mut events_out),
            None,
        );
        for instance in &mut instances {
            instance.poll();
        }
    }
    let expected = 0.501_187_f32.powi(instances.len() as i32);
    let level = output[0][BLOCK - 1];
    assert!(
        (level - expected).abs() < 0.01,
        "{} formats: {level} vs {expected}",
        instances.len()
    );
    drop(processor);
    drop(graph);
    assert!(instances.iter().all(|instance| !instance.is_active()));
    let _ = std::fs::remove_dir_all(&dir);
}
