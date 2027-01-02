use super::*;
use nova_audio_device::{AudioApi, BlockTime};
use nova_plugin_api::{AudioPortChannels, ParamFlushContext, PluginResult, ProcessStatus};
use nova_sync::spsc;
use std::sync::Mutex;

mod transport;

/// Doubles its input, records the MIDI it gets as (frame, status, key) and each SysEx,
/// and sends a note at frame 3 of every block.
struct Doubler {
    midi: Arc<Mutex<Vec<(u32, u8, u8)>>>,
    sysex: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl ActiveProcessor for Doubler {
    fn into_any(self: Box<Self>) -> Box<dyn std::any::Any + Send> {
        self
    }

    fn process(&mut self, mut context: ProcessContext<'_>) -> PluginResult<ProcessStatus> {
        for event in context.events.input.iter() {
            match event {
                InputEvent::Midi(midi) => {
                    self.midi
                        .lock()
                        .unwrap()
                        .push((midi.time, midi.data[0], midi.data[1]));
                }
                InputEvent::MidiSysex(sysex) => {
                    assert_eq!(sysex.data.first(), Some(&0xF0));
                    assert_eq!(sysex.data.last(), Some(&0xF7));
                    self.sysex.lock().unwrap().push(sysex.data.to_vec());
                }
                _ => {}
            }
        }
        for mut pair in context.audio.port_pairs() {
            if let Ok(AudioPortChannels::F32(mut channels)) = pair.channels() {
                for mut channel in channels.iter_mut() {
                    channel.map_samples(|sample| sample * 2.0);
                }
            }
        }
        context.events.output.try_push(OutputEvent::Midi(MidiEvent {
            time: 3,
            port_index: 0,
            data: [0x90, 64, 100],
        }));
        Ok(ProcessStatus::Continue)
    }

    fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
        Ok(())
    }
}

struct Rig {
    engine: Engine,
    shared: Arc<EngineShared>,
    midi_in: Producer<QueuedMidi>,
    midi_out: Consumer<QueuedMidi>,
    received: Arc<Mutex<Vec<(u32, u8, u8)>>>,
    received_sysex: Arc<Mutex<Vec<Vec<u8>>>>,
    sysex_in: Producer<u8>,
    midi_out_open: Arc<AtomicBool>,
    _sysex_out: Consumer<u8>,
}

const STREAM: StreamInfo = StreamInfo {
    api: AudioApi::Null,
    input_device: None,
    output_device: None,
    sample_rate: 48_000,
    period: 0,
    input_channels: 2,
    output_channels: 2,
    input_latency: 0,
    output_latency: 0,
    share_mode: None,
    joined_devices: false,
    unsynced_devices: false,
};

fn rig(inputs: Vec<u32>, outputs: Vec<u32>, period: u32) -> Rig {
    let shared = Arc::new(EngineShared::new(false));
    let (midi_in, input) = spsc::channel(64);
    let (input_sysex_producer, input_sysex) = spsc::channel(2 * MAX_SYSEX_BYTES);
    let (output, midi_out) = spsc::channel(64);
    let (output_sysex, output_sysex_consumer) = spsc::channel(64);
    let midi_out_open = Arc::new(AtomicBool::new(true));
    let mut engine = Engine::new(
        shared.clone(),
        Arc::new(TransportControl::new(120.0, (4, 4), true)),
        PortLayout::new(inputs, outputs, &crate::routing::Routing::default()),
        EngineMidi {
            input,
            input_sysex,
            input_held: None,
            output,
            output_sysex,
            output_open: midi_out_open.clone(),
        },
    );
    engine.prepare(&StreamInfo { period, ..STREAM });
    let received = Arc::new(Mutex::new(Vec::new()));
    let received_sysex = Arc::new(Mutex::new(Vec::new()));
    shared.processor.swap(Some(Box::new(Box::new(Doubler {
        midi: received.clone(),
        sysex: received_sysex.clone(),
    }))));
    Rig {
        engine,
        shared,
        midi_in,
        midi_out,
        received,
        received_sysex,
        sysex_in: input_sysex_producer,
        midi_out_open,
        _sysex_out: output_sysex_consumer,
    }
}

