use std::sync::Mutex;
use std::time::{Duration, Instant};

use nova_graph::{Event, EventBuffer, EventKind, Node, NoteTarget, ProcessContext};

use super::DspNode;
use crate::offline::tests::{INFO, INSTRUMENT_INFO};
use crate::{Block, Data, Dsp, DspContext, EventKind as PluginEventKind, Message};

const BLOCK: usize = 64;

/// One block through `node`: stereo input at `input`, `events` in, and what came out.
fn run<D: Dsp>(
    node: &mut DspNode<D>,
    frames: usize,
    input: f32,
    events: &[Event],
    transport: Option<&nova_graph::Transport>,
) -> (Vec<Vec<f32>>, EventBuffer) {
    let inputs = vec![vec![input; frames]; node.layout().audio_inputs as usize];
    let mut outputs = vec![vec![f32::NAN; frames]; node.layout().audio_outputs as usize];
    let mut events_in = EventBuffer::default();
    for event in events {
        events_in.push(*event);
    }
    let mut events_out = EventBuffer::default();
    node.process(&mut ProcessContext::new(
        frames,
        &inputs,
        &mut outputs,
        &events_in,
        &mut events_out,
        transport,
    ));
    (outputs, events_out)
}

fn midi(time: u32, data: [u8; 3]) -> Event {
    Event {
        time,
        kind: EventKind::Midi { port: 0, data },
    }
}

/// Keeps every event it is given and echoes each back out; writes whether the block had
/// a transport into its first sample.
struct Echo {
    seen: Vec<PluginEventKind>,
}
impl Dsp for Echo {
    type Sample = f32;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Self {
            seen: Vec::with_capacity(64),
        }
    }
    fn process(&mut self, block: &mut Block<'_>) {
        for index in 0..block.events().len() {
            let event = block.events()[index];
            self.seen.push(event.kind);
            block.send_note(event);
        }
        let playing = block.transport().is_some_and(|transport| transport.playing);
        block.for_each_channel(|_, samples| samples.fill(f32::from(u8::from(playing))));
    }
}

#[test]
fn midi_reaches_the_dsp_as_it_does_in_a_plugin_and_what_the_dsp_sends_goes_out() {
    let mut node = DspNode::<Echo>::new(&INSTRUMENT_INFO, 2);
    node.prepare(48_000.0, BLOCK);
    let (_, sent) = run(
        &mut node,
        BLOCK,
        0.0,
        &[
            // All Notes Off, a controller, a full bend up, and a note-on whose velocity
            // isn't a number (dropped: it would become the voice's gain).
            midi(0, [0xb0, 123, 0]),
            midi(1, [0xb0, 7, 127]),
            midi(2, [0xe0, 0x7f, 0x7f]),
            Event {
                time: 3,
                kind: EventKind::NoteOn {
                    note: NoteTarget::key(60),
                    velocity: f64::NAN,
                },
            },
        ],
        None,
    );
    let seen = &node.running.as_ref().unwrap().engine.dsp.as_static().seen;
    assert_eq!(
        *seen,
        [
            PluginEventKind::AllNotesOff { channel: Some(0) },
            PluginEventKind::Control {
                channel: 0,
                controller: 7,
                value: 1.0
            },
            PluginEventKind::PitchBend {
                channel: 0,
                value: 8191.0 / 8192.0
            },
        ]
    );
    let sent: Vec<_> = sent.iter().map(|event| (event.time, event.kind)).collect();
    let out = |data| EventKind::Midi { port: 0, data };
    assert_eq!(
        sent,
        [
            (0, out([0xb0, 123, 0])),
            (1, out([0xb0, 7, 127])),
            (2, out([0xe0, 0x7f, 0x7f])),
        ]
    );
}

#[test]
fn a_block_without_a_transport_does_not_see_the_last_one() {
    let mut node = DspNode::<Echo>::new(&INSTRUMENT_INFO, 2);
    node.prepare(48_000.0, BLOCK);
    let playing = nova_graph::Transport {
        playing: true,
        ..Default::default()
    };
    assert_eq!(run(&mut node, BLOCK, 0.0, &[], Some(&playing)).0[0][0], 1.0);
    assert_eq!(run(&mut node, BLOCK, 0.0, &[], None).0[0][0], 0.0);
}

/// Multiplies by the gain parameter.
struct Gain;
impl Dsp for Gain {
    type Sample = f32;
    const MIN_SEGMENT: u32 = 1;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Self
    }
    fn process(&mut self, block: &mut Block<'_>) {
        let gain = block.param(0);
        block.for_each_channel(|_, samples| samples.iter_mut().for_each(|x| *x *= gain));
    }
}

fn gain_at(time: u32, value: f64) -> Event {
    Event {
        time,
        kind: EventKind::ParamValue {
            param_id: 0,
            note: NoteTarget::ALL,
            value,
        },
    }
}

#[test]
fn a_parameter_event_applies_at_its_sample_clamped_to_the_range() {
    let mut node = DspNode::<Gain>::new(&INFO, 2);
    node.prepare(48_000.0, BLOCK);
    // The range is 0..=2, the default 1.
    let (audio, _) = run(&mut node, BLOCK, 0.5, &[gain_at(16, 9.0)], None);
    assert_eq!(audio[0][15], 0.5);
    assert_eq!(audio[0][16], 1.0);
    assert_eq!(audio[1], audio[0]);
    // An unknown parameter is ignored.
    let unknown = Event {
        time: 0,
        kind: EventKind::ParamValue {
            param_id: 99,
            note: NoteTarget::ALL,
            value: 0.0,
        },
    };
    assert_eq!(
        run(&mut node, BLOCK, 0.5, &[unknown], None).0[0],
        [1.0; BLOCK]
    );
}

