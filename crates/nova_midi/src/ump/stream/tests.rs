use super::*;

fn device() -> DeviceInfo {
    DeviceInfo {
        manufacturer: [0x00, 0x21, 0x09],
        family: 300,
        model: 2,
        revision: [1, 0, 0, 0],
    }
}

// Every message against UMP 1.1 table 33, and back.
#[test]
fn stream_messages_have_the_spec_layout() {
    let cases = [
        (
            StreamMessage::EndpointDiscovery {
                version: (1, 1),
                filter: 0x1f,
            },
            [0xf000_0101, 0x0000_001f, 0, 0],
        ),
        (
            StreamMessage::EndpointInfo(EndpointInfo {
                version: (1, 1),
                function_blocks: 2,
                static_blocks: true,
                midi1: true,
                midi2: true,
                receives_jr: true,
                sends_jr: true,
            }),
            [0xf001_0101, 0x8200_0303, 0, 0],
        ),
        (
            StreamMessage::DeviceIdentity(device()),
            [0xf002_0000, 0x0000_2109, 0x2c02_0200, 0x0100_0000],
        ),
        (
            StreamMessage::ConfigurationRequest(StreamConfig {
                protocol: Protocol::Midi2,
                receive_jr: true,
                transmit_jr: false,
            }),
            [0xf005_0202, 0, 0, 0],
        ),
        (
            StreamMessage::ConfigurationNotification(StreamConfig {
                protocol: Protocol::Midi1,
                receive_jr: false,
                transmit_jr: true,
            }),
            [0xf006_0101, 0, 0, 0],
        ),
        (
            StreamMessage::FunctionBlockDiscovery {
                block: ALL_BLOCKS,
                filter: 3,
            },
            [0xf010_ff03, 0, 0, 0],
        ),
        (
            StreamMessage::FunctionBlockInfo(FunctionBlock {
                number: 1,
                active: true,
                direction: 3,
                midi1: 0,
                ui_hint: 3,
                first_group: 0,
                groups: 1,
                ci_version: 2,
                sysex8_streams: 0,
            }),
            [0xf011_8133, 0x0001_0200, 0, 0],
        ),
        (StreamMessage::StartOfClip, [0xf020_0000, 0, 0, 0]),
        (StreamMessage::EndOfClip, [0xf021_0000, 0, 0, 0]),
    ];
    for (message, packet) in cases {
        assert_eq!(message.packet(), packet, "{message:?}");
        assert_eq!(StreamMessage::parse(packet), Some(message));
    }
    // Reserved protocols and statuses, and other types, aren't stream messages.
    assert_eq!(StreamMessage::parse([0xf005_0300, 0, 0, 0]), None);
    assert_eq!(StreamMessage::parse([0xf030_0000, 0, 0, 0]), None);
    assert_eq!(StreamMessage::parse([0x4090_3c00, 0, 0, 0]), None);
}

#[test]
fn names_split_into_packets_and_rejoin() {
    let mut packets = Vec::new();
    assert!(text(TextKind::EndpointName, "Nova Synth Endpoint!", |p| {
        packets.push(p)
    }));
    // Start: form 1, status 3, "No"; then "va Synth Endp" over the other words.
    assert_eq!(
        packets[0],
        [0xf403_4e6f, 0x7661_2053, 0x796e_7468, 0x2045_6e64]
    );
    // End: form 3, "point!" then zeros.
    assert_eq!(packets[1], [0xfc03_706f, 0x696e_7421, 0, 0]);
    let mut collector = TextCollector::default();
    let mut whole = None;
    for packet in &packets {
        let Some(StreamMessage::EndpointName(part)) = StreamMessage::parse(*packet) else {
            panic!("not a name");
        };
        if let Some(text) = collector.feed(part) {
            whole = Some(text.to_vec());
        }
    }
    assert_eq!(whole.as_deref(), Some(&b"Nova Synth Endpoint!"[..]));
    // A function block name: block number in byte 2, 13 bytes per packet.
    let mut packets = Vec::new();
    assert!(text(TextKind::FunctionBlockName(1), "Main", |p| packets.push(p)));
    assert_eq!(packets, [[0xf012_014d, 0x6169_6e00, 0, 0]]);
    // Too long: refused whole.
    assert!(!text(
        TextKind::ProductInstanceId,
        &"x".repeat(43),
        |_| panic!()
    ));
    // Six packets of 98 bytes: start, four continues, end.
    let mut forms = Vec::new();
    text(TextKind::EndpointName, &"y".repeat(98), |p| {
        forms.push(p[0] >> 26 & 3)
    });
    assert_eq!(forms, [1, 2, 2, 2, 2, 2, 3]);
}

