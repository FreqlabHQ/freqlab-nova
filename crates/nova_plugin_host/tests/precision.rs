//! 64-bit buffers to a hosted CLAP plugin.

#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]

mod common;

use nova_alloc_check::{CheckingAllocator, assert_no_alloc};
use nova_graph::EventBuffer;
use nova_plugin_host::{ClapInstance, HostError, HostInfo, Precision};

#[global_allocator]
static ALLOCATOR: CheckingAllocator = CheckingAllocator;

const BLOCK: usize = 256;

#[test]
fn a_plugin_with_64_bit_ports_processes_double_buffers_like_single_ones() {
    let dir = common::scratch("precision");
    let widener = common::widener(&dir);
    let gain = common::gain(&dir);
    let host = HostInfo::default();
    let mut plain = ClapInstance::load(&gain, "com.freqlab.nova-gain", &host).unwrap();
    assert!(!plain.supports_double_precision());
    assert_eq!(
        plain.set_precision(Precision::F64),
        Err(HostError::Unsupported("64-bit audio ports"))
    );

    let input: Vec<f64> = (0..BLOCK).map(|n| (n as f64 * 0.07).sin() * 0.5).collect();
    let render = |precision: Precision| -> Vec<Vec<f64>> {
        let mut instance = ClapInstance::load(&widener, "com.freqlab.nova-widener", &host).unwrap();
        assert!(instance.supports_double_precision());
        instance.set_precision(precision).unwrap();
        let mut processor = instance.activate(48_000.0, 1, BLOCK as u32).unwrap();
        assert_eq!(processor.precision(), precision);
        let events_in = EventBuffer::default();
        let mut events_out = EventBuffer::default();
        let mut out = Vec::new();
        match precision {
            Precision::F64 => {
                let inputs = vec![input.clone(), input.clone()];
                let mut outputs = vec![vec![0.0_f64; BLOCK]; 2];
                for _ in 0..8 {
                    assert_no_alloc(|| {
                        processor.process_block_f64(
                            BLOCK,
                            &inputs,
                            &mut outputs,
                            (&events_in, &mut events_out),
                            None,
                        )
                    });
                }
                out = outputs;
            }
            Precision::F32 => {
                let narrow: Vec<f32> = input.iter().map(|x| *x as f32).collect();
                let inputs = vec![narrow.clone(), narrow];
                let mut outputs = vec![vec![0.0_f32; BLOCK]; 2];
                for _ in 0..8 {
                    assert_no_alloc(|| {
                        processor.process_block(
                            BLOCK,
                            &inputs,
                            &mut outputs,
                            (&events_in, &mut events_out),
                            None,
                        )
                    });
                }
                out.extend(
                    outputs
                        .iter()
                        .map(|c| c.iter().map(|x| *x as f64).collect()),
                );
            }
        }
        out
    };
    let (narrow, wide) = (render(Precision::F32), render(Precision::F64));
    assert!(
        wide.iter().flatten().any(|s| s.abs() > 0.01),
        "it makes sound"
    );
    for (a, b) in narrow.iter().flatten().zip(wide.iter().flatten()) {
        assert!((a - b).abs() < 1e-6, "{a} vs {b}");
    }
}
