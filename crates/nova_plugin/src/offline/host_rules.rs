//! The offline runner follows the rules a host-driven plugin runs under: automation
//! splits, the bypass crossfade and the non-finite guard.

use super::tests::INFO;
use super::{OfflineRunner, TimedEvent};
use crate::{Block, Dsp, DspContext, PluginInfo};
use nova_params::{ParamKind, ParamSpec};

/// Multiplies by the gain parameter; `MIN_SEGMENT` stays at its default of 32.
struct Scale;
impl Dsp for Scale {
    type Sample = f32;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Scale
    }
    fn process(&mut self, block: &mut Block<'_>) {
        let gain = block.param(0);
        block.for_each_channel(|_, samples| samples.iter_mut().for_each(|s| *s *= gain));
    }
}

#[test]
fn a_rendered_parameter_change_close_after_a_split_lands_at_that_split() {
    let mut runner = OfflineRunner::<Scale>::new(&INFO, 48_000.0, 64, 2);
    let param = |sample, value| TimedEvent::Param {
        sample,
        key: "gain".into(),
        value,
    };
    // 40 is at least MIN_SEGMENT into the block, so the block splits there. 50 is less
    // than MIN_SEGMENT after that split: its value applies from 40, as in a host.
    let (output, _) = runner.render(
        &vec![vec![0.5; 64]; 2],
        &[param(40, 2.0), param(50, 0.5)],
        false,
    );
    assert_eq!(output[0][..40], [0.5; 40]);
    assert_eq!(output[0][40..], [0.25; 24]);
}

/// The gain parameter and a bypass parameter.
fn with_bypass() -> &'static PluginInfo {
    let params: &'static [ParamSpec] = Box::leak(Box::new([
        INFO.params[0],
        ParamSpec {
            bypass: true,
            ..ParamSpec::new("bypass", ParamKind::Bool, 0.0, 1.0, 0.0)
        },
    ]));
    Box::leak(Box::new(PluginInfo { params, ..INFO }))
}

/// Outputs silence and reports four samples of latency.
struct Mute;
impl Dsp for Mute {
    type Sample = f32;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Mute
    }
    fn latency(&self) -> u32 {
        4
    }
    fn process(&mut self, block: &mut Block<'_>) {
        block.for_each_channel(|_, samples| samples.fill(0.0));
    }
}

#[test]
fn bypass_crossfades_to_the_input_delayed_by_the_latency() {
    let mut runner = OfflineRunner::<Mute>::new(with_bypass(), 48_000.0, 64, 1);
    runner.set_param("bypass", 1.0);
    // A ramp, so each output sample shows which input sample it is.
    let input = |block: usize| -> Vec<f32> { (0..64).map(|n| (block * 64 + n) as f32).collect() };
    let mut first = vec![input(0)];
    runner.process_block(&mut first, &[]);
    // The fade takes 10 ms (480 samples): part of the dry signal after one block.
    assert!(
        first[0][63] > 0.0 && first[0][63] < 59.0,
        "{}",
        first[0][63]
    );
    let mut last = Vec::new();
    for block in 1..=8 {
        last = vec![input(block)];
        runner.process_block(&mut last, &[]);
    }
    // Fully bypassed: the input, four samples late.
    let expected: Vec<f32> = (0..64).map(|n| (8 * 64 + n - 4) as f32).collect();
    assert_eq!(last[0], expected);
}

/// Outputs NaN while the gain is above 1; counts resets.
struct Unstable {
    resets: u32,
}
impl Dsp for Unstable {
    type Sample = f32;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Unstable { resets: 0 }
    }
    fn process(&mut self, block: &mut Block<'_>) {
        if block.param(0) > 1.0 {
            block.for_each_channel(|_, samples| samples.fill(f32::NAN));
        }
    }
    fn reset(&mut self) {
        self.resets += 1;
    }
}

#[test]
fn a_block_the_dsp_fills_with_nan_is_silenced_and_the_dsp_reset() {
    let mut runner = OfflineRunner::<Unstable>::new(&INFO, 48_000.0, 64, 2);
    runner.set_param("gain", 2.0);
    let mut block = vec![vec![0.5; 64]; 2];
    runner.process_block(&mut block, &[]);
    assert_eq!(block, vec![vec![0.0; 64]; 2]);
    assert_eq!(runner.dsp().resets, 1);
    // A finite block passes untouched.
    runner.set_param("gain", 1.0);
    let mut block = vec![vec![0.5; 64]; 2];
    runner.process_block(&mut block, &[]);
    assert_eq!(block, vec![vec![0.5; 64]; 2]);
    assert_eq!(runner.dsp().resets, 1);
}
