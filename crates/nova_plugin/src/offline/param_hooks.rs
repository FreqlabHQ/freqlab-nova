//! `Dsp::param_changed` and the fixed-length smoothing styles, through the offline runner.

use super::OfflineRunner;
use super::tests::INFO;
use crate::{Block, Dsp, DspContext, PluginInfo};
use nova_params::{ParamSpec, Smoothing};

/// Records `param_changed` calls and the gain's smoothed values.
struct Listener {
    changes: Vec<(usize, f32)>,
    smoothed: Vec<f32>,
}

impl Dsp for Listener {
    type Sample = f32;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Listener {
            changes: Vec::new(),
            smoothed: Vec::new(),
        }
    }
    fn param_changed(&mut self, index: usize, value: f32) {
        self.changes.push((index, value));
    }
    fn process(&mut self, block: &mut Block<'_>) {
        for _ in 0..block.len() {
            let value = block.smoothed(0);
            self.smoothed.push(value);
        }
    }
}

fn runner(smoothing: Smoothing) -> OfflineRunner<Listener> {
    let params: &'static [ParamSpec] = Box::leak(Box::new([
        ParamSpec {
            smoothing,
            min: 0.5,
            smoothing_ms: 1.0, // 48 samples at 48 kHz
            ..INFO.params[0]
        },
        ParamSpec::new("bypass", nova_params::ParamKind::Bool, 0.0, 1.0, 0.0),
    ]));
    let info: &'static PluginInfo = Box::leak(Box::new(PluginInfo { params, ..INFO }));
    let mut runner = OfflineRunner::<Listener>::new(info, 48_000.0, 64, 1);
    // Space for the test's blocks: the DSP mustn't allocate while processing.
    runner.dsp_mut().changes.reserve(16);
    runner.dsp_mut().smoothed.reserve(1024);
    runner
}

fn block(runner: &mut OfflineRunner<Listener>) {
    let mut channels = vec![vec![0.0; 64]];
    runner.process_block(&mut channels, &[]);
}

#[test]
fn param_changed_reports_each_change_once_before_its_block() {
    let mut runner = runner(Smoothing::Exponential);
    block(&mut runner);
    assert!(
        runner.dsp().changes.is_empty(),
        "new() had the start values"
    );
    runner.set_param("gain", 2.0);
    runner.set_param("bypass", 1.0);
    block(&mut runner);
    assert_eq!(runner.dsp().changes, [(0, 2.0), (1, 1.0)]);
    // The same value again is no change.
    runner.set_param("gain", 2.0);
    block(&mut runner);
    assert_eq!(runner.dsp().changes.len(), 2);
    // A loaded state reports what it changed.
    runner.load_state(&[("gain", 1.5)]);
    block(&mut runner);
    assert_eq!(runner.dsp().changes[2..], [(0, 1.5)]);
}

#[test]
fn linear_and_multiplicative_smoothing_land_in_exactly_smoothing_ms() {
    let mut linear = runner(Smoothing::Linear);
    linear.set_param("gain", 2.0);
    block(&mut linear);
    let values = &linear.dsp().smoothed;
    // From 1 to 2 in 48 equal steps, then held.
    assert!(
        (values[0] - (1.0 + 1.0 / 48.0)).abs() < 1e-6,
        "{}",
        values[0]
    );
    assert!((values[23] - 1.5).abs() < 1e-6, "{}", values[23]);
    assert_eq!(values[47], 2.0);
    assert!(values[48..].iter().all(|value| *value == 2.0));

    let mut multiplicative = runner(Smoothing::Multiplicative);
    multiplicative.set_param("gain", 2.0);
    block(&mut multiplicative);
    let values = &multiplicative.dsp().smoothed;
    // Equal ratios: half way through is the geometric middle, √2, not 1.5.
    assert!((values[23] - 2f32.sqrt()).abs() < 1e-4, "{}", values[23]);
    assert_eq!(values[47], 2.0);
}