impl Rig {
    /// Closes the stream and opens the next: a new engine on the same queues, with the
    /// processor handed over.
    fn restart(&mut self, period: u32) {
        let mut closed = std::mem::replace(&mut self.engine, idle_engine(&self.shared));
        let processor = closed.take_processor().unwrap();
        let layout = closed.layout.clone();
        let transport = closed.transport.clone();
        self.engine = Engine::new(self.shared.clone(), transport, layout, closed.into_midi());
        self.engine.prepare(&StreamInfo { period, ..STREAM });
        self.shared.processor.swap(Some(Box::new(processor)));
    }

    /// Queues a SysEx of `len` bytes, each payload byte `fill`, that arrived at `time_ns`.
    fn queue_sysex(&mut self, len: usize, fill: u8, time_ns: u64) {
        for byte in sysex_message(len, fill) {
            self.sysex_in.push(byte).unwrap();
        }
        self.midi_in
            .push(QueuedMidi {
                time_ns,
                port: 0,
                payload: MidiPayload::Sysex { len: len as u32 },
            })
            .unwrap();
    }

    fn received_sysex_lengths(&self) -> Vec<usize> {
        let received = self.received_sysex.lock().unwrap();
        received.iter().map(Vec::len).collect()
    }
}

/// An engine on queues nothing else holds, to stand in while a rig's engine is rebuilt.
fn idle_engine(shared: &Arc<EngineShared>) -> Engine {
    Engine::new(
        shared.clone(),
        Arc::new(TransportControl::new(120.0, (4, 4), true)),
        PortLayout::default(),
        EngineMidi {
            input: spsc::channel(1).1,
            input_sysex: spsc::channel(1).1,
            input_held: None,
            output: spsc::channel(1).0,
            output_sysex: spsc::channel(1).0,
            output_open: Arc::new(AtomicBool::new(false)),
        },
    )
}

fn sysex_message(len: usize, fill: u8) -> Vec<u8> {
    [&[0xF0][..], &vec![fill; len - 2], &[0xF7]].concat()
}

/// A device block run at `now_ns`, which is also the device's time for it.
fn run(
    engine: &mut Engine,
    input: &[Vec<f32>],
    output_channels: usize,
    frames: usize,
    now_ns: u64,
) -> Vec<Vec<f32>> {
    run_at(engine, input, output_channels, frames, now_ns, now_ns)
}

/// A device block the device times at `device_ns`, run at `now_ns`.
fn run_at(
    engine: &mut Engine,
    input: &[Vec<f32>],
    output_channels: usize,
    frames: usize,
    device_ns: u64,
    now_ns: u64,
) -> Vec<Vec<f32>> {
    let mut output = vec![vec![0.0; frames]; output_channels];
    engine.process_at(
        DuplexBlock {
            frames,
            input,
            output: &mut output,
            time: BlockTime {
                host_time_ns: device_ns,
                sample_position: 0,
            },
        },
        now_ns,
    );
    output
}

#[test]
fn audio_goes_through_the_plugin_and_mute_silences_its_input() {
    let mut rig = rig(vec![2], vec![2], 64);
    let input = vec![vec![0.25; 64], vec![-0.5; 64]];
    let output = run(&mut rig.engine, &input, 2, 64, 1_000_000);
    assert_eq!(output, vec![vec![0.5; 64], vec![-1.0; 64]]);
    assert_eq!(rig.shared.blocks.load(Ordering::Relaxed), 1);

    rig.shared.mute_input.store(true, Ordering::Relaxed);
    let output = run(&mut rig.engine, &input, 2, 64, 2_000_000);
    assert_eq!(output, vec![vec![0.0; 64], vec![0.0; 64]]);
}

#[test]
fn long_device_blocks_are_split_and_mono_fills_both_sides() {
    // A mono input and a mono plugin on a stereo device; a block 3 periods long.
    let mut rig = rig(vec![1], vec![1], 32);
    let input = vec![vec![0.5; 192]];
    let output = run(&mut rig.engine, &input, 2, 192, 0);
    assert_eq!(output, vec![vec![1.0; 192], vec![1.0; 192]]);
    assert_eq!(rig.shared.blocks.load(Ordering::Relaxed), 3);
    assert_eq!(rig.shared.last_frames.load(Ordering::Relaxed), 64);
}

