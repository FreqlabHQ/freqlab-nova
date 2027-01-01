use super::*;

#[test]
fn every_kind_of_event_and_the_transport_cross_the_block() {
    let layout = Layout::new(2, 1, 64);
    let host = Block::create(layout).unwrap();
    let child = Block::receive(passed_copy(&host), layout).unwrap();
    let mut events = EventBuffer::default();
    let note = NoteTarget {
        port: 0,
        channel: 3,
        key: 60,
        note_id: 7,
    };
    let kinds = [
        EventKind::NoteOn {
            note,
            velocity: 0.5,
        },
        EventKind::NoteOff {
            note,
            velocity: 0.25,
        },
        EventKind::NoteChoke { note },
        EventKind::NoteEnd { note },
        EventKind::NoteExpression {
            expression: Expression::Tuning,
            note,
            value: -2.0,
        },
        EventKind::ParamMod {
            param_id: 4,
            note,
            amount: 0.1,
        },
        EventKind::ParamGesture {
            param_id: 4,
            begin: true,
        },
        EventKind::Midi {
            port: 1,
            data: [0x90, 60, 100],
        },
        EventKind::Midi2 {
            port: 0,
            data: [1, 2, 3, 4],
        },
    ];
    for (time, kind) in kinds.iter().enumerate() {
        events.push(Event {
            time: time as u32,
            kind: *kind,
        });
    }
    events.push_sysex(9, 2, &[0xf0, 1, 2, 0xf7]);
    let transport = Transport {
        playing: true,
        tempo: Some(128.0),
        position_beats: Some(4.5),
        time_signature: Some((7, 8)),
        loop_beats: Some((0.0, 16.0)),
        ..Transport::default()
    };
    let inputs = vec![vec![0.5_f32; 64], vec![-0.5; 64]];
    host.write_request(0..32, &inputs, &events, Some(&transport), true);
    let (mut read_inputs, mut read_events, mut read_transport) =
        (vec![vec![0.0; 64]; 2], EventBuffer::default(), None);
    let (frames, reset) =
        child.read_request(&mut read_inputs, &mut read_events, &mut read_transport);
    assert_eq!((frames, reset), (32, true));
    assert_eq!(read_inputs[1][..32], [-0.5; 32]);
    assert_eq!(read_transport, Some(transport));
    let read: Vec<_> = read_events.iter().map(|event| event.kind).collect();
    assert_eq!(read[..kinds.len()], kinds);
    let sysex = read_events.iter().last().unwrap();
    assert_eq!(read_events.sysex(sysex), Some(&[0xf0, 1, 2, 0xf7][..]));

    let outputs = vec![vec![f32::NAN; 64]];
    child.write_reply(16, &outputs, &read_events);
    let mut host_outputs = vec![vec![1.0; 64]];
    let mut back = EventBuffer::default();
    host.read_reply(0..16, &mut host_outputs, &mut back);
    assert_eq!(
        host_outputs[0][..16],
        [0.0; 16],
        "non-finite samples never pass"
    );
    assert_eq!(back.len(), read_events.len());
}

/// The child is another program and may be broken or hostile: whatever it leaves in
/// the region, the host reads a block within its own buffers and the block's bounds.
#[test]
fn a_reply_of_garbage_is_read_within_bounds() {
    let layout = Layout::new(1, 2, 64);
    let host = Block::create(layout).unwrap();
    let region = host.memory().as_ptr();
    let mut seed: u64 = 0x0bad_c0de_5eed;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for round in 0..200 {
        // Everything after the handshake words, as a child could scribble it.
        let from = std::mem::offset_of!(Header, frames);
        for at in from..layout.len {
            // SAFETY: inside the region.
            unsafe { region.add(at).write_volatile(next() as u8) };
        }
        let header = host.header();
        // SAFETY: header fields; no child is attached.
        unsafe {
            set(
                &raw mut (*header).events_out,
                if round % 2 == 0 {
                    u32::MAX
                } else {
                    next() as u32
                },
            );
            set(&raw mut (*header).sysex_out, u32::MAX);
        }
        // A SysEx event pointing past the pool, one inside it, and events timed far
        // past the block.
        let slots = host.at::<WireEvent>(layout.events_out);
        let sysex = |start: u32, len: u32| WireEvent {
            time: u32::MAX,
            kind: kind::SYSEX,
            data: [start, len, 0, 0],
            ..WireEvent::default()
        };
        // SAFETY: the first slots of the event area.
        unsafe {
            slots.write_volatile(sysex(u32::MAX - 2, 8));
            slots.add(1).write_volatile(sysex(SYSEX as u32 - 4, 8));
            slots.add(2).write_volatile(sysex(8, 16));
            slots.add(3).write_volatile(WireEvent {
                time: u32::MAX,
                kind: kind::PARAM_VALUE,
                value: f64::NAN,
                ..WireEvent::default()
            });
            slots.add(4).write_volatile(WireEvent {
                time: 1 << 30,
                kind: kind::MIDI,
                port: 0,
                ..WireEvent::default()
            });
        }
        let mut outputs = vec![vec![0.0_f32; 64]; 3];
        let mut events = EventBuffer::default();
        host.read_reply(0..48, &mut outputs, &mut events);
        assert!(outputs.iter().flatten().all(|sample| sample.is_finite()));
        assert_eq!(outputs[2], [0.0; 64], "a channel the block doesn't have");
        assert!(events.len() <= EVENTS);
        for event in events.iter() {
            assert!(event.time < 48, "{event:?}");
            match event.kind {
                EventKind::ParamValue { value, .. } => assert!(value.is_finite()),
                EventKind::SysEx { .. } => {
                    assert!(
                        events
                            .sysex(event)
                            .is_some_and(|bytes| bytes.len() <= SYSEX)
                    );
                }
                _ => {}
            }
        }
        assert!(
            events
                .iter()
                .any(|event| events.sysex(event).is_some_and(|bytes| bytes.len() == 16)),
            "the SysEx inside the pool is read"
        );
    }
}

#[test]
fn a_region_for_another_layout_is_refused() {
    let host = Block::create(Layout::new(2, 2, 64)).unwrap();
    let other = Layout::new(1, 2, 64);
    assert!(Block::receive(passed_copy(&host), other).is_err());
}

/// What the host passes, as the child receives it: owned copies in this process.
#[cfg(unix)]
fn passed_copy(host: &Block) -> Vec<std::os::fd::OwnedFd> {
    use std::os::fd::BorrowedFd;
    host.passed()
        .into_iter()
        .map(|fd| {
            // SAFETY: descriptors the host block owns, open while it lives.
            unsafe { BorrowedFd::borrow_raw(fd) }
                .try_clone_to_owned()
                .unwrap()
        })
        .collect()
}
#[cfg(windows)]
fn passed_copy(host: &Block) -> Vec<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::BorrowedHandle;
    host.passed()
        .into_iter()
        .map(|handle| {
            // SAFETY: handles the host block owns, open while it lives.
            unsafe { BorrowedHandle::borrow_raw(handle) }
                .try_clone_to_owned()
                .unwrap()
        })
        .collect()
}