#[test]
fn a_block_longer_than_prepared_for_is_processed_whole_with_events_at_their_samples() {
    let mut node = DspNode::<Gain>::new(&INFO, 2);
    node.prepare(48_000.0, BLOCK);
    let frames = BLOCK * 2 + 10;
    let (audio, _) = run(
        &mut node,
        frames,
        0.5,
        &[gain_at(BLOCK as u32 + 5, 2.0), gain_at(u32::MAX, 0.0)],
        None,
    );
    let change = BLOCK + 5;
    assert_eq!(audio[0][..change], vec![0.5; change]);
    assert_eq!(audio[0][change..frames - 1], vec![1.0; frames - 1 - change]);
    // An event timed past the block lands on its last sample.
    assert_eq!(audio[0][frames - 1], 0.0);
}

/// Writes a value only `f64` can hold.
struct Huge;
impl Dsp for Huge {
    type Sample = f64;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Self
    }
    fn process(&mut self, block: &mut Block<'_, f64>) {
        block.for_each_channel(|_, samples| samples.fill(1e39));
    }
}

#[test]
fn a_value_too_large_for_f32_comes_out_silent_not_infinite() {
    let mut node = DspNode::<Huge>::new(&INFO, 2);
    node.prepare(48_000.0, BLOCK);
    let (audio, _) = run(&mut node, BLOCK, 0.5, &[], None);
    assert_eq!(audio, [[0.0; BLOCK], [0.0; BLOCK]]);
    assert_eq!(node.running.as_ref().unwrap().engine.non_finite_blocks, 1);
}

static TASK_THREADS: Mutex<Vec<std::thread::ThreadId>> = Mutex::new(Vec::new());

/// Asks for one task and outputs its result once it has it.
struct Tasker {
    asked: bool,
    result: Option<Data>,
}
impl Dsp for Tasker {
    type Sample = f32;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Self {
            asked: false,
            result: None,
        }
    }
    fn process(&mut self, block: &mut Block<'_>) {
        if !self.asked {
            self.asked = block.spawn_task(Message::new(7, &[0.25]));
        }
        let value = self.result.as_ref().and_then(Data::get::<f32>).copied();
        block.for_each_channel(|_, samples| samples.fill(value.unwrap_or(0.0)));
    }
    fn run_task(task: Message, sample_rate: f64) -> Option<Data> {
        TASK_THREADS
            .lock()
            .unwrap()
            .push(std::thread::current().id());
        Some(Data::new(
            task.values[0] * 2.0 + (sample_rate as f32 - 48_000.0),
        ))
    }
    fn receive_data(&mut self, data: Data) -> Option<Data> {
        self.result.replace(data)
    }
}

#[test]
fn tasks_run_on_the_nodes_worker_and_their_results_reach_the_dsp() {
    let mut node = DspNode::<Tasker>::new(&INFO, 2);
    node.prepare(48_000.0, BLOCK);
    let deadline = Instant::now() + Duration::from_secs(10);
    let result = loop {
        let value = run(&mut node, BLOCK, 0.0, &[], None).0[0][0];
        if value != 0.0 {
            break value;
        }
        assert!(Instant::now() < deadline, "the task's result never arrived");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(result, 0.5);
    // Once, and not on the thread that processes.
    let threads = TASK_THREADS.lock().unwrap().clone();
    assert_eq!(threads.len(), 1);
    assert_ne!(threads[0], std::thread::current().id());
}

/// Queues two tasks; running the first panics.
struct Fragile {
    queued: u32,
    result: Option<Data>,
}
impl Dsp for Fragile {
    type Sample = f32;

    fn new(_: &DspContext, _: &[f32]) -> Self {
        Self {
            queued: 0,
            result: None,
        }
    }
    fn process(&mut self, block: &mut Block<'_>) {
        if self.queued < 2 && block.spawn_task(Message::new(self.queued, &[])) {
            self.queued += 1;
        }
        let value = self.result.as_ref().and_then(Data::get::<f32>).copied();
        block.for_each_channel(|_, samples| samples.fill(value.unwrap_or(0.0)));
    }
    fn run_task(task: Message, _: f64) -> Option<Data> {
        assert!(task.tag != 0, "the first task panics");
        Some(Data::new(0.75_f32))
    }
    fn receive_data(&mut self, data: Data) -> Option<Data> {
        self.result.replace(data)
    }
}

#[test]
fn a_task_that_panics_does_not_stop_the_tasks_after_it() {
    let mut node = DspNode::<Fragile>::new(&INFO, 2);
    node.prepare(48_000.0, BLOCK);
    let deadline = Instant::now() + Duration::from_secs(10);
    let result = loop {
        let value = run(&mut node, BLOCK, 0.0, &[], None).0[0][0];
        if value != 0.0 {
            break value;
        }
        assert!(
            Instant::now() < deadline,
            "the second task's result never arrived"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(result, 0.75);
}
