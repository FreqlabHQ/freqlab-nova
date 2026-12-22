//! What the processor loses is counted, what it can keep is kept, and a loss that
//! repeats every block is reported at the pace of [`DropReport`](super::super::drops).

use nova_plugin_api::{
    ActiveProcessor, AudioPortBuffer, AudioProcessBuffer, EventBuffer, EventLists, InputEvent,
    InputEvents, MidiSysexEvent, OutputEvents, ProcessContext,
};

use super::shared_for;
use crate::processor::NovaProcessor;
use crate::processor::drops::Drops;

const BLOCK: usize = 64;

static WITH_MIDI: crate::PluginInfo = crate::PluginInfo {
    midi_input: true,
    ..crate::offline::tests::INFO
};

/// One host call of `frames` frames (0 for a call without audio) carrying `events`.
fn call<D: crate::Dsp>(processor: &mut NovaProcessor<D>, frames: u32, events: &[InputEvent<'_>]) {
    let mut input = [[0.0_f32; BLOCK]; 2];
    let mut output = [[0.0_f32; BLOCK]; 2];
    let mut inputs = [input[0].as_mut_ptr(), input[1].as_mut_ptr()];
    let mut outputs = [output[0].as_mut_ptr(), output[1].as_mut_ptr()];
    let port = |pointers: &mut [*mut f32; 2]| AudioPortBuffer {
        data32: pointers.as_mut_ptr(),
        data64: std::ptr::null_mut(),
        channel_count: 2,
        latency: 0,
        constant_mask: 0,
    };
    let in_ports = [port(&mut inputs)];
    let mut out_ports = [port(&mut outputs)];
    // SAFETY: two channels of `BLOCK` samples per port, alive for the call.
    let audio =
        unsafe { AudioProcessBuffer::from_raw_buffers(&in_ports, &mut out_ports, frames) }.unwrap();
    let mut sent = EventBuffer::with_capacity(16, 0);
    let lists = EventLists {
        input: InputEvents::from_slice(events),
        output: OutputEvents::from_buffer(&mut sent),
    };
    processor
        .process(ProcessContext::new(frames, audio, lists, None))
        .unwrap();
}

fn sysex(data: &[u8]) -> InputEvent<'_> {
    InputEvent::MidiSysex(MidiSysexEvent {
        time: 0,
        port_index: 0,
        data,
    })
}

/// Keeps the SysEx it is handed: `(time, first data byte)`.
struct KeepsSysEx(Vec<(u32, u8)>);
impl crate::Dsp for KeepsSysEx {
    type Sample = f32;

    fn new(_: &crate::DspContext, _: &[f32]) -> Self {
        Self(Vec::with_capacity(16))
    }
    fn process(&mut self, block: &mut crate::Block<'_>) {
        for (time, data) in block.sysex() {
            self.0.push((time, data[1]));
        }
    }
}

#[test]
fn sysex_in_a_call_without_audio_reaches_the_dsp_at_the_next_blocks_start() {
    let mut processor =
        NovaProcessor::<KeepsSysEx>::new(shared_for(&WITH_MIDI), 48_000.0, BLOCK as u32, None);
    call(&mut processor, 0, &[sysex(&[0xf0, 0x11, 0xf7])]);
    assert!(
        processor.engine.dsp.as_static().0.is_empty(),
        "no block has run yet"
    );
    assert_eq!(processor.drops.pending, Drops::default());

    // The next block's own message follows the one that waited.
    let own = [InputEvent::MidiSysex(MidiSysexEvent {
        time: 9,
        port_index: 0,
        data: &[0xf0, 0x22, 0xf7],
    })];
    call(&mut processor, BLOCK as u32, &own);
    assert_eq!(processor.engine.dsp.as_static().0, [(0, 0x11), (9, 0x22)]);
}

#[test]
fn sysex_a_call_without_audio_cannot_keep_is_counted() {
    // No note input: nowhere for SysEx to wait.
    let mut processor = NovaProcessor::<KeepsSysEx>::new(
        shared_for(&crate::offline::tests::INFO),
        48_000.0,
        BLOCK as u32,
        None,
    );
    // The first report is immediate, so look before the block ends: hold reports back.
    processor.drops.pending.refused = 1;
    assert!(processor.drops.take_due(0).is_some());
    call(&mut processor, 0, &[sysex(&[0xf0, 0x11, 0xf7])]);
    assert_eq!(processor.drops.pending.sysex, 1);
}

