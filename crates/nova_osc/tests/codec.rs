//! Encoding and decoding messages and bundles, and refusing malformed packets.

use nova_osc::*;

fn every_type() -> OscMessage {
    OscMessage::new("/all/types")
        .with(-7)
        .with(0.25_f32)
        .with("hello")
        .with(vec![1u8, 2, 3, 4, 5])
        .with(-1_234_567_890_123_i64)
        .with(std::f64::consts::PI)
        .with(OscTimeTag::from_parts(3_900_000_000, 0x8000_0000))
        .with('é')
        .with(OscColor {
            r: 1,
            g: 2,
            b: 3,
            a: 4,
        })
        .with(OscMidi {
            port: 0,
            status: 0x90,
            data1: 60,
            data2: 100,
        })
        .with(true)
        .with(false)
        .with(OscArg::Nil)
        .with(OscArg::Impulse)
}

#[test]
fn every_argument_type_round_trips() {
    let message = every_type();
    let bytes = message.encode().unwrap();
    assert_eq!(bytes.len() % 4, 0);
    let args: Vec<OscArgRef<'_>> = message.args.iter().map(OscArg::as_arg_ref).collect();
    assert_eq!(bytes.len(), encoded_message_len(&message.address, &args));

    let decoded = OscMessageRef::parse(&bytes).unwrap();
    assert_eq!(decoded.address(), "/all/types");
    assert_eq!(decoded.type_tags(), "ifsbhdtcrmTFNI");
    assert_eq!(decoded.len(), 14);
    assert_eq!(decoded.arg(2), Some(OscArgRef::Str("hello")));
    assert_eq!(
        decoded.arg(3).and_then(|a| a.as_blob()),
        Some(&[1, 2, 3, 4, 5][..])
    );
    assert_eq!(decoded.arg(14), None);
    assert_eq!(decoded.to_owned_message(), message);
    assert_eq!(OscMessage::decode(&bytes).unwrap(), message);
}

#[test]
fn the_wire_format_matches_the_osc_spec_examples() {
    // The OSC 1.0 specification's examples: "/oscillator/4/frequency" with 440.0, and
    // "/foo" with 1000, -1, "hello", 1.234, 5.678.
    let a = OscMessage::new("/oscillator/4/frequency").with(440.0_f32);
    let expected_a: &[u8] = b"/oscillator/4/frequency\0,f\0\0\x43\xdc\x00\x00";
    assert_eq!(a.encode().unwrap(), expected_a);

    let b = OscMessage::new("/foo")
        .with(1000)
        .with(-1)
        .with("hello")
        .with(1.234_f32)
        .with(5.678_f32);
    let expected_b: &[u8] = b"/foo\0\0\0\0,iisff\0\0\0\0\x03\xe8\xff\xff\xff\xffhello\0\0\0\x3f\x9d\xf3\xb6\x40\xb5\xb2\x2d";
    assert_eq!(b.encode().unwrap(), expected_b);
}

#[test]
fn strings_and_blobs_are_padded_to_four_bytes() {
    for len in 0..9 {
        let s = "x".repeat(len);
        let blob = vec![7u8; len];
        let bytes = OscMessage::new("/p")
            .with(s.as_str())
            .with(blob.clone())
            .encode()
            .unwrap();
        assert_eq!(bytes.len() % 4, 0);
        let m = OscMessageRef::parse(&bytes).unwrap();
        assert_eq!(m.arg(0), Some(OscArgRef::Str(&s)));
        assert_eq!(m.arg(1), Some(OscArgRef::Blob(&blob)));
    }
}

#[test]
fn bundles_nest_and_hand_out_messages_with_their_time_tags() {
    let inner_time = OscTimeTag::from_parts(10, 0);
    let outer_time = OscTimeTag::from_parts(9, 0);
    let packet = OscPacket::Bundle(
        OscBundle::new(outer_time)
            .with(OscMessage::new("/a").with(1))
            .with(OscBundle::new(inner_time).with(OscMessage::new("/b").with("two")))
            .with(OscMessage::new("/c")),
    );
    let bytes = packet.encode().unwrap();
    assert_eq!(OscPacket::decode(&bytes).unwrap(), packet);

    let parsed = OscPacketRef::parse(&bytes).unwrap();
    let mut seen = Vec::new();
    parsed.for_each_message(&mut |time, m| seen.push((time, m.address().to_string())));
    assert_eq!(
        seen,
        vec![
            (outer_time, "/a".to_string()),
            (inner_time, "/b".to_string()),
            (outer_time, "/c".to_string()),
        ]
    );
    let OscPacketRef::Bundle(bundle) = parsed else {
        panic!("expected a bundle");
    };
    assert_eq!(bundle.time(), outer_time);
    assert_eq!(bundle.elements().count(), 3);

    // A bare message comes with "immediately".
    let message = OscMessage::new("/x").encode().unwrap();
    let mut times = Vec::new();
    OscPacketRef::parse(&message)
        .unwrap()
        .for_each_message(&mut |time, _| times.push(time));
    assert_eq!(times, vec![OscTimeTag::IMMEDIATELY]);
}

