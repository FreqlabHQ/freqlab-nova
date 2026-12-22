//! Nova Arp passes every MIDI message it doesn't arpeggiate through to the host: the
//! messages a plugin receives (poly and channel pressure, pitch bend, controllers, system
//! common and real-time) and sends, asserted byte for byte at the CLAP boundary, from
//! MIDI 1.0 and from MIDI 2.0 input.

use nova::plugin::testing::clap_sys::ext::note_ports::{
    CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, CLAP_NOTE_DIALECT_MIDI2,
};
use nova::plugin::testing::{ClapTestHost, TestEvent};

fn host(dialects: u32) -> ClapTestHost {
    let mut host = nova::test_host!(nova_arp, inactive);
    host.set_note_dialects(dialects);
    host.activate(48_000.0, 1, 512);
    host
}

#[test]
fn channel_and_system_messages_reach_the_host_unchanged() {
    let mut host = host(0);
    let messages: [[u8; 3]; 12] = [
        [0xa2, 60, 100],    // poly aftertouch, channel 3
        [0xd2, 77, 0],      // channel pressure
        [0xe2, 0x15, 0x52], // pitch bend
        [0xb2, 74, 33],     // a controller
        [0xf1, 0x35, 0],    // MTC quarter frame
        [0xf2, 0x10, 0x02], // song position
        [0xf3, 9, 0],       // song select
        [0xf6, 0, 0],       // tune request
        [0xf8, 0, 0],       // clock
        [0xfa, 0, 0],       // start
        [0xfe, 0, 0],       // active sensing
        [0xff, 0, 0],       // reset
    ];
    let events: Vec<TestEvent> = messages
        .iter()
        .enumerate()
        .map(|(index, &data)| TestEvent::Midi {
            time: index as u32,
            data,
        })
        .collect();
    let out = host.process(64, &[], &events, None);
    let sent: Vec<[u8; 3]> = out.midi.iter().map(|&(_, data)| data).collect();
    assert_eq!(sent, messages);
    let times: Vec<u32> = out.midi.iter().map(|&(time, _)| time).collect();
    assert_eq!(times, (0..12).collect::<Vec<u32>>(), "each at its sample");
}

#[test]
fn midi2_input_reaches_the_dsp_and_goes_out_at_full_resolution() {
    // The host takes MIDI 2.0: packets arrive at full resolution, and what the arp passes
    // on goes back out as MIDI 2.0 packets, whole.
    let mut host = host(CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI | CLAP_NOTE_DIALECT_MIDI2);
    let packets: [[u32; 2]; 6] = [
        // Poly pressure, channel 2, key 60, 32-bit full scale.
        [0x40a1_3c00, u32::MAX],
        // Controller 74 at half.
        [0x40b1_4a00, 0x8000_0000],
        // 32-bit pitch bend, centred.
        [0x40e1_0000, 0x8000_0000],
        // Channel pressure at a quarter (exactly representable in f32).
        [0x40d1_0000, 0x4000_0000],
        // An assignable controller (NRPN 3/4), whole.
        [0x4031_0304, 0x1234_5678],
        // Per-note management: no MIDI 1.0 form, passed on to a MIDI 2.0 host.
        [0x40f1_3c03, 0],
    ];
    let events: Vec<TestEvent> = packets
        .iter()
        .enumerate()
        .map(|(time, packet)| TestEvent::Midi2 {
            time: time as u32,
            data: [packet[0], packet[1], 0, 0],
        })
        .collect();
    let out = host.process(64, &[], &events, None);
    let sent: Vec<[u32; 2]> = out
        .midi2
        .iter()
        .map(|&(_, data)| [data[0], data[1]])
        .collect();
    assert_eq!(sent, packets);
    assert!(out.midi.is_empty(), "nothing went out as MIDI 1.0");
}

#[test]
fn midi2_input_goes_out_as_midi1_to_a_midi1_host() {
    // A host without MIDI 2.0 output gets the MIDI 1.0 message each amounts to.
    let mut host = host(CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI);
    let events = [
        TestEvent::Midi2 {
            time: 0,
            data: [0x40a1_3c00, u32::MAX, 0, 0],
        },
        TestEvent::Midi2 {
            time: 1,
            data: [0x40b1_4a00, 0x8000_0000, 0, 0],
        },
        TestEvent::Midi2 {
            time: 2,
            data: [0x40e1_0000, 0x8000_0000, 0, 0],
        },
        TestEvent::Midi2 {
            time: 3,
            data: [0x40d1_0000, 0x4000_0000, 0, 0],
        },
    ];
    let out = host.process(64, &[], &events, None);
    let sent: Vec<[u8; 3]> = out.midi.iter().map(|&(_, data)| data).collect();
    assert_eq!(
        sent,
        [
            [0xa1, 60, 127],
            [0xb1, 74, 64],
            [0xe1, 0, 64],
            [0xd1, 32, 0]
        ]
    );
    assert!(out.midi2.is_empty());
}

#[test]
fn midi2_notes_are_arpeggiated() {
    let mut host = host(CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI | CLAP_NOTE_DIALECT_MIDI2);
    let chord = [
        TestEvent::Midi2 {
            time: 0,
            data: [0x4090_3c00, 0xffff_0000, 0, 0],
        },
        TestEvent::Midi2 {
            time: 0,
            data: [0x4090_4000, 0x8000_0000, 0, 0],
        },
    ];
    let mut keys = Vec::new();
    for block in 0..40 {
        let out = host.process(512, &[], if block == 0 { &chord } else { &[] }, None);
        keys.extend(out.notes_on.iter().map(|on| on.1));
    }
    assert_eq!(&keys[..3], &[60, 64, 60]);
}