#[test]
fn midi_ci_in_a_call_without_audio_reaches_the_responder() {
    use crate::midi_ci::tests::{CONFIG, HOOKS};
    use nova_midi::ci::Message;

    let shared = shared_for(&WITH_MIDI);
    let ci = shared.midi.ci.get_or_init(|| {
        crate::midi_ci::CiShared::new(CONFIG, nova_midi::state::Protocol::Midi1, HOOKS)
    });
    let inquiry = crate::midi_ci::tests::sysex(ci.muid(), &Message::ProfileInquiry);
    let mut processor =
        NovaProcessor::<KeepsSysEx>::new(shared.clone(), 48_000.0, BLOCK as u32, None);
    call(&mut processor, 0, &[sysex(&inquiry)]);

    let mut received = Vec::with_capacity(inquiry.len());
    assert_eq!(ci.incoming.pop_into(&mut received), Some(inquiry.len()));
    assert_eq!(received, inquiry);
    // Addressed to the plugin: the runtime's alone, so the DSP never sees it.
    call(&mut processor, BLOCK as u32, &[]);
    assert!(processor.engine.dsp.as_static().0.is_empty());
}

/// Fills its output with NaN in every block.
struct Unstable;
impl crate::Dsp for Unstable {
    type Sample = f32;

    fn new(_: &crate::DspContext, _: &[f32]) -> Self {
        Self
    }
    fn process(&mut self, block: &mut crate::Block<'_>) {
        if let Some(channel) = block.channel_mut(0) {
            channel.fill(f32::NAN);
        }
    }
}

#[test]
fn a_dsp_that_fails_in_every_block_is_reported_once_a_second_not_once_a_block() {
    let mut processor = NovaProcessor::<Unstable>::new(
        shared_for(&crate::offline::tests::INFO),
        48_000.0,
        BLOCK as u32,
        None,
    );
    // A report empties the counts, so a block that ends with none pending reported.
    let mut reports = 0;
    let blocks = 48_000 * 3 / 2 / BLOCK;
    for _ in 0..blocks {
        call(&mut processor, BLOCK as u32, &[]);
        reports += u32::from(processor.drops.pending == Drops::default());
    }
    // The first block's own report, then one for the second that followed.
    assert_eq!(reports, 2);
    assert!(processor.drops.pending.non_finite_blocks > 0);
}

/// Sets its meter more often than a block's output list holds.
struct ChattyMeter;
impl ChattyMeter {
    const EXTRA: u32 = 5;
}
impl crate::Dsp for ChattyMeter {
    type Sample = f32;

    fn new(_: &crate::DspContext, _: &[f32]) -> Self {
        Self
    }
    fn process(&mut self, block: &mut crate::Block<'_>) {
        let mut refused = 0;
        while refused < Self::EXTRA {
            refused += u32::from(!block.set_output(0, 0.5));
        }
    }
}

#[test]
fn a_parameter_output_the_block_has_no_room_for_is_counted() {
    static METER: [nova_params::ParamSpec; 1] = [nova_params::ParamSpec {
        readonly: true,
        ..nova_params::ParamSpec::new("meter", nova_params::ParamKind::Float, 0.0, 1.0, 0.0)
    }];
    static INFO: crate::PluginInfo = crate::PluginInfo {
        params: &METER,
        ..crate::offline::tests::INFO
    };
    let mut processor =
        NovaProcessor::<ChattyMeter>::new(shared_for(&INFO), 48_000.0, BLOCK as u32, None);
    // Hold the first report back to read the count it would have taken.
    processor.drops.pending.refused = 1;
    assert!(processor.drops.take_due(0).is_some());
    call(&mut processor, BLOCK as u32, &[]);
    assert_eq!(processor.drops.pending.output, ChattyMeter::EXTRA);
}

#[test]
fn the_offline_runner_counts_the_blocks_it_silenced() {
    use crate::offline::OfflineRunner;

    let mut runner =
        OfflineRunner::<Unstable>::new(&crate::offline::tests::INFO, 48_000.0, BLOCK, 2);
    let mut audio = vec![vec![0.5_f32; BLOCK]; 2];
    assert_eq!(runner.silenced_blocks(), 0);
    runner.process_block(&mut audio, &[]);
    runner.process_block(&mut audio, &[]);
    // Silent and finite, which is why a test of the audio alone can't tell.
    assert!(audio.iter().flatten().all(|sample| *sample == 0.0));
    assert_eq!(runner.silenced_blocks(), 2);
}