#[test]
fn the_bundle_writer_builds_the_same_bytes_without_allocating_a_vec() {
    let time = OscTimeTag::from_parts(5, 6);
    let expected = OscPacket::Bundle(
        OscBundle::new(time)
            .with(OscMessage::new("/a").with(1.5_f32))
            .with(OscBundle::new(OscTimeTag::IMMEDIATELY).with(OscMessage::new("/b").with(2)))
            .with(OscMessage::new("/c").with("s")),
    )
    .encode()
    .unwrap();

    let mut buf = [0u8; 256];
    let mut writer = BundleWriter::new(&mut buf, time);
    writer
        .message("/a", &[OscArgRef::Float(1.5)])
        .begin_bundle(OscTimeTag::IMMEDIATELY)
        .message("/b", &[OscArgRef::Int(2)])
        .end_bundle()
        .message("/c", &[OscArgRef::Str("s")]);
    let len = writer.finish().unwrap();
    assert_eq!(&buf[..len], &expected[..]);

    // Too small a buffer is an error, not a panic, wherever it runs out.
    for size in 0..len {
        let mut small = vec![0u8; size];
        let mut writer = BundleWriter::new(&mut small, time);
        writer
            .message("/a", &[OscArgRef::Float(1.5)])
            .begin_bundle(OscTimeTag::IMMEDIATELY)
            .message("/b", &[OscArgRef::Int(2)])
            .end_bundle()
            .message("/c", &[OscArgRef::Str("s")]);
        assert_eq!(
            writer.finish(),
            Err(OscError::BufferTooSmall),
            "size {size}"
        );
    }
}

#[test]
fn encoding_refuses_what_osc_cannot_carry() {
    let mut buf = [0u8; 64];
    assert_eq!(
        encode_message("no-slash", &[], &mut buf),
        Err(OscError::InvalidString)
    );
    assert_eq!(
        encode_message("/a\0b", &[], &mut buf),
        Err(OscError::InvalidString)
    );
    assert_eq!(
        encode_message("/a", &[OscArgRef::Str("nul\0inside")], &mut buf),
        Err(OscError::InvalidString)
    );
    assert_eq!(
        encode_message("/a", &[OscArgRef::Str(&"x".repeat(100))], &mut buf),
        Err(OscError::BufferTooSmall)
    );
    let len = encode_message("/ok", &[OscArgRef::Int(1)], &mut buf).unwrap();
    assert_eq!(len, 12);
    // Bundles nested past the limit are refused when encoding as when decoding.
    let mut deep = OscPacket::Message(OscMessage::new("/x"));
    for _ in 0..MAX_BUNDLE_DEPTH + 1 {
        deep = OscPacket::Bundle(OscBundle::new(OscTimeTag::IMMEDIATELY).with(deep));
    }
    assert_eq!(deep.encode(), Err(OscError::TooDeep));
}

#[test]
fn malformed_packets_are_errors_not_panics() {
    use OscError::*;
    let cases: &[(&[u8], OscError)] = &[
        (b"", Empty),
        (b"/ab", NotAligned),
        (b"abc\0", BadAddress),
        (b"#bun", BadAddress),
        (b"#bundlX\0\0\0\0\0\0\0\0\x01", BadAddress),
        (b"#bundle\0\0\0", NotAligned),
        (b"#bundlX\0\0\0\0\0\0\0\0\x01\0\0\0\0", BadAddress),
        (b"/abc", UnterminatedString),
        (b"/a\0\0x\0\0\0", MissingTypeTags),
        (b"/a\0\0,i\0\0", Truncated),
        (b"/a\0\0,x\0\0", UnknownTypeTag(b'x')),
        (b"/a\0\0,[i]\0\0\0\0\0\0\0\x01", UnknownTypeTag(b'[')),
        (b"/a\0\0,b\0\0\xff\xff\xff\xff", BadBlobSize),
        (b"/a\0\0,b\0\0\0\0\0\x08abcd", Truncated),
        (b"/a\0\0,b\0\0\x7f\xff\xff\xff", Truncated),
        (b"/a\0\0,c\0\0\0\0\xd8\x00", BadChar),
        (b"/a\0\0,h\0\0\0\0\0\0", Truncated),
        (b"/\xff\0\0", InvalidUtf8),
        (b"/a\0\0,s\0\0\xff\xfe\0\0", InvalidUtf8),
        // An element size that is zero, negative, unaligned or too big.
        (b"#bundle\0\0\0\0\0\0\0\0\x01\0\0\0\0", BadElementSize),
        (
            b"#bundle\0\0\0\0\0\0\0\0\x01\xff\xff\xff\xfc",
            BadElementSize,
        ),
        (b"#bundle\0\0\0\0\0\0\0\0\x01\0\0\0\x05/a\0\0", NotAligned),
        (
            b"#bundle\0\0\0\0\0\0\0\0\x01\0\0\0\x08/a\0\0",
            BadElementSize,
        ),
        // A truncated time tag.
        (b"#bundle\0\0\0\0\0", Truncated),
        // An element that is neither a message nor a bundle.
        (b"#bundle\0\0\0\0\0\0\0\0\x01\0\0\0\x04abc\0", BadAddress),
    ];
    for (bytes, expected) in cases {
        assert_eq!(
            OscPacketRef::parse(bytes).err(),
            Some(*expected),
            "{:?}",
            String::from_utf8_lossy(bytes)
        );
        assert!(OscPacket::decode(bytes).is_err());
    }
    // An address alone (no type tag string, as very old senders write) has no arguments.
    let bare = OscMessageRef::parse(b"/ping\0\0\0").unwrap();
    assert!(bare.is_empty());
    assert_eq!(bare.args().count(), 0);
}

