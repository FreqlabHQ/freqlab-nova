use super::super::output::DEFAULT_EVENT_CAPACITY;
use super::*;
use crate::offline::OfflineRunner;
use crate::{Dsp, DspContext};

/// Adds 1 to channel 0 and 2 to channel 1 frame by frame, then marks each 4-frame
/// piece with a note at its start.
struct Pieces {
    offsets: Vec<(usize, usize, usize)>,
}

impl Dsp for Pieces {
    type Sample = f32;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Pieces {
            offsets: Vec::with_capacity(16),
        }
    }
    fn process(&mut self, block: &mut Block<'_>) {
        block.for_each_frame(|_, frame| {
            for (channel, sample) in frame.iter_mut().enumerate() {
                *sample += channel as f32 + 1.0;
            }
        });
        let outer_notes = block.events().len();
        let offsets = &mut self.offsets;
        block.for_each_sub_block(4, |at, piece| {
            offsets.push((at, piece.len(), piece.events().len() + outer_notes * 100));
            piece.send_note(Event::note_on(0, 60 + at as u8, 1.0));
            if let Some(samples) = piece.channel_mut(0) {
                samples[0] = -1.0;
            }
        });
        assert_eq!(block.len(), 10, "restored");
        assert_eq!(block.events().len(), outer_notes, "restored");
    }
}

#[test]
fn frames_and_sub_blocks_cover_the_block() {
    let mut runner =
        OfflineRunner::<Pieces>::new(&crate::offline::tests::INSTRUMENT_INFO, 48_000.0, 64, 2);
    let mut block = vec![vec![0.0; 10], vec![0.0; 10]];
    runner.process_block(&mut block, &[Event::note_on(3, 40, 1.0)]);
    assert_eq!(
        runner.dsp().offsets,
        [(0, 4, 100), (4, 4, 100), (8, 2, 100)],
        "notes are the whole block's, empty inside a piece"
    );
    assert_eq!(
        block[0],
        [-1.0, 1.0, 1.0, 1.0, -1.0, 1.0, 1.0, 1.0, -1.0, 1.0]
    );
    assert_eq!(block[1], [2.0; 10]);
    let times: Vec<(u32, u8)> = runner
        .sent_notes()
        .iter()
        .filter_map(|note| match note.kind {
            crate::EventKind::NoteOn { key, .. } => Some((note.time, key)),
            _ => None,
        })
        .collect();
    assert_eq!(
        times,
        [(0, 60), (4, 64), (8, 68)],
        "times relative to each piece"
    );
}

/// Sends 1500 notes in one block.
struct Burst<const CAPACITY: usize>;

impl<const CAPACITY: usize> Dsp for Burst<CAPACITY> {
    type Sample = f32;

    const EVENT_CAPACITY: usize = CAPACITY;
    fn new(_: &DspContext, _: &[f32]) -> Self {
        Burst
    }
    fn process(&mut self, block: &mut Block<'_>) {
        for index in 0..1500 {
            block.send_note(Event::note_on(0, (index % 128) as u8, 1.0));
        }
    }
}

#[test]
fn the_event_capacity_is_the_plugins_choice() {
    let info = &crate::offline::tests::INSTRUMENT_INFO;
    let mut block = vec![vec![0.0; 16], vec![0.0; 16]];
    let mut default = OfflineRunner::<Burst<DEFAULT_EVENT_CAPACITY>>::new(info, 48_000.0, 64, 2);
    default.process_block(&mut block, &[]);
    assert_eq!(default.sent_notes().len(), DEFAULT_EVENT_CAPACITY);
    let mut large = OfflineRunner::<Burst<2048>>::new(info, 48_000.0, 64, 2);
    large.process_block(&mut block, &[]);
    assert_eq!(
        large.sent_notes().len(),
        1500,
        "no allocation, nothing dropped"
    );
}

/// A gain parameter smoothed linearly over 4 samples (at 1 kHz), read 4× oversampled.
struct Oversampled {
    values: Vec<f32>,
}

static SMOOTHED: &[crate::params::ParamSpec] = &[crate::params::ParamSpec {
    smoothing_ms: 4.0,
    smoothing: crate::params::Smoothing::Linear,
    ..crate::params::ParamSpec::new("level", crate::params::ParamKind::Float, 0.0, 1.0, 0.0)
}];

impl Dsp for Oversampled {
    type Sample = f32;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Oversampled {
            values: vec![0.0; 64],
        }
    }
    fn process(&mut self, block: &mut Block<'_>) {
        let len = block.len();
        block.fill_smoothed_oversampled(0, 4, &mut self.values[..len * 4]);
        self.values.truncate(len * 4);
    }
}

#[test]
fn oversampled_smoothing_keeps_the_host_rate_timing() {
    let info: &'static crate::PluginInfo = Box::leak(Box::new(crate::PluginInfo {
        params: SMOOTHED,
        ..crate::offline::tests::INSTRUMENT_INFO
    }));
    let mut runner = OfflineRunner::<Oversampled>::new(info, 1000.0, 64, 2);
    runner.set_param("level", 1.0);
    let mut block = vec![vec![0.0; 8], vec![0.0; 8]];
    runner.process_block(&mut block, &[]);
    let values = &runner.dsp().values;
    assert_eq!(values.len(), 32);
    // A 4-sample ramp at the host rate is 16 oversampled steps of 1/16.
    for (index, value) in values.iter().take(16).enumerate() {
        assert!(
            (value - (index + 1) as f32 / 16.0).abs() < 1e-5,
            "{index}: {value}"
        );
    }
    assert!(values[16..].iter().all(|value| (value - 1.0).abs() < 1e-6));
}