#[test]
fn a_mono_device_input_feeds_the_main_port_only() {
    // A mono main input and a stereo sidechain: the device's one channel is the main
    // input's, and the sidechain hears silence.
    let mut mono_main = rig(vec![1, 2], vec![1, 2], 64);
    let output = run(&mut mono_main.engine, &[vec![0.5; 64]], 3, 64, 0);
    assert_eq!(output, vec![vec![1.0; 64], vec![0.0; 64], vec![0.0; 64]]);

    // A stereo main input gets it on both sides.
    let mut stereo_main = rig(vec![2, 2], vec![2, 2], 64);
    let output = run(&mut stereo_main.engine, &[vec![0.5; 64]], 4, 64, 0);
    assert_eq!(
        output,
        vec![vec![1.0; 64], vec![1.0; 64], vec![0.0; 64], vec![0.0; 64]]
    );
}

#[test]
fn midi_lands_at_its_place_one_block_later_and_the_plugins_midi_comes_out() {
    let mut rig = rig(vec![2], vec![2], 480);
    // A 480-frame block at 48 kHz is 10 ms. Messages from the last 10 ms keep their
    // spacing in this block; a later one waits for the block its time falls in.
    let start = 100_000_000;
    rig.midi_in
        .push(QueuedMidi::short(start - 10_000_000, 0, [0x90, 60, 1]))
        .unwrap();
    rig.midi_in
        .push(QueuedMidi::short(start - 5_000_000, 0, [0x90, 61, 1]))
        .unwrap();
    rig.midi_in
        .push(QueuedMidi::short(start + 15_000_000, 0, [0x90, 62, 1]))
        .unwrap();
    run(&mut rig.engine, &[], 2, 480, start);
    let first_block = vec![(0, 0x90, 60), (240, 0x90, 61)];
    assert_eq!(*rig.received.lock().unwrap(), first_block);
    run(&mut rig.engine, &[], 2, 480, start + 10_000_000);
    assert_eq!(*rig.received.lock().unwrap(), first_block);
    run(&mut rig.engine, &[], 2, 480, start + 20_000_000);
    assert_eq!(rig.received.lock().unwrap().last(), Some(&(240, 0x90, 62)));

    let sent = rig.midi_out.pop().unwrap();
    assert_eq!(
        sent.payload,
        MidiPayload::Short {
            bytes: [0x90, 64, 100],
            len: 3
        }
    );
    // Frame 3 of the first block, one period (10 ms) on.
    assert_eq!(sent.time_ns, start + 10_000_000 + 62_500);
}

#[test]
fn midi_is_placed_by_when_the_callback_runs_whatever_time_the_device_gives_the_block() {
    // 10 ms blocks. A device with input times a block at its capture, a period or more
    // before the callback runs; an output-only device times it when it will play, after.
    const PERIOD_NS: u64 = 10_000_000;
    let now = 100_000_000;
    for device_ns in [now - PERIOD_NS, now, now + PERIOD_NS] {
        let mut rig = rig(vec![2], vec![2], 480);
        rig.midi_in
            .push(QueuedMidi::short(now - 7_500_000, 0, [0x90, 60, 1]))
            .unwrap();
        rig.midi_in
            .push(QueuedMidi::short(now - 2_500_000, 0, [0x90, 61, 1]))
            .unwrap();
        run_at(&mut rig.engine, &[], 2, 480, device_ns, now);
        assert_eq!(
            *rig.received.lock().unwrap(),
            vec![(120, 0x90, 60), (360, 0x90, 61)],
            "device time {device_ns}"
        );
        // The plugin's own note, at frame 3, is due a period after the device's time.
        assert_eq!(
            rig.midi_out.pop().unwrap().time_ns,
            device_ns + PERIOD_NS + 62_500
        );
    }
}

#[test]
fn a_long_device_block_spreads_midi_over_its_parts() {
    // 30 ms of device block in 20 ms and 10 ms parts (the plugin's largest block is two
    // periods): a message from 25 ms ago is in the first, one from 5 ms ago in the second.
    let mut rig = rig(vec![2], vec![2], 480);
    let now = 100_000_000;
    rig.midi_in
        .push(QueuedMidi::short(now - 25_000_000, 0, [0x90, 60, 1]))
        .unwrap();
    rig.midi_in
        .push(QueuedMidi::short(now - 5_000_000, 0, [0x90, 61, 1]))
        .unwrap();
    run(&mut rig.engine, &[], 2, 1440, now);
    assert_eq!(rig.shared.blocks.load(Ordering::Relaxed), 2);
    assert_eq!(
        *rig.received.lock().unwrap(),
        vec![(240, 0x90, 60), (240, 0x90, 61)]
    );
}

