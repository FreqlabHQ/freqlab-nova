use super::*;
use nova_midi_device::{MidiApi, MidiError, MidiEventSink, MidiInputHandler, MidiResult};

fn port(id: &str, name: &str) -> MidiPortInfo {
    MidiPortInfo {
        api: MidiApi::CoreMidi,
        id: id.into(),
        name: name.into(),
        is_input: true,
    }
}

fn endpoint(id: &str, name: &str) -> Endpoint {
    Endpoint {
        id: id.into(),
        name: name.into(),
    }
}

#[test]
fn saved_ports_are_found_by_id_then_by_name() {
    let available = [port("1", "Keys"), port("2", "Pads")];
    assert_eq!(resolve(&available, &endpoint("2", "Keys")).unwrap().id, "2");
    assert_eq!(resolve(&available, &endpoint("9", "Keys")).unwrap().id, "1");
    assert_eq!(resolve(&available, &endpoint("", "pads")).unwrap().id, "2");
    assert!(resolve(&available, &endpoint("9", "Drums")).is_none());
}

/// A message as an output port was asked to send it: its bytes and the time.
type Sent = (Vec<u8>, Option<u64>);

/// Records what it is sent.
struct Recording(MidiPortInfo, Arc<Mutex<Vec<Sent>>>);

impl MidiOutputPort for Recording {
    fn info(&self) -> &MidiPortInfo {
        &self.0
    }

    fn send(&mut self, message: MidiOutputMessage<'_>, time_ns: Option<u64>) -> MidiResult<()> {
        if let MidiOutputMessage::Midi1(bytes) = message {
            self.1.lock().push((bytes.to_vec(), time_ns));
        }
        Ok(())
    }
}

/// Opens a recording output port on `router`, as `connect` opens a real one.
fn open_recording_output(router: &MidiRouter) -> Arc<Mutex<Vec<Sent>>> {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut output = router.output.state.lock();
    output.ports.push(OpenOutput::new(Box::new(Recording(
        port("9", "Out"),
        sent.clone(),
    ))));
    output.ports_changed();
    router.output.changed.notify_one();
    sent
}

fn wait_for(done: impl Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !done() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    done()
}

#[test]
fn the_plugins_output_is_sent_with_the_time_it_is_due() {
    let (router, mut engine) = MidiRouter::new(None);
    let sent = open_recording_output(&router);
    engine
        .output
        .push(QueuedMidi::short(1_000, 0, [0x90, 60, 100]))
        .unwrap();
    for byte in [0xF0, 1, 2, 0xF7] {
        engine.output_sysex.push(byte).unwrap();
    }
    engine
        .output
        .push(QueuedMidi {
            time_ns: 2_000,
            port: 0,
            payload: MidiPayload::Sysex { len: 4 },
        })
        .unwrap();
    assert!(wait_for(|| sent.lock().len() == 2));
    assert_eq!(
        *sent.lock(),
        vec![
            (vec![0x90, 60, 100], Some(1_000)),
            (vec![0xF0, 1, 2, 0xF7], Some(2_000)),
        ]
    );
}

#[test]
fn the_engine_is_told_whether_an_output_port_is_open_and_stale_output_is_not_sent() {
    let (mut router, mut engine) = MidiRouter::new(None);
    assert!(!engine.output_open.load(Ordering::Relaxed));
    // What the engine queued as the last port closed: a note-on whose note-off never came.
    engine
        .output
        .push(QueuedMidi::short(1_000, 0, [0x90, 60, 100]))
        .unwrap();
    for byte in [0xF0, 1, 0xF7] {
        engine.output_sysex.push(byte).unwrap();
    }
    engine
        .output
        .push(QueuedMidi {
            time_ns: 1_500,
            port: 0,
            payload: MidiPayload::Sysex { len: 3 },
        })
        .unwrap();

    let sent = open_recording_output(&router);
    assert!(engine.output_open.load(Ordering::Relaxed));
    for byte in [0xF0, 2, 0xF7] {
        engine.output_sysex.push(byte).unwrap();
    }
    engine
        .output
        .push(QueuedMidi {
            time_ns: 2_000,
            port: 0,
            payload: MidiPayload::Sysex { len: 3 },
        })
        .unwrap();
    assert!(wait_for(|| !sent.lock().is_empty()));
    assert_eq!(*sent.lock(), vec![(vec![0xF0, 2, 0xF7], Some(2_000))]);

    // No port is wanted any more: the open one closes, and the engine stops queueing.
    router.set_wanted(Vec::new(), Vec::new());
    assert!(router.open_outputs().is_empty());
    assert!(!engine.output_open.load(Ordering::Relaxed));
}

