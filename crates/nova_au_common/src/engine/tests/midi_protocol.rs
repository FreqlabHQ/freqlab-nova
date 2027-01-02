//! The MIDI protocols a unit asks for and sends in.

use nova_plugin_api::{HostNotePorts, NoteDialects};

use super::*;
use crate::sys::MIDIProtocolID;

const MIDI1: MIDIProtocolID = MIDIProtocolID::Protocol_1_0;
const MIDI2: MIDIProtocolID = MIDIProtocolID::Protocol_2_0;

#[test]
fn a_midi_2_input_asks_for_midi_2_unless_the_host_speaks_midi_1() {
    assert_eq!(input_protocol(true, MIDIProtocolID(0)), MIDI2);
    assert_eq!(input_protocol(true, MIDI2), MIDI2);
    assert_eq!(input_protocol(true, MIDI1), MIDI1);
    assert_eq!(input_protocol(false, MIDI2), MIDI1);
    assert_eq!(input_protocol(false, MIDIProtocolID(0)), MIDI1);
}

/// A host that keeps the protocol of each MIDI list it is given.
struct ListHost(Vec<i32>);

impl RenderHost for ListHost {
    fn transport(&mut self, _transport: &mut TransportEvent, _sample_rate: f64) {}

    fn pull_input(
        &mut self,
        _index: usize,
        _input: &mut InputBus<'_>,
        _flags: u32,
        _time: &AudioTimeStamp,
        _frames: u32,
    ) -> bool {
        false
    }

    fn deliver_midi(&mut self, _cable: usize, output: &MidiOutput, _time: &AudioTimeStamp) {
        // SAFETY: the output's own list, live for the call.
        self.0.push(unsafe { (*output.event_list()).protocol.0 });
    }
}

/// The protocol of the MIDI list one render of `unit` hands its host.
fn rendered_protocols(unit: &TestUnit) -> Vec<i32> {
    let mut list = HostList::with_memory(2, FRAMES as usize, 0.0);
    // SAFETY: the test's own list.
    let buffers = unsafe { host_buffers(list.as_mut_ptr()) };
    let mut flags = 0;
    let mut proc = unit.engine.proc.try_lock().expect("no other thread");
    let (processor, kernel, ()) = proc
        .for_render(&unit.engine.fault)
        .expect("an active plugin");
    let supplied = kernel
        .check(0, buffers, FRAMES)
        .expect("the host's buffers");
    let mut call = RenderCall {
        flags: &mut flags,
        time: &time_stamp(0.0, true),
        bus: 0,
        frames: FRAMES,
        buffers,
        supplied,
        stamp_identifies_block: true,
    };
    let mut host = ListHost(Vec::new());
    kernel
        .render(&unit.engine, processor, &mut call, &mut host, unit)
        .expect("a render");
    host.0
}

#[test]
fn midi_goes_out_as_midi_2_only_to_a_host_that_asked_for_it() {
    let (unit, _faults) =
        TestUnit::with_faults(|faults| faults.sysex_out.store(true, Ordering::Relaxed));
    let midi1 = NoteDialects::NOTE | NoteDialects::MIDI;
    assert!(!unit.engine.sends_midi2());
    assert_eq!(unit.proxy.supported_dialects(), midi1);
    assert!(unit.up());
    assert_eq!(rendered_protocols(&unit), [MIDI1.0]);
    unit.engine.deactivate();

    unit.engine.set_host_midi_protocol(MIDI2);
    assert!(unit.engine.sends_midi2());
    assert_eq!(
        unit.proxy.supported_dialects(),
        midi1 | NoteDialects::MIDI2,
        "the plugin is told it may send MIDI 2.0"
    );
    assert!(unit.up());
    assert_eq!(rendered_protocols(&unit), [MIDI2.0]);
    unit.engine.deactivate();

    unit.engine.set_host_midi_protocol(MIDI1);
    assert!(!unit.engine.sends_midi2());
    // A plugin without a MIDI input hears MIDI 1.0 whatever the host speaks.
    assert_eq!(unit.engine.midi_protocol(), MIDI1);
}

/// A host that counts the MIDI lists it is given and the messages in them.
#[derive(Default)]
struct CountingHost {
    lists: usize,
    packets: u32,
}

impl RenderHost for CountingHost {
    fn transport(&mut self, _transport: &mut TransportEvent, _sample_rate: f64) {}

    fn pull_input(
        &mut self,
        _index: usize,
        _input: &mut InputBus<'_>,
        _flags: u32,
        _time: &AudioTimeStamp,
        _frames: u32,
    ) -> bool {
        false
    }

    fn deliver_midi(&mut self, _cable: usize, output: &MidiOutput, _time: &AudioTimeStamp) {
        self.lists += 1;
        // SAFETY: the output's own list, live for the call.
        self.packets += unsafe { (*output.packet_list()).numPackets };
    }
}

#[test]
fn a_block_the_plugin_sends_no_midi_in_hands_the_host_none_and_nothing_allocates() {
    let (unit, faults) =
        TestUnit::with_faults(|faults| faults.sysex_out.store(true, Ordering::Relaxed));
    assert!(unit.up());
    let mut list = HostList::with_memory(2, FRAMES as usize, 0.0);
    // SAFETY: the test's own list.
    let buffers = unsafe { host_buffers(list.as_mut_ptr()) };
    let mut proc = unit.engine.proc.try_lock().expect("no other thread");
    let (processor, kernel, ()) = proc
        .for_render(&unit.engine.fault)
        .expect("an active plugin");
    let mut host = CountingHost::default();
    for (sends, block) in [(false, 0.0), (true, 64.0), (false, 128.0)] {
        faults.sysex_out.store(sends, Ordering::Relaxed);
        let supplied = kernel
            .check(0, buffers, FRAMES)
            .expect("the host's buffers");
        let mut flags = 0;
        let mut call = RenderCall {
            flags: &mut flags,
            time: &time_stamp(block, true),
            bus: 0,
            frames: FRAMES,
            buffers,
            supplied,
            stamp_identifies_block: true,
        };
        nova_alloc_check::assert_no_alloc(|| {
            kernel
                .render(&unit.engine, processor, &mut call, &mut host, &*unit)
                .expect("a render");
        });
    }
    assert_eq!(host.lists, 1, "only the block with the plugin's message");
    assert_eq!(host.packets, 1);
}