#[test]
fn an_endpoint_answers_discovery_and_negotiates_the_protocol() {
    let mut endpoint = Endpoint::new(
        EndpointInfo {
            version: VERSION,
            midi1: true,
            midi2: true,
            ..EndpointInfo::default()
        },
        device(),
        "Nova",
        "SN1",
        Protocol::Midi1,
    );
    endpoint.blocks.push((
        FunctionBlock {
            number: 0,
            active: true,
            direction: 3,
            groups: 1,
            ci_version: 2,
            ..FunctionBlock::default()
        },
        "Synth",
    ));
    let mut replies = Vec::new();
    let discovery = StreamMessage::EndpointDiscovery {
        version: VERSION,
        filter: 0x1f,
    };
    endpoint.handle(discovery.packet(), |p| {
        replies.push(StreamMessage::parse(p).unwrap())
    });
    assert!(matches!(
        replies[0],
        StreamMessage::EndpointInfo(EndpointInfo {
            function_blocks: 1,
            midi2: true,
            ..
        })
    ));
    assert_eq!(replies[1], StreamMessage::DeviceIdentity(device()));
    assert!(matches!(replies[2], StreamMessage::EndpointName(part) if part.bytes() == b"Nova"));
    assert!(matches!(replies[3], StreamMessage::ProductInstanceId(part) if part.bytes() == b"SN1"));
    assert!(matches!(
        replies[4],
        StreamMessage::ConfigurationNotification(StreamConfig {
            protocol: Protocol::Midi1,
            ..
        })
    ));
    // Ask for MIDI 2.0 with JR timestamps: MIDI 2.0 yes, JR no (unsupported).
    replies.clear();
    let request = StreamMessage::ConfigurationRequest(StreamConfig {
        protocol: Protocol::Midi2,
        receive_jr: true,
        transmit_jr: true,
    });
    let changed = endpoint.handle(request.packet(), |p| {
        replies.push(StreamMessage::parse(p).unwrap())
    });
    let expected = StreamConfig {
        protocol: Protocol::Midi2,
        receive_jr: false,
        transmit_jr: false,
    };
    assert_eq!(changed, Some(expected));
    assert_eq!(
        replies,
        [StreamMessage::ConfigurationNotification(expected)]
    );
    assert_eq!(
        endpoint.handle(request.packet(), |_| {}),
        None,
        "no change the second time"
    );
    // Function blocks: info and name.
    replies.clear();
    let discovery = StreamMessage::FunctionBlockDiscovery {
        block: ALL_BLOCKS,
        filter: 3,
    };
    endpoint.handle(discovery.packet(), |p| {
        replies.push(StreamMessage::parse(p).unwrap())
    });
    assert!(matches!(
        replies[0],
        StreamMessage::FunctionBlockInfo(FunctionBlock {
            active: true,
            groups: 1,
            ..
        })
    ));
    assert!(
        matches!(replies[1], StreamMessage::FunctionBlockName { block: 0, part } if part.bytes() == b"Synth")
    );
}

#[test]
fn an_endpoint_cuts_a_name_too_long_for_its_message_to_whole_characters() {
    // 97 ASCII bytes and a two-byte character: 99 bytes, one over the endpoint name's 98.
    let name: &'static str = Box::leak(format!("{}\u{e9}", "n".repeat(97)).into_boxed_str());
    let mut endpoint = Endpoint::new(
        EndpointInfo::default(),
        device(),
        name,
        "SN1",
        Protocol::Midi1,
    );
    let mut sent = Vec::new();
    let discovery = StreamMessage::EndpointDiscovery {
        version: VERSION,
        filter: filter::ENDPOINT_NAME,
    };
    endpoint.handle(discovery.packet(), |packet| {
        let Some(StreamMessage::EndpointName(part)) = StreamMessage::parse(packet) else {
            panic!("an endpoint name packet");
        };
        sent.extend_from_slice(part.bytes());
    });
    assert_eq!(sent, "n".repeat(97).as_bytes());
}
