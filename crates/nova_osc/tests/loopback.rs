//! Real UDP sockets on the loopback interface: a sender, a receiver thread and the
//! audio thread's inbox, with the allocation checker on the audio-thread side.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use nova_alloc_check::{CheckingAllocator, assert_no_alloc};
use nova_osc::*;

#[global_allocator]
static ALLOCATOR: CheckingAllocator = CheckingAllocator;

/// Polls until `done` or a few seconds pass.
fn wait_for(mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    false
}

#[test]
fn messages_and_bundles_reach_the_inbox_and_drain_without_allocating() {
    let (receiver, mut inbox) = OscReceiver::bind(ReceiverConfig::localhost(0)).unwrap();
    let addr = receiver.local_addr();
    assert_eq!(
        addr.ip(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        "binds 127.0.0.1 by default"
    );

    let sender = OscSender::connect(addr).unwrap();
    assert!(sender.local_addr().unwrap().ip().is_loopback());
    sender
        .send_message("/filter/cutoff", &[OscArgRef::Float(440.0)])
        .unwrap();
    let time = OscTimeTag::from_parts(4_000_000_000, 0);
    sender
        .send(&OscPacket::Bundle(
            OscBundle::new(time)
                .with(OscMessage::new("/voice/1/gate").with(true))
                .with(OscMessage::new("/voice/2/gate").with(false)),
        ))
        .unwrap();
    // Not OSC at all: counted, not delivered.
    sender.send_raw(b"garbage!").unwrap();

    assert!(wait_for(
        || inbox.len() == 3 && receiver.stats().malformed == 1
    ));

    let mut cutoff = 0.0;
    let mut gates = [None; 3];
    let mut times = [OscTimeTag::IMMEDIATELY; 3];
    let mut index = 0;
    let drained = assert_no_alloc(|| {
        inbox.drain(|t, message| {
            times[index] = t;
            index += 1;
            if message.matches("/filter/cutoff") {
                cutoff = message.arg(0).and_then(|a| a.as_f32()).unwrap_or(0.0);
            }
            for (voice, address) in [(1, "/voice/1/gate"), (2, "/voice/2/gate")] {
                if message.matches(address) {
                    gates[voice] = message.arg(0).and_then(|a| a.as_bool());
                }
            }
        })
    });
    assert_eq!(drained, 3);
    assert_eq!(cutoff, 440.0);
    assert_eq!(gates, [None, Some(true), Some(false)]);
    assert_eq!(times, [OscTimeTag::IMMEDIATELY, time, time]);
    assert!(inbox.is_empty());

    let stats = receiver.stats();
    assert_eq!(stats.packets, 3);
    assert_eq!(stats.messages, 3);
    assert_eq!(stats.malformed, 1);
    assert_eq!(inbox.stats(), stats);
}

#[test]
fn a_full_inbox_and_oversized_messages_are_dropped_and_counted() {
    let config = ReceiverConfig::localhost(0).with_queue(2, 64);
    let (receiver, mut inbox) = OscReceiver::bind(config).unwrap();
    let sender = OscSender::connect(receiver.local_addr()).unwrap();
    for i in 0..4 {
        sender.send_message("/n", &[OscArgRef::Int(i)]).unwrap();
    }
    let big = "x".repeat(100);
    sender
        .send_message("/big", &[OscArgRef::Str(&big)])
        .unwrap();
    assert!(wait_for(|| receiver.stats().packets == 5));
    let stats = receiver.stats();
    assert_eq!(stats.messages, 2);
    assert_eq!(stats.dropped_full, 2);
    assert_eq!(stats.dropped_oversize, 1);

    let mut values = Vec::new();
    while inbox.pop(|_, m| values.push(m.arg(0).and_then(|a| a.as_i32()))) {}
    assert_eq!(
        values,
        vec![Some(0), Some(1)],
        "the oldest messages are kept"
    );
}

#[test]
fn the_audio_thread_sends_through_an_outbox_without_allocating() {
    let target = UdpSocket::bind("127.0.0.1:0").unwrap();
    target
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let sender = OscSender::connect(target.local_addr().unwrap()).unwrap();
    let (thread, mut outbox) = sender.spawn(8, 256, Duration::from_millis(1)).unwrap();

    assert_no_alloc(|| {
        outbox
            .push("/meter/level", &[OscArgRef::Float(0.75), OscArgRef::Int(2)])
            .unwrap();
        outbox
            .push_with(|buf| {
                let mut bundle = BundleWriter::new(buf, OscTimeTag::IMMEDIATELY);
                bundle.message("/a", &[]).message("/b", &[OscArgRef::True]);
                bundle.finish()
            })
            .unwrap();
        // Too big for a slot: refused, nothing queued.
        assert_eq!(
            outbox.push("/x", &[OscArgRef::Blob(&[0; 300])]),
            Err(OscError::BufferTooSmall)
        );
    });

    let mut buf = [0u8; 1024];
    let n = target.recv(&mut buf).unwrap();
    let message = OscMessage::decode(&buf[..n]).unwrap();
    assert_eq!(
        message,
        OscMessage::new("/meter/level").with(0.75_f32).with(2)
    );
    let n = target.recv(&mut buf).unwrap();
    let mut addresses = Vec::new();
    OscPacketRef::parse(&buf[..n])
        .unwrap()
        .for_each_message(&mut |_, m| addresses.push(m.address().to_string()));
    assert_eq!(addresses, ["/a", "/b"]);

    assert!(wait_for(|| thread.stats().sent == 2));
    drop(thread);
    // With the thread gone nothing drains the outbox: it fills and says so.
    let mut refused = 0;
    for _ in 0..20 {
        if outbox.push("/late", &[]) == Err(OscError::QueueFull) {
            refused += 1;
        }
    }
    assert_eq!(refused, 12);
    assert_eq!(outbox.stats().dropped_full, 12);
}

#[test]
fn a_handler_receiver_runs_on_its_own_thread() {
    let (tx, rx) = std::sync::mpsc::channel();
    let receiver = OscReceiver::bind_with_handler(ReceiverConfig::default(), move |_, m| {
        let _ = tx.send((
            m.address().to_string(),
            std::thread::current().name().map(str::to_string),
        ));
    })
    .unwrap();
    let sender = OscSender::connect(receiver.local_addr()).unwrap();
    sender.send(&OscMessage::new("/hello").into()).unwrap();
    let (address, thread) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(address, "/hello");
    assert_eq!(thread.as_deref(), Some("nova-osc-receiver"));
}

#[test]
fn other_addresses_must_be_chosen_explicitly() {
    let remote: SocketAddr = "192.0.2.1:9000".parse().unwrap();
    assert!(matches!(
        OscSender::connect(remote),
        Err(NetError::NotLoopback(addr)) if addr == remote
    ));
    // Explicitly choosing the local address is allowed (connecting UDP sends nothing).
    let sender = OscSender::connect_from("0.0.0.0:0".parse().unwrap(), remote).unwrap();
    assert_eq!(sender.target(), remote);

    // A receiver on the unspecified address only when asked for, and it still stops.
    let config = ReceiverConfig::localhost(0).with_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let (receiver, _inbox) = OscReceiver::bind(config).unwrap();
    assert!(receiver.local_addr().ip().is_unspecified());
    let started = Instant::now();
    drop(receiver);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn dropping_a_receiver_stops_its_thread_promptly_and_frees_the_port() {
    let (receiver, _inbox) = OscReceiver::bind(ReceiverConfig::localhost(0)).unwrap();
    let addr = receiver.local_addr();
    let started = Instant::now();
    drop(receiver);
    assert!(started.elapsed() < Duration::from_secs(1));
    // The port can be bound again.
    let again = OscReceiver::bind(ReceiverConfig::localhost(addr.port()));
    assert!(again.is_ok());
}