/// The engine reads "a port is open" once per block and queues a SysEx's bytes before its
/// message, so a port can open between the two.
#[test]
fn a_sysex_half_queued_as_a_port_opens_is_sent_whole() {
    let (router, mut engine) = MidiRouter::new(None);
    engine
        .output
        .push(QueuedMidi::short(1_000, 0, [0x90, 60, 100]))
        .unwrap();
    for byte in [0xF0, 1, 2, 0xF7] {
        engine.output_sysex.push(byte).unwrap();
    }
    let sent = open_recording_output(&router);
    engine
        .output
        .push(QueuedMidi {
            time_ns: 2_000,
            port: 0,
            payload: MidiPayload::Sysex { len: 4 },
        })
        .unwrap();
    engine
        .output
        .push(QueuedMidi::short(3_000, 0, [0x80, 60, 0]))
        .unwrap();
    assert!(wait_for(|| sent.lock().len() == 2));
    assert_eq!(
        *sent.lock(),
        vec![
            (vec![0xF0, 1, 2, 0xF7], Some(2_000)),
            (vec![0x80, 60, 0], Some(3_000)),
        ]
    );
}

#[test]
fn replaced_queues_carry_midi_both_ways_for_the_next_engine() {
    let (mut router, lost) = MidiRouter::new(None);
    let sent = open_recording_output(&router);
    // The stream's engine never came back, and its ends of the queues went with it.
    drop(lost);
    let mut engine = router.replace_queues();
    assert!(engine.output_open.load(Ordering::Relaxed));

    router.input_queue.lock().push(MidiInputEvent::Midi1 {
        time_ns: 5,
        bytes: &[0x90, 60, 100],
    });
    assert_eq!(
        engine.input.pop(),
        Some(QueuedMidi::short(5, 0, [0x90, 60, 100]))
    );
    engine
        .output
        .push(QueuedMidi::short(7, 0, [0x80, 60, 0]))
        .unwrap();
    router.output.changed.notify_one();
    assert!(wait_for(|| !sent.lock().is_empty()));
    assert_eq!(*sent.lock(), vec![(vec![0x80, 60, 0], Some(7))]);
}

#[test]
fn input_messages_and_sysex_reach_the_engines_queue() {
    let (router, mut engine) = MidiRouter::new(None);
    let mut queue = router.input_queue.lock();
    queue.push(MidiInputEvent::Midi1 {
        time_ns: 5,
        bytes: &[0x90, 60, 100],
    });
    queue.push(MidiInputEvent::Midi1 {
        time_ns: 6,
        bytes: &[0xF0, 1, 2, 0xF7],
    });
    queue.push(MidiInputEvent::Ump {
        time_ns: 7,
        words: &[0x4090_3C00, 0xFFFF_0000],
    });
    drop(queue);
    assert_eq!(
        engine.input.pop(),
        Some(QueuedMidi::short(5, 0, [0x90, 60, 100]))
    );
    assert_eq!(
        engine.input.pop().unwrap().payload,
        MidiPayload::Sysex { len: 4 }
    );
    let bytes: Vec<u8> = std::iter::from_fn(|| engine.input_sysex.pop()).collect();
    assert_eq!(bytes, vec![0xF0, 1, 2, 0xF7]);
    assert_eq!(
        engine.input.pop().unwrap().payload,
        MidiPayload::Ump([0x4090_3C00, 0xFFFF_0000, 0, 0])
    );
    assert_eq!(router.input_dropped(), 0);
}

#[test]
fn input_that_finds_the_queue_full_is_counted() {
    let (router, mut engine) = MidiRouter::new(None);
    let mut queue = router.input_queue.lock();
    // Nothing takes messages off the queue (the audio thread stopped).
    for time_ns in 0..QUEUE_MESSAGES as u64 + 3 {
        queue.push(MidiInputEvent::Midi1 {
            time_ns,
            bytes: &[0x90, 60, 100],
        });
    }
    // A SysEx with no message slot left is dropped whole: none of its bytes are queued.
    queue.push(MidiInputEvent::Midi1 {
        time_ns: 0,
        bytes: &[0xF0, 1, 0xF7],
    });
    drop(queue);
    assert_eq!(router.input_dropped(), 4);
    assert_eq!(engine.input_sysex.pop(), None);
    assert_eq!(
        std::iter::from_fn(|| engine.input.pop()).count(),
        QUEUE_MESSAGES
    );
}

/// The system's ports as a backend lists them, and whether listing works.
#[derive(Default)]
struct Listing {
    inputs: Vec<MidiPortInfo>,
    outputs: Vec<MidiPortInfo>,
    fails: bool,
    /// Ports opened so far, inputs and outputs.
    opens: u32,
}

struct ListedBackend(Arc<Mutex<Listing>>);

struct OpenInput(MidiPortInfo);

impl MidiInputPort for OpenInput {
    fn info(&self) -> &MidiPortInfo {
        &self.0
    }
}

impl ListedBackend {
    fn list(&self, ports: impl Fn(&Listing) -> Vec<MidiPortInfo>) -> MidiResult<Vec<MidiPortInfo>> {
        let listing = self.0.lock();
        if listing.fails {
            return Err(MidiError::Unavailable("the list can't be read".into()));
        }
        Ok(ports(&listing))
    }
}

impl MidiBackend for ListedBackend {
    fn api(&self) -> MidiApi {
        MidiApi::CoreMidi
    }

    fn inputs(&self) -> MidiResult<Vec<MidiPortInfo>> {
        self.list(|listing| listing.inputs.clone())
    }

