//! CoreMIDI ports end to end, through a virtual source this test makes: it is listed with a
//! stable ID, found by name as `--midi-input` finds ports, opened, and what it sends arrives
//! whole and timestamped on the host clock.
#![cfg(target_os = "macos")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use nova_midi_device::coremidi::{CoreMidiBackend, InputProtocol};
use nova_midi_device::{MidiBackend, MidiInputEvent, find_port};
use parking_lot::Mutex;

/// What a port's handler collected.
type Received<T> = Arc<Mutex<Vec<T>>>;

fn wait_for(mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while !done() {
        if start.elapsed() > Duration::from_secs(2) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

#[test]
fn a_virtual_source_is_listed_found_by_name_and_received() {
    let backend = CoreMidiBackend::new("Nova MIDI test").unwrap();
    let name = format!("Nova Test Source {}", std::process::id());
    let source = backend.create_virtual_source(&name).unwrap();
    let id = source.id().unwrap();

    let inputs = backend.inputs().unwrap();
    let listed = inputs
        .iter()
        .find(|port| port.id == id)
        .expect("not listed");
    assert_eq!(listed.name, name);
    assert!(listed.is_input);
    assert_eq!(find_port(&inputs, &name.to_uppercase()).unwrap().id, id);

    let received: Received<(u64, Vec<u8>)> = Arc::default();
    let port = {
        let received = received.clone();
        backend
            .open_input(
                &id,
                Box::new(move |event| {
                    if let MidiInputEvent::Midi1 { time_ns, bytes } = event {
                        received.lock().push((time_ns, bytes.to_vec()));
                    }
                }),
            )
            .unwrap()
    };
    assert_eq!(port.info().id, id);

    let before = nova_format_runtime::clock::now_ns();
    source.send(&[0x91, 64, 99]).unwrap();
    source
        .send(&[0xF0, 0x7D, 1, 2, 3, 4, 5, 6, 7, 0xF7])
        .unwrap();
    assert!(wait_for(|| received.lock().len() >= 2), "nothing arrived");
    let received = received.lock().clone();
    assert_eq!(received[0].1, vec![0x91, 64, 99]);
    assert_eq!(received[1].1, vec![0xF0, 0x7D, 1, 2, 3, 4, 5, 6, 7, 0xF7]);
    // Stamped "now" by the sender, on the clock the audio side uses.
    assert!(received[0].0 >= before && received[0].0 < before + 1_000_000_000);

    drop(port);
    drop(source);
    assert!(backend.inputs().unwrap().iter().all(|port| port.id != id));
}

#[test]
fn a_handler_that_panics_loses_that_message_and_the_port_keeps_receiving() {
    let sources = CoreMidiBackend::new("Nova MIDI fault source").unwrap();
    let source = sources
        .create_virtual_source(&format!("Nova Fault Source {}", std::process::id()))
        .unwrap();
    // As the standalone opens ports: each message reaches the handler behind the guard.
    let backend = nova_midi_device::platform_backend("Nova MIDI fault test").unwrap();
    let received: Received<u8> = Arc::default();
    let _port = {
        let received = received.clone();
        backend
            .open_input(
                &source.id().unwrap(),
                Box::new(move |event| {
                    let MidiInputEvent::Midi1 { bytes, .. } = event else {
                        return;
                    };
                    // Out of CoreMIDI's receive block, this would end the process.
                    assert_ne!(bytes[1], 60, "injected fault");
                    received.lock().push(bytes[1]);
                }),
            )
            .unwrap()
    };
    source.send(&[0x90, 60, 100]).unwrap();
    source.send(&[0x90, 61, 100]).unwrap();
    assert!(wait_for(|| !received.lock().is_empty()), "nothing arrived");
    assert_eq!(*received.lock(), vec![61]);
}

#[test]
fn midi2_inputs_receive_ump() {
    let backend = CoreMidiBackend::with_protocol("Nova MIDI 2 test", InputProtocol::Midi2).unwrap();
    let source = backend
        .create_virtual_source(&format!("Nova UMP Source {}", std::process::id()))
        .unwrap();
    let received: Received<Vec<u32>> = Arc::default();
    let _port = {
        let received = received.clone();
        backend
            .open_input(
                &source.id().unwrap(),
                Box::new(move |event| {
                    if let MidiInputEvent::Ump { words, .. } = event {
                        received.lock().push(words.to_vec());
                    }
                }),
            )
            .unwrap()
    };
    source.send(&[0x90, 60, 127]).unwrap();
    assert!(wait_for(|| !received.lock().is_empty()), "nothing arrived");
    let ump = received.lock()[0].clone();
    // CoreMIDI translates the MIDI 1.0 note on to a MIDI 2.0 one (type 4, 64-bit).
    assert_eq!(ump.len(), 2);
    assert_eq!(ump[0] >> 28, 0x4);
    assert_eq!((ump[0] >> 16) & 0xF0, 0x90);
    assert_eq!((ump[0] >> 8) & 0x7F, 60);
}