#[test]
fn a_sysex_the_block_has_no_room_for_is_dropped_whole() {
    let mut rig = rig(vec![2], vec![2], 480);
    // The longest SysEx fills the block's buffer; a second in the same block has no
    // room, and must not arrive as its first few bytes.
    rig.queue_sysex(MAX_SYSEX_BYTES, 1, 1);
    rig.queue_sysex(100, 1, 2);
    rig.midi_in
        .push(QueuedMidi::short(3, 0, [0x90, 60, 1]))
        .unwrap();
    run(&mut rig.engine, &[], 2, 480, 10_000_000);
    assert_eq!(rig.received_sysex_lengths(), vec![MAX_SYSEX_BYTES]);
    assert_eq!(rig.shared.midi_dropped.load(Ordering::Relaxed), 1);
    // The stream is still in step: the note after it arrived, and the next SysEx does.
    assert_eq!(rig.received.lock().unwrap().len(), 1);
    rig.queue_sysex(100, 1, 20_000_000);
    run(&mut rig.engine, &[], 2, 480, 30_000_000);
    assert_eq!(rig.received_sysex_lengths(), vec![MAX_SYSEX_BYTES, 100]);
}

#[test]
fn the_plugins_midi_that_finds_no_room_is_counted() {
    let mut rig = rig(vec![2], vec![2], 64);
    // The plugin sends a note a block, and nothing takes them off the queue.
    const BLOCKS: u64 = 100;
    for block in 0..BLOCKS {
        run(&mut rig.engine, &[], 2, 64, block * 1_000_000);
    }
    let mut sent = 0;
    while rig.midi_out.pop().is_some() {
        sent += 1;
    }
    assert!(sent < BLOCKS, "the queue was meant to fill");
    assert_eq!(rig.shared.faults().midi_out_dropped, BLOCKS - sent);
}

#[test]
fn the_plugins_midi_goes_nowhere_and_is_not_a_fault_while_no_output_port_is_open() {
    let mut rig = rig(vec![2], vec![2], 64);
    rig.midi_out_open.store(false, Ordering::Relaxed);
    // More blocks, a note each, than the queue holds.
    for block in 0..100 {
        run(&mut rig.engine, &[], 2, 64, block * 1_000_000);
    }
    assert_eq!(rig.midi_out.pop(), None);
    assert_eq!(rig.shared.faults(), EngineFaults::default());

    // A port opens: only what the plugin sends from then on is queued.
    rig.midi_out_open.store(true, Ordering::Relaxed);
    run(&mut rig.engine, &[], 2, 64, 500_000_000);
    let period_ns = frames_to_ns(64, 48_000.0);
    assert_eq!(
        rig.midi_out.pop().map(|sent| sent.time_ns),
        Some(500_000_000 + period_ns + 62_500)
    );
    assert_eq!(rig.midi_out.pop(), None);
}

#[test]
fn a_block_the_plugin_fails_is_silent_and_counted() {
    struct Failing;
    impl ActiveProcessor for Failing {
        fn into_any(self: Box<Self>) -> Box<dyn std::any::Any + Send> {
            self
        }
        fn process(&mut self, mut context: ProcessContext<'_>) -> PluginResult<ProcessStatus> {
            // Half a block written before the failure must not reach the device.
            for mut pair in context.audio.port_pairs() {
                if let Ok(AudioPortChannels::F32(mut channels)) = pair.channels() {
                    for mut channel in channels.iter_mut() {
                        channel.map_samples(|_| 1.0);
                    }
                }
            }
            Err(nova_plugin_api::PluginError::InvalidState)
        }
        fn flush_params(&mut self, _context: ParamFlushContext<'_>) -> PluginResult<()> {
            Ok(())
        }
    }
    let mut rig = rig(vec![2], vec![2], 64);
    rig.engine.take_processor().unwrap();
    rig.shared.processor.swap(Some(Box::new(Box::new(Failing))));
    let input = vec![vec![0.25; 64], vec![0.25; 64]];
    let output = run(&mut rig.engine, &input, 2, 64, 0);
    assert_eq!(output, vec![vec![0.0; 64], vec![0.0; 64]]);
    assert_eq!(
        rig.shared.faults(),
        EngineFaults {
            process_errors: 1,
            ..EngineFaults::default()
        }
    );
}