    fn outputs(&self) -> MidiResult<Vec<MidiPortInfo>> {
        self.list(|listing| listing.outputs.clone())
    }

    fn open_input(
        &self,
        id: &str,
        _handler: MidiInputHandler,
    ) -> MidiResult<Box<dyn MidiInputPort>> {
        self.0.lock().opens += 1;
        Ok(Box::new(OpenInput(port(id, id))))
    }

    fn open_output(&self, id: &str) -> MidiResult<Box<dyn MidiOutputPort>> {
        self.0.lock().opens += 1;
        Ok(Box::new(Recording(port(id, id), Arc::default())))
    }

    fn watch(&self, _events: MidiEventSink) -> MidiResult<Option<Box<dyn std::any::Any + Send>>> {
        Ok(None)
    }
}

#[test]
fn a_port_list_that_cant_be_read_closes_nothing() {
    let listing = Arc::new(Mutex::new(Listing {
        inputs: vec![port("in", "Keys")],
        outputs: vec![port("out", "Synth")],
        ..Listing::default()
    }));
    let (mut router, engine) = MidiRouter::new(Some(Box::new(ListedBackend(listing.clone()))));
    router.set_wanted(vec![endpoint("in", "Keys")], vec![endpoint("out", "Synth")]);
    let open = |router: &MidiRouter| (router.open_inputs().len(), router.open_outputs().len());
    assert_eq!(open(&router), (1, 1));

    listing.lock().fails = true;
    router.connect();
    assert_eq!(open(&router), (1, 1));
    assert!(engine.output_open.load(Ordering::Relaxed));

    // A list that is read, without the ports, does close them.
    *listing.lock() = Listing::default();
    router.connect();
    assert_eq!(open(&router), (0, 0));
    assert!(!engine.output_open.load(Ordering::Relaxed));
}

#[test]
fn a_port_opened_by_part_of_its_name_stays_open_and_counts_as_chosen() {
    let listing = Arc::new(Mutex::new(Listing {
        inputs: vec![port("in-1", "Keystation 49")],
        outputs: vec![port("out-1", "Synth Module")],
        ..Listing::default()
    }));
    let (mut router, _engine) = MidiRouter::new(Some(Box::new(ListedBackend(listing.clone()))));
    // As `--midi-input keys --midi-output synth` chooses them: no ID, part of a name.
    let chosen = || (vec![endpoint("", "keys")], vec![endpoint("", "synth")]);
    let (inputs, outputs) = chosen();
    router.set_wanted(inputs, outputs);
    let open = |router: &MidiRouter| (router.open_inputs().len(), router.open_outputs().len());
    assert_eq!(open(&router), (1, 1));
    assert_eq!(listing.lock().opens, 2);

    // A settings change that keeps the choices leaves the ports as they are: neither
    // closed, nor closed and opened again.
    let (inputs, outputs) = chosen();
    router.set_wanted(inputs, outputs);
    assert_eq!(open(&router), (1, 1));
    assert_eq!(listing.lock().opens, 2);

    // And the settings show them as chosen.
    let available = router.available_inputs();
    assert!(is_wanted(&available, router.wanted_inputs(), &available[0]));
    assert!(!is_wanted(
        &available,
        &[endpoint("", "pads")],
        &available[0]
    ));

    router.set_wanted(Vec::new(), Vec::new());
    assert_eq!(open(&router), (0, 0));
}

/// An output port whose driver blocks in `send` until the test lets it go.
struct Stuck {
    info: MidiPortInfo,
    entered: Arc<AtomicBool>,
    release: Arc<(Mutex<bool>, Condvar)>,
}

impl MidiOutputPort for Stuck {
    fn info(&self) -> &MidiPortInfo {
        &self.info
    }

    fn send(&mut self, _message: MidiOutputMessage<'_>, _time_ns: Option<u64>) -> MidiResult<()> {
        self.entered.store(true, Ordering::Release);
        let (released, changed) = &*self.release;
        let mut released = released.lock();
        while !*released {
            changed.wait(&mut released);
        }
        Ok(())
    }
}

#[test]
fn a_send_that_blocks_does_not_hold_up_the_main_thread() {
    let (router, mut engine) = MidiRouter::new(None);
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    {
        let mut output = router.output.state.lock();
        output.ports.push(OpenOutput::new(Box::new(Stuck {
            info: port("9", "Out"),
            entered: entered.clone(),
            release: release.clone(),
        })));
        output.ports_changed();
        router.output.changed.notify_one();
    }
    engine
        .output
        .push(QueuedMidi::short(1_000, 0, [0x90, 60, 100]))
        .unwrap();
    assert!(wait_for(|| entered.load(Ordering::Acquire)));

    // The output thread is inside the driver. The lock the main thread takes every
    // second, to list and to open ports, is still free.
    let (answered, answer) = std::sync::mpsc::channel();
    let output = router.output.clone();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let _ = answered.send(output.state.lock().ports.len());
        });
        let open = answer.recv_timeout(Duration::from_secs(5));
        *release.0.lock() = true;
        release.1.notify_all();
        assert_eq!(open, Ok(1), "the port list waited for the send");
    });
}