/// Halves the output through `audio_block` in two sub-blocks and records the input view.
struct Blocks {
    seen_input: Vec<f32>,
}

impl Dsp for Blocks {
    type Sample = f32;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Blocks {
            seen_input: Vec::with_capacity(64),
        }
    }
    fn process(&mut self, block: &mut Block<'_>) {
        let input = block.input_block();
        assert_eq!(input.channel_count(), 2);
        self.seen_input.extend_from_slice(input.channel(1));
        let len = block.len();
        let mut audio = block.audio_block();
        assert_eq!((audio.channel_count(), audio.len()), (2, len));
        audio.sub_block(0, len / 2).apply_gain(0.5);
        audio.sub_block(len / 2, len).apply_gain(0.25);
        audio.single_channel(1).negate();
    }
}

#[test]
fn the_block_is_one_audio_block_over_every_channel() {
    let mut runner = OfflineRunner::<Blocks>::new(&crate::offline::tests::INFO, 48_000.0, 64, 2);
    let mut block = vec![vec![1.0; 8], vec![2.0; 8]];
    runner.process_block(&mut block, &[]);
    assert_eq!(block[0], [0.5, 0.5, 0.5, 0.5, 0.25, 0.25, 0.25, 0.25]);
    assert_eq!(block[1], [-1.0, -1.0, -1.0, -1.0, -0.5, -0.5, -0.5, -0.5]);
    assert_eq!(runner.dsp().seen_input, [2.0; 8]);
}

/// Records, per sample, whether `level` is smoothing and the crossfade weight of `mode`.
struct Switching {
    smoothing: Vec<bool>,
    mode: crate::Declick<bool>,
    mixes: Vec<(bool, bool, f32)>,
}

static SWITCHED: &[crate::params::ParamSpec] = &[
    crate::params::ParamSpec {
        smoothing_ms: 4.0,
        smoothing: crate::params::Smoothing::Linear,
        ..crate::params::ParamSpec::new("level", crate::params::ParamKind::Float, 0.0, 1.0, 0.0)
    },
    crate::params::ParamSpec::new("mode", crate::params::ParamKind::Bool, 0.0, 1.0, 0.0),
];

impl Dsp for Switching {
    type Sample = f32;

    fn new(context: &DspContext, _: &[f32]) -> Self {
        let mut mode = crate::Declick::new(false);
        // 3 ms at 1 kHz: a 3-sample crossfade.
        mode.set_time(3.0, context.sample_rate);
        Switching {
            smoothing: Vec::with_capacity(64),
            mode,
            mixes: Vec::with_capacity(64),
        }
    }
    fn process(&mut self, block: &mut Block<'_>) {
        block.declick_bool(1, &mut self.mode);
        for _ in 0..block.len() {
            self.smoothing.push(block.is_smoothing(0));
            block.smoothed(0);
            let switch = self.mode.next_value();
            self.mixes.push((switch.from, switch.to, switch.mix));
        }
        assert!(!block.is_smoothing(1), "bools step");
        assert!(!block.is_smoothing(99), "not a parameter");
    }
}

#[test]
fn is_smoothing_follows_the_smoother_and_declick_crossfades_a_bool() {
    let info: &'static crate::PluginInfo = Box::leak(Box::new(crate::PluginInfo {
        params: SWITCHED,
        ..crate::offline::tests::INSTRUMENT_INFO
    }));
    let mut runner = OfflineRunner::<Switching>::new(info, 1000.0, 64, 2);
    let mut block = vec![vec![0.0; 6], vec![0.0; 6]];
    runner.process_block(&mut block, &[]);
    assert!(runner.dsp().smoothing.iter().all(|smoothing| !smoothing));
    runner.set_param("level", 1.0);
    runner.set_param("mode", 1.0);
    runner.process_block(&mut block, &[]);
    let dsp = runner.dsp();
    // A 4-sample ramp: moving before each of its 4 steps, settled after.
    assert_eq!(dsp.smoothing[6..], [true, true, true, true, false, false]);
    let mixes = &dsp.mixes[6..];
    for (index, mix) in [1.0 / 3.0, 2.0 / 3.0, 1.0].into_iter().enumerate() {
        assert!(!mixes[index].0);
        assert!(mixes[index].1);
        assert!((mixes[index].2 - mix).abs() < 1e-6, "{index}: {mixes:?}");
    }
    assert!(mixes[3..].iter().all(|&m| m == (true, true, 1.0)));
}

/// Adds 1 to every sample, frame by frame.
struct AddOne;
impl Dsp for AddOne {
    type Sample = f32;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        AddOne
    }
    fn process(&mut self, block: &mut Block<'_>) {
        block.for_each_frame(|_, frame| frame.iter_mut().for_each(|sample| *sample += 1.0));
    }
}

#[test]
fn for_each_frame_reaches_every_channel_of_a_wide_bus() {
    let mut runner = OfflineRunner::<AddOne>::new(&crate::offline::tests::INFO, 48_000.0, 8, 70);
    let mut block = vec![vec![0.0; 8]; 70];
    runner.process_block(&mut block, &[]);
    assert_eq!(block, vec![vec![1.0; 8]; 70]);
}

#[test]
fn bus_masks_skip_the_main_port_and_ports_past_the_mask_are_off() {
    let all = ActiveBuses::from_ports(u64::MAX, true, u64::MAX, false);
    assert_eq!(all.inputs, u64::MAX >> 1, "bus 63's port has no bit");
    assert_eq!(all.outputs, u64::MAX);
    // Main and the second sidechain on; main output off, its first extra bus on.
    let some = ActiveBuses::from_ports(0b101, true, 0b10, true);
    assert_eq!(some.inputs, 0b10);
    assert_eq!(some.outputs, 0b1);
}