#[test]
fn bundles_nested_too_deeply_are_refused() {
    let mut ok = OscPacket::Message(OscMessage::new("/x"));
    for _ in 0..MAX_BUNDLE_DEPTH {
        ok = OscPacket::Bundle(OscBundle::new(OscTimeTag::IMMEDIATELY).with(ok));
    }
    let bytes = ok.encode().unwrap();
    assert!(OscPacketRef::parse(&bytes).is_ok());

    // Build one level deeper by hand (the encoder refuses to).
    let mut deeper = b"#bundle\0\0\0\0\0\0\0\0\x01".to_vec();
    deeper.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    deeper.extend_from_slice(&bytes);
    assert_eq!(OscPacketRef::parse(&deeper).err(), Some(OscError::TooDeep));
}

#[test]
fn damaged_packets_never_panic() {
    // Every truncation and many byte flips of valid packets decode or fail cleanly.
    let packets = [
        every_type().encode().unwrap(),
        OscPacket::Bundle(
            OscBundle::new(OscTimeTag::from_parts(1, 2))
                .with(every_type())
                .with(OscBundle::new(OscTimeTag::IMMEDIATELY).with(every_type())),
        )
        .encode()
        .unwrap(),
    ];
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for packet in &packets {
        for len in 0..=packet.len() {
            let _ = OscPacketRef::parse(&packet[..len]);
            let _ = OscPacket::decode(&packet[..len]);
        }
        for _ in 0..20_000 {
            let mut damaged = packet.clone();
            for _ in 0..1 + next() % 4 {
                let at = (next() as usize) % damaged.len();
                damaged[at] = next() as u8;
            }
            if let Ok(parsed) = OscPacketRef::parse(&damaged) {
                // Whatever parses can be walked completely.
                parsed.for_each_message(&mut |_, m| {
                    let _ = m.args().count();
                    let _ = m.matches("/all/types");
                });
                let _ = OscPacket::decode(&damaged).unwrap();
            }
        }
    }
}

#[test]
fn arbitrary_bytes_never_panic() {
    // Random packets behind each kind of start: an address, a bundle, nothing valid.
    let starts: [&[u8]; 4] = [b"/a\0\0,", b"#bundle\0", b"/x/y\0\0\0\0,ifsb", b""];
    let mut seed = 0x6f73_632d_7261_6e64_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for round in 0..40_000 {
        let mut bytes = starts[round % starts.len()].to_vec();
        bytes.extend((0..next() % 96).map(|_| next() as u8));
        if let Ok(parsed) = OscPacketRef::parse(&bytes) {
            parsed.for_each_message(&mut |_, m| {
                let _ = m.args().count();
                let _ = m.matches("/a");
            });
        }
        let _ = OscPacket::decode(&bytes);
    }
}

#[test]
fn time_tags_convert_to_and_from_wall_clock_time() {
    use std::time::{Duration, UNIX_EPOCH};
    let t = UNIX_EPOCH + Duration::new(1_700_000_000, 500_000_000);
    let tag = OscTimeTag::from_system_time(t);
    assert_eq!(tag.seconds(), 1_700_000_000 + 2_208_988_800);
    assert_eq!(tag.fraction(), 0x8000_0000);
    let back = tag.to_system_time().unwrap();
    let error = back.duration_since(t).unwrap_or_else(|e| e.duration());
    assert!(error < Duration::from_nanos(2));
    assert_eq!(OscTimeTag::IMMEDIATELY.to_system_time(), None);
    assert!(OscTimeTag::default().is_immediate());
}

#[test]
fn arguments_convert_the_way_controllers_send_them() {
    assert_eq!(OscArgRef::Int(3).as_f32(), Some(3.0));
    assert_eq!(OscArgRef::Double(0.5).as_f32(), Some(0.5));
    assert_eq!(OscArgRef::Str("x").as_f32(), None);
    assert_eq!(OscArgRef::Int64(1 << 40).as_i32(), None);
    assert_eq!(OscArgRef::Int64(5).as_i32(), Some(5));
    assert_eq!(OscArgRef::Int(0).as_bool(), Some(false));
    assert_eq!(OscArgRef::True.as_bool(), Some(true));
    assert_eq!(OscArgRef::Nil.as_bool(), None);
    assert_eq!(OscArgRef::Float(1.0).as_f64(), Some(1.0));
    assert_eq!(OscArgRef::Int(2).as_i64(), Some(2));
}