#[test]
fn without_a_processor_the_engine_plays_silence() {
    let mut rig = rig(vec![2], vec![2], 64);
    rig.engine.take_processor().unwrap();
    let output = run(&mut rig.engine, &[vec![1.0; 64], vec![1.0; 64]], 2, 64, 0);
    assert_eq!(output, vec![vec![0.0; 64], vec![0.0; 64]]);
    assert_eq!(rig.shared.blocks.load(Ordering::Relaxed), 0);
}

#[test]
fn a_sysex_waiting_when_the_stream_restarts_leaves_the_next_one_intact() {
    const PERIOD_NS: u64 = 10_000_000;
    let mut rig = rig(vec![2], vec![2], 480);
    // A SysEx that arrives as the stream's last block runs belongs to a later block: the
    // engine has taken its message off the queue, and its bytes are still queued.
    rig.queue_sysex(6, 0x11, 100 * PERIOD_NS);
    run(&mut rig.engine, &[], 2, 480, 100 * PERIOD_NS);
    assert_eq!(*rig.received_sysex.lock().unwrap(), Vec::<Vec<u8>>::new());

    rig.restart(480);
    let now = 200 * PERIOD_NS;
    rig.queue_sysex(8, 0x22, now - PERIOD_NS / 2);
    run(&mut rig.engine, &[], 2, 480, now);
    assert_eq!(
        *rig.received_sysex.lock().unwrap(),
        vec![sysex_message(8, 0x22)]
    );
    assert_eq!(rig.shared.midi_dropped.load(Ordering::Relaxed), 0);
}

#[test]
fn midi_from_before_the_stream_started_is_not_played() {
    const PERIOD_NS: u64 = 10_000_000;
    let mut rig = rig(vec![2], vec![2], 480);
    // The ports queue whether or not a stream runs: these arrived a second before this
    // stream's first block, and would otherwise all sound at its first frame.
    let now = 200 * PERIOD_NS;
    for key in 0..32 {
        rig.midi_in
            .push(QueuedMidi::short(now - 100 * PERIOD_NS, 0, [0x90, key, 1]))
            .unwrap();
    }
    rig.queue_sysex(6, 0x11, now - 100 * PERIOD_NS);
    rig.midi_in
        .push(QueuedMidi::short(now - PERIOD_NS / 2, 0, [0x90, 72, 1]))
        .unwrap();
    rig.queue_sysex(8, 0x22, now - PERIOD_NS / 4);
    run(&mut rig.engine, &[], 2, 480, now);
    assert_eq!(*rig.received.lock().unwrap(), vec![(240, 0x90, 72)]);
    assert_eq!(
        *rig.received_sysex.lock().unwrap(),
        vec![sysex_message(8, 0x22)]
    );
    assert_eq!(rig.shared.midi_dropped.load(Ordering::Relaxed), 0);
}

#[test]
fn midi_that_arrives_while_the_plugin_is_not_active_is_not_played_later() {
    const PERIOD_NS: u64 = 10_000_000;
    let mut rig = rig(vec![2], vec![2], 480);
    let processor = rig.engine.take_processor().unwrap();
    let start = 100 * PERIOD_NS;
    // Three blocks with no processor, a note and a SysEx in each.
    for block in 0..3u64 {
        let now = start + block * PERIOD_NS;
        rig.midi_in
            .push(QueuedMidi::short(now - PERIOD_NS / 2, 0, [0x90, 60, 1]))
            .unwrap();
        rig.queue_sysex(6, 0x11, now - PERIOD_NS / 2);
        run(&mut rig.engine, &[], 2, 480, now);
    }
    rig.shared.processor.swap(Some(Box::new(processor)));
    let now = start + 3 * PERIOD_NS;
    rig.midi_in
        .push(QueuedMidi::short(now - PERIOD_NS / 2, 0, [0x90, 72, 1]))
        .unwrap();
    rig.queue_sysex(8, 0x22, now - PERIOD_NS / 4);
    run(&mut rig.engine, &[], 2, 480, now);
    assert_eq!(*rig.received.lock().unwrap(), vec![(240, 0x90, 72)]);
    assert_eq!(
        *rig.received_sysex.lock().unwrap(),
        vec![sysex_message(8, 0x22)]
    );
}
