use super::*;

#[global_allocator]
static ALLOC: nova_alloc_check::CheckingAllocator = nova_alloc_check::CheckingAllocator;

/// A discovery message as it appears on the wire (without F0/F7), version 1 and 2: the
/// layout from the MIDI-CI specification.
fn discovery_bytes(version: u8) -> Vec<u8> {
    let mut bytes = vec![
        0x7e, 0x7f, 0x0d, 0x70,
        version, // universal SysEx, function block, MIDI-CI, discovery
        0x01, 0x02, 0x03, 0x04, // source MUID
        0x7f, 0x7f, 0x7f, 0x7f, // broadcast
        0x10, 0x11, 0x12, // manufacturer
        0x20, 0x21, // family
        0x30, 0x31, // model
        0x40, 0x41, 0x42, 0x43, // revision
        0x7f, // categories
        0x7f, 0x7f, 0x7f, 0x7f, // max SysEx size
    ];
    if version >= 2 {
        bytes.push(5); // output path
    }
    bytes
}

#[test]
fn discovery_parses_from_the_wire_layout() {
    let expected_device = DeviceInfo {
        manufacturer: [0x10, 0x11, 0x12],
        family: 0x20 | (0x21 << 7),
        model: 0x30 | (0x31 << 7),
        revision: [0x40, 0x41, 0x42, 0x43],
    };
    for (version, output_path) in [(1, 0), (2, 5)] {
        let bytes = discovery_bytes(version);
        let (header, message) = parse(&bytes).unwrap();
        assert_eq!(header.source, Muid::new(0x80c101), "7-bit, low byte first");
        assert!(header.destination.is_broadcast());
        assert_eq!(header.address, Address::FunctionBlock);
        assert_eq!(header.version, version);
        assert_eq!(
            message,
            Message::Discovery {
                device: expected_device,
                categories: 0x7f,
                max_sysex: 0x0fff_ffff,
                output_path,
            }
        );
    }
    // A later version's extra fields are ignored; F0 and F7 are optional.
    let mut future = discovery_bytes(3);
    future.extend([0, 0, 0]);
    let mut framed = vec![0xf0];
    framed.extend(&future);
    framed.push(0xf7);
    assert!(matches!(
        parse(&framed),
        Ok((_, Message::Discovery { output_path: 5, .. }))
    ));
    // One byte short of a version 1 discovery: truncated, not misread.
    let short = &discovery_bytes(1)[..28];
    assert_eq!(parse(short), Err(ParseError::Truncated));
    assert_eq!(parse(&[0x7e, 0x7f, 0x09, 0x01]), Err(ParseError::NotMidiCi));
    assert_eq!(parse(&[0x70; 64]), Err(ParseError::NotMidiCi));
}

#[test]
fn every_message_round_trips() {
    let header = Header {
        address: Address::Channel(3),
        version: VERSION,
        source: Muid::new(0x0123_4567),
        destination: Muid::new(0x0765_4321),
    };
    let device = DeviceInfo {
        manufacturer: [0x00, 0x21, 0x09],
        family: 0x1234,
        model: 0x0042,
        revision: [1, 2, 3, 4],
    };
    let profile_bytes = [0x7e, 0x40, 0x01, 0x01, 0x00, 0x7e, 0x41, 0x02, 0x01, 0x00];
    let property = Property {
        request_id: 7,
        header: br#"{"resource":"DeviceInfo"}"#,
        chunks: 2,
        chunk: 1,
        data: br#"{"name":"Nova"}"#,
    };
    let status = Status {
        original: 0x34,
        code: status::BUSY,
        data: 1,
        details: [1, 2, 3, 4, 5],
        text: b"later",
    };
    let messages = [
        Message::Discovery {
            device,
            categories: category::PROFILE_CONFIGURATION,
            max_sysex: 512,
            output_path: 0,
        },
        Message::DiscoveryReply {
            device,
            categories: category::PROFILE_CONFIGURATION | category::PROPERTY_EXCHANGE,
            max_sysex: 4096,
            output_path: 1,
            function_block: 0x7f,
        },
        Message::InvalidateMuid {
            target: Muid::new(99),
        },
        Message::Ack(status),
        Message::Nak(status),
        Message::ProfileInquiry,
        Message::ProfileInquiryReply {
            enabled: profiles(&profile_bytes[..5]),
            disabled: profiles(&profile_bytes[5..]),
        },
        Message::ProfileOn {
            profile: [0x7e, 0x40, 1, 1, 0],
            channels: 16,
        },
        Message::ProfileOff {
            profile: [0x7e, 0x40, 1, 1, 0],
        },
        Message::ProfileEnabled {
            profile: [0x7e, 0x40, 1, 1, 0],
            channels: 1,
        },
        Message::ProfileDisabled {
            profile: [0x7e, 0x40, 1, 1, 0],
            channels: 1,
        },
        Message::PropertyCapabilities {
            simultaneous: 4,
            major: 0,
            minor: 2,
        },
        Message::PropertyCapabilitiesReply {
            simultaneous: 1,
            major: 0,
            minor: 2,
        },
        Message::PropertyGetReply(property),
        Message::PropertySet(property),
        Message::PropertySubscribe(property),
        Message::PropertySubscribeReply(property),
        Message::PropertyNotify(property),
        Message::ProfileAdded {
            profile: [0x7e, 0x40, 1, 1, 0],
        },
        Message::ProfileRemoved {
            profile: [0x7e, 0x40, 1, 1, 0],
        },
        Message::ProfileDetails {
            profile: [0x7e, 0x40, 1, 1, 0],
            target: 0x41,
        },
        Message::ProfileDetailsReply {
            profile: [0x7e, 0x40, 1, 1, 0],
            target: 0x41,
            data: &[1, 2, 3],
        },
        Message::ProfileSpecificData {
            profile: [0x7e, 0x40, 1, 1, 0],
            data: &[9, 8, 7, 6],
        },
        Message::ProcessInquiry,
        Message::ProcessInquiryReply {
            features: process::MIDI_MESSAGE_REPORT,
        },
        Message::MidiReport(ReportSelection {
            data_control: 0x7f,
            system: 0x07,
            channel_controllers: 0x3f,
            notes: 0x1f,
        }),
        Message::MidiReportReply(ReportSelection {
            data_control: 0,
            system: 0x01,
            channel_controllers: 0x22,
            notes: 0x03,
        }),
        Message::MidiReportEnd,
        Message::EndpointInquiry { status: 0 },
        Message::EndpointReply {
            status: 0,
            data: b"SN-0042",
        },
        Message::Other {
            kind: 0x50,
            body: &[1, 2, 3],
        },
    ];
    for message in &messages {
        let mut bytes = Vec::new();
        encode(header, message, &mut bytes).unwrap();
        assert_eq!((bytes[0], *bytes.last().unwrap()), (0xf0, 0xf7));
        assert!(
            bytes[1..bytes.len() - 1].iter().all(|byte| *byte < 0x80),
            "{message:?} wrote a status byte inside the SysEx"
        );
        assert_eq!(parse(&bytes), Ok((header, *message)), "{message:?}");
    }
    // Requests without data go out as one chunk of nothing.
    let mut bytes = Vec::new();
    encode(header, &Message::PropertyGet(property), &mut bytes).unwrap();
    let Ok((_, Message::PropertyGet(sent))) = parse(&bytes) else {
        panic!("not a property get");
    };
    assert_eq!((sent.chunks, sent.chunk, sent.data), (1, 1, &[][..]));
    assert_eq!(sent.header, property.header);
}

#[test]
fn muids_stay_out_of_the_reserved_range() {
    for random in [0, 1, u64::MAX, 0x0fff_ff00, 0x0fff_ffff, 0xdead_beef_cafe] {
        assert!(Muid::from_random(random).value() < 0x0fff_ff00);
    }
}

#[test]
fn the_responder_answers_discovery_and_switches_profiles() {
    const MPE: Profile = [0x7e, 0x31, 0x00, 0x01, 0x01];
    const OTHER: Profile = [0x7e, 0x40, 0x01, 0x01, 0x00];
    let device = DeviceInfo {
        manufacturer: [0x7d, 0, 0],
        ..DeviceInfo::default()
    };
    let me = Muid::new(0x1000);
    let host = Muid::new(0x2000);
    let mut responder = Responder::new(me, device, &[MPE]);
    let ask = |message: Message<'_>, destination: Muid| {
        let mut bytes = Vec::new();
        encode(
            Header {
                address: Address::FunctionBlock,
                version: VERSION,
                source: host,
                destination,
            },
            &message,
            &mut bytes,
        )
        .unwrap();
        bytes
    };
    let mut out = Vec::with_capacity(256);

    // Discovery, broadcast: a reply to the host with our device and capabilities.
    let discovery = ask(
        Message::Discovery {
            device: DeviceInfo::default(),
            categories: 0,
            max_sysex: 512,
            output_path: 0,
        },
        Muid::BROADCAST,
    );
    assert_eq!(responder.handle(&discovery, &mut out), None);
    let (header, reply) = parse(&out).unwrap();
    assert_eq!((header.source, header.destination), (me, host));
    assert!(matches!(
        reply,
        Message::DiscoveryReply { device: d, categories: category::PROFILE_CONFIGURATION, .. } if d == device
    ));

    // Profile inquiry: MPE offered, disabled. Answering allocates nothing (`out` has room).
    out.clear();
    let inquiry = ask(Message::ProfileInquiry, me);
    nova_alloc_check::assert_no_alloc(|| responder.handle(&inquiry, &mut out));
    let Ok((_, Message::ProfileInquiryReply { enabled, disabled })) = parse(&out) else {
        panic!("no profile reply");
    };
    assert!(enabled.is_empty());
    assert_eq!(disabled.iter().collect::<Vec<_>>(), vec![MPE]);

    // Switching it on: the plugin hears about it, and everyone gets the report.
    out.clear();
    let on = ask(
        Message::ProfileOn {
            profile: MPE,
            channels: 0,
        },
        me,
    );
    assert_eq!(
        responder.handle(&on, &mut out),
        Some(ResponderEvent::ProfileChanged {
            profile: MPE,
            enabled: true
        })
    );
    assert!(responder.is_enabled(MPE));
    let (header, report) = parse(&out).unwrap();
    assert!(header.destination.is_broadcast());
    assert!(matches!(
        report,
        Message::ProfileEnabled { profile: MPE, .. }
    ));
    // Again: reported, but nothing changed for the plugin.
    out.clear();
    assert_eq!(responder.handle(&on, &mut out), None);

    // A profile it doesn't offer: NAK. Property exchange, addressed to it: NAK.
    out.clear();
    let other = ask(
        Message::ProfileOn {
            profile: OTHER,
            channels: 0,
        },
        me,
    );
    responder.handle(&other, &mut out);
    assert!(matches!(
        parse(&out),
        Ok((
            _,
            Message::Nak(Status {
                original: 0x22,
                code: status::PROFILE_NOT_SUPPORTED_ON_TARGET,
                ..
            })
        ))
    ));
    out.clear();
    let get = ask(Message::PropertyGet(Property::default()), me);
    responder.handle(&get, &mut out);
    assert!(matches!(
        parse(&out),
        Ok((_, Message::Nak(Status { original: 0x34, .. })))
    ));

    // Process inquiry, addressed to it: NAK (not served); broadcast: ignored.
    out.clear();
    let process = ask(
        Message::Other {
            kind: 0x40,
            body: &[],
        },
        me,
    );
    responder.handle(&process, &mut out);
    assert!(matches!(
        parse(&out),
        Ok((
            _,
            Message::Nak(Status {
                original: 0x40,
                code: status::NOT_SUPPORTED,
                ..
            })
        ))
    ));
    out.clear();
    let broadcast = ask(
        Message::Other {
            kind: 0x40,
            body: &[],
        },
        Muid::BROADCAST,
    );
    responder.handle(&broadcast, &mut out);
    assert!(out.is_empty());

    // Messages for another device, or its own echoed back, are ignored.
    out.clear();
    responder.handle(&ask(Message::ProfileInquiry, Muid::new(0x3000)), &mut out);
    let mut echo = Vec::new();
    encode(
        Header {
            address: Address::FunctionBlock,
            version: VERSION,
            source: me,
            destination: Muid::BROADCAST,
        },
        &Message::ProfileInquiry,
        &mut echo,
    )
    .unwrap();
    responder.handle(&echo, &mut out);
    assert!(out.is_empty());
}

/// Every SysEx message in `bytes` (back to back), parsed.
fn messages(bytes: &[u8]) -> Vec<(Header, Message<'_>)> {
    bytes
        .split_inclusive(|byte| *byte == 0xf7)
        .map(|message| parse(message).unwrap())
        .collect()
}

#[test]
fn the_responder_serves_property_exchange() {
    let device = DeviceInfo {
        manufacturer: [0x00, 0x21, 0x09],
        family: 300,
        model: 2,
        revision: [1, 0, 0, 0],
    };
    let me = Muid::new(0x1111);
    let host = Muid::new(0x2222);
    let mut responder = Responder::new(me, device, &[]).with_properties(&["Patch"]);
    let ask = |message: Message<'_>| {
        let mut bytes = Vec::new();
        encode(
            Header {
                address: Address::FunctionBlock,
                version: VERSION,
                source: host,
                destination: me,
            },
            &message,
            &mut bytes,
        )
        .unwrap();
        bytes
    };
    let get = |resource: &str| {
        let header = format!(r#"{{"resource":"{resource}"}}"#);
        ask(Message::PropertyGet(Property {
            request_id: 3,
            header: header.as_bytes(),
            ..Property::default()
        }))
    };
    let mut out = Vec::new();

    // Discovery: property exchange is advertised, and the host's 128-byte limit noted.
    let discovery = ask(Message::Discovery {
        device: DeviceInfo::default(),
        categories: 0,
        max_sysex: 128,
        output_path: 0,
    });
    responder.handle(&discovery, &mut out);
    assert!(matches!(
        messages(&out)[0].1,
        Message::DiscoveryReply {
            categories: category::PROPERTY_EXCHANGE,
            ..
        }
    ));
    out.clear();
    let capabilities = ask(Message::PropertyCapabilities {
        simultaneous: 1,
        major: 0,
        minor: 2,
    });
    responder.handle(&capabilities, &mut out);
    assert!(matches!(
        messages(&out)[0].1,
        Message::PropertyCapabilitiesReply {
            simultaneous: 1,
            ..
        }
    ));

    // ResourceList and DeviceInfo come from the responder itself.
    out.clear();
    let list = get("ResourceList");
    assert_eq!(responder.handle(&list, &mut out), None);
    let reply = messages(&out);
    let Message::PropertyGetReply(first) = reply[0].1 else {
        panic!("no reply")
    };
    assert_eq!(first.header, br#"{"status":200}"#);
    let data = |reply: &[(Header, Message<'_>)]| -> Vec<u8> {
        reply
            .iter()
            .flat_map(|(_, message)| match message {
                Message::PropertyGetReply(chunk) => chunk.data.to_vec(),
                _ => Vec::new(),
            })
            .collect()
    };
    assert_eq!(
        data(&reply),
        br#"[{"resource":"DeviceInfo"},{"resource":"Patch"}]"#
    );
    // The four name fields are required, so they are there (empty: none were given).
    out.clear();
    let info = get("DeviceInfo");
    responder.handle(&info, &mut out);
    assert_eq!(
        String::from_utf8(data(&messages(&out))).unwrap(),
        [
            r#"{"manufacturerId":[0,33,9],"familyId":[44,2],"modelId":[2,0],"versionId":[1,0,0,0],"#,
            r#""manufacturer":"","family":"","model":"","version":""}"#,
        ]
        .concat()
    );

    // The plugin's own resource: an event, then a reply chunked to the host's 128 bytes.
    out.clear();
    let patch = get("Patch");
    let event = responder.handle(&patch, &mut out);
    let Some(ResponderEvent::PropertyGet {
        request,
        resource: "Patch",
    }) = event
    else {
        panic!("{event:?}")
    };
    let data: Vec<u8> = (0..1000).map(|n| b'a' + (n % 26) as u8).collect();
    responder.reply_get(request, PropertyStatus::OK, &data, &mut out);
    let chunks = messages(&out);
    assert!(chunks.len() > 1);
    let mut joined = Vec::new();
    for (index, (header, message)) in chunks.iter().enumerate() {
        assert_eq!(header.destination, host);
        let Message::PropertyGetReply(chunk) = message else {
            panic!()
        };
        assert_eq!(
            (
                chunk.request_id,
                chunk.chunk as usize,
                chunk.chunks as usize
            ),
            (3, index + 1, chunks.len())
        );
        assert_eq!(
            chunk.header.is_empty(),
            index > 0,
            "the header rides on the first chunk"
        );
        joined.extend_from_slice(chunk.data);
    }
    for message in out.split_inclusive(|byte| *byte == 0xf7) {
        assert!(
            message.len() <= 128,
            "a {}-byte message for a 128-byte host",
            message.len()
        );
    }
    assert_eq!(joined, data);

    // Unknown resources: 404.
    out.clear();
    let missing = get("Nope");
    assert_eq!(responder.handle(&missing, &mut out), None);
    let Message::PropertyGetReply(missing) = messages(&out)[0].1 else {
        panic!()
    };
    assert_eq!(missing.header, br#"{"status":404}"#);

    // A set in two chunks arrives as one event.
    out.clear();
    let first = ask(Message::PropertySet(Property {
        request_id: 9,
        header: br#"{"resource":"Patch"}"#,
        chunks: 2,
        chunk: 1,
        data: br#"{"cutoff":"#,
    }));
    assert_eq!(responder.handle(&first, &mut out), None);
    let second = ask(Message::PropertySet(Property {
        request_id: 9,
        header: b"",
        chunks: 2,
        chunk: 2,
        data: b"440}",
    }));
    let event = responder.handle(&second, &mut out);
    let Some(ResponderEvent::PropertySet {
        request,
        resource: "Patch",
        data: br#"{"cutoff":440}"#,
    }) = event
    else {
        panic!("{event:?}")
    };
    responder.reply_set(request, PropertyStatus::OK, &mut out);
    let Message::PropertySetReply(done) = messages(&out)[0].1 else {
        panic!()
    };
    assert_eq!(
        (done.request_id, done.header),
        (9, &br#"{"status":200}"#[..])
    );

    // A later chunk of a set that never began: 400.
    out.clear();
    let stray = ask(Message::PropertySet(Property {
        request_id: 12,
        header: b"",
        chunks: 3,
        chunk: 2,
        data: b"x",
    }));
    assert_eq!(responder.handle(&stray, &mut out), None);
    let Message::PropertySetReply(stray) = messages(&out)[0].1 else {
        panic!()
    };
    assert_eq!(stray.header, br#"{"status":400}"#);

    // A set that loses a chunk, or repeats one, is refused whole: no event, a NAK.
    for second in [3, 1] {
        out.clear();
        let chunk = |chunk: u16, data: &'static [u8]| {
            ask(Message::PropertySet(Property {
                request_id: 20,
                header: if chunk == 1 {
                    br#"{"resource":"Patch"}"#
                } else {
                    b""
                },
                chunks: 3,
                chunk,
                data,
            }))
        };
        assert_eq!(responder.handle(&chunk(1, b"[1,"), &mut out), None);
        if second == 1 {
            // The first chunk again starts the set over.
            assert_eq!(responder.handle(&chunk(1, b"[1,"), &mut out), None);
        }
        assert_eq!(responder.handle(&chunk(3, b"3]"), &mut out), None);
        let Message::Nak(nak) = messages(&out)[0].1 else {
            panic!("{:?}", messages(&out))
        };
        assert_eq!(
            (nak.original, nak.code, nak.details[0]),
            (0x36, status::CHUNKS_OUT_OF_SEQUENCE, 20)
        );
        // Nothing of the set is left: its missing chunk now belongs to no set.
        out.clear();
        assert_eq!(responder.handle(&chunk(2, b"2,"), &mut out), None);
        let Message::PropertySetReply(late) = messages(&out)[0].1 else {
            panic!()
        };
        assert_eq!(late.header, br#"{"status":400}"#);
    }
}

#[test]
fn subscribers_get_updates_until_they_end() {
    let me = Muid::new(0x1111);
    let host = Muid::new(0x2222);
    let mut responder = Responder::new(me, DeviceInfo::default(), &[]).with_properties(&["Patch"]);
    let ask = |command: &str, extra: &str| {
        let header = format!(r#"{{"command":"{command}"{extra}}}"#);
        let mut bytes = Vec::new();
        encode(
            Header {
                address: Address::FunctionBlock,
                version: VERSION,
                source: host,
                destination: me,
            },
            &Message::PropertySubscribe(Property {
                request_id: 5,
                header: header.as_bytes(),
                chunks: 1,
                chunk: 1,
                data: &[],
            }),
            &mut bytes,
        )
        .unwrap();
        bytes
    };
    let mut out = Vec::new();
    // Nobody subscribed: updates go nowhere.
    assert_eq!(responder.notify("Patch", b"{}", &mut out), 0);
    assert!(out.is_empty());

    // Start: a reply with the subscription's ID.
    let start = ask("start", r#","resource":"Patch""#);
    assert_eq!(responder.handle(&start, &mut out), None);
    let Message::PropertySubscribeReply(reply) = messages(&out)[0].1 else {
        panic!()
    };
    assert_eq!(reply.request_id, 5);
    assert_eq!(json::string(reply.header, "subscribeId"), Some("sub1"));
    assert_eq!(responder.subscribers("Patch"), 1);

    // An update goes to the subscriber, tagged with its ID, chunked to 512 bytes.
    out.clear();
    let data: Vec<u8> = (0..1500).map(|n| b'0' + (n % 10) as u8).collect();
    assert_eq!(responder.notify("Patch", &data, &mut out), 1);
    let updates = messages(&out);
    assert!(updates.len() >= 3);
    let mut joined = Vec::new();
    for (header, message) in &updates {
        assert_eq!(header.destination, host);
        let Message::PropertySubscribe(chunk) = message else {
            panic!()
        };
        joined.extend_from_slice(chunk.data);
    }
    let Message::PropertySubscribe(first) = updates[0].1 else {
        panic!()
    };
    assert_eq!(first.header, br#"{"command":"full","subscribeId":"sub1"}"#);
    assert_eq!(joined, data);
    for message in out.split_inclusive(|byte| *byte == 0xf7) {
        assert!(message.len() <= 512);
    }

    // End: no more updates. Ending it again, or starting an unknown resource: 404.
    out.clear();
    let end = ask("end", r#","subscribeId":"sub1""#);
    responder.handle(&end, &mut out);
    let Message::PropertySubscribeReply(ended) = messages(&out)[0].1 else {
        panic!()
    };
    assert_eq!(ended.header, br#"{"status":200}"#);
    assert_eq!(responder.subscribers("Patch"), 0);
    out.clear();
    responder.handle(&end, &mut out);
    let Message::PropertySubscribeReply(again) = messages(&out)[0].1 else {
        panic!()
    };
    assert_eq!(again.header, br#"{"status":404}"#);
    out.clear();
    let unknown = ask("start", r#","resource":"Nope""#);
    responder.handle(&unknown, &mut out);
    let Message::PropertySubscribeReply(unknown) = messages(&out)[0].1 else {
        panic!()
    };
    assert_eq!(unknown.header, br#"{"status":404}"#);
    assert_eq!(responder.notify("Patch", b"{}", &mut Vec::new()), 0);
}

#[test]
fn the_responder_holds_up_against_greedy_or_odd_peers() {
    let me = Muid::new(0x1111);
    let host = Muid::new(0x2222);
    let resources: Vec<&'static str> = vec!["A", "B", "C", "D", "E", "F", "G", "H", "I"];
    let mut responder = Responder::new(me, DeviceInfo::default(), &[]).with_properties(&resources);
    let send = |message: Message<'_>, destination: Muid| {
        let mut bytes = Vec::new();
        encode(
            Header {
                address: Address::FunctionBlock,
                version: VERSION,
                source: host,
                destination,
            },
            &message,
            &mut bytes,
        )
        .unwrap();
        bytes
    };
    let subscribe = |resource: &str, destination: Muid| {
        let header = format!(r#"{{"command":"start","resource":"{resource}"}}"#);
        send(
            Message::PropertySubscribe(Property {
                request_id: 1,
                header: header.as_bytes(),
                chunks: 1,
                chunk: 1,
                data: &[],
            }),
            destination,
        )
    };
    let reply_header = |out: &[u8]| -> Vec<u8> {
        let Message::PropertySubscribeReply(reply) = messages(out)[0].1 else {
            panic!()
        };
        reply.header.to_vec()
    };
    let mut out = Vec::new();

    // A host claiming a 1-byte SysEx limit: replies still carry real data per chunk.
    let discovery = send(
        Message::Discovery {
            device: DeviceInfo::default(),
            categories: 0,
            max_sysex: 1,
            output_path: 0,
        },
        Muid::BROADCAST,
    );
    responder.handle(&discovery, &mut out);
    out.clear();
    responder.handle(&subscribe("A", me), &mut out);
    out.clear();
    let data = vec![b'x'; 2_000];
    assert_eq!(responder.notify("A", &data, &mut out), 1);
    let chunks = messages(&out);
    assert!(chunks.len() <= 2_000 / 64 + 1, "{} chunks", chunks.len());

    // Subscribing again to the same resource keeps the ID (no new entry).
    out.clear();
    responder.handle(&subscribe("A", me), &mut out);
    assert_eq!(
        json::string(&reply_header(&out), "subscribeId"),
        Some("sub1")
    );
    assert_eq!(responder.subscribers("A"), 1);

    // One device may hold only so many subscriptions.
    for resource in &resources[1..] {
        out.clear();
        responder.handle(&subscribe(resource, me), &mut out);
    }
    assert_eq!(
        reply_header(&out),
        br#"{"status":405}"#,
        "the ninth is over the per-device cap"
    );

    // The host invalidates its MUID: its subscriptions go.
    responder.handle(
        &send(Message::InvalidateMuid { target: host }, Muid::BROADCAST),
        &mut out,
    );
    assert_eq!(responder.subscribers("A"), 0);
    assert_eq!(responder.notify("A", b"{}", &mut Vec::new()), 0);

    // Data too large for 16383 chunks: a get reply says 413 instead.
    out.clear();
    let get = send(
        Message::PropertyGet(Property {
            request_id: 2,
            header: br#"{"resource":"A"}"#,
            ..Property::default()
        }),
        me,
    );
    let Some(ResponderEvent::PropertyGet { request, .. }) = responder.handle(&get, &mut out) else {
        panic!()
    };
    let huge = vec![b'y'; 16_383 * 600];
    responder.reply_get(request, PropertyStatus::OK, &huge, &mut out);
    let reply = messages(&out);
    assert_eq!(reply.len(), 1);
    let Message::PropertyGetReply(reply) = reply[0].1 else {
        panic!()
    };
    assert_eq!(reply.header, br#"{"status":413}"#);
}

#[test]
fn a_property_too_long_for_its_length_field_is_refused() {
    let header = Header {
        address: Address::FunctionBlock,
        version: VERSION,
        source: Muid::new(1),
        destination: Muid::new(2),
    };
    let data = vec![b'a'; 16_384];
    let property = Property {
        request_id: 1,
        header: b"{}",
        chunks: 1,
        chunk: 1,
        data: &data,
    };
    let mut bytes = vec![0x42];
    assert_eq!(
        encode(header, &Message::PropertySet(property), &mut bytes),
        Err(TooLong)
    );
    assert_eq!(bytes, [0x42], "nothing written");
    // The largest that fits goes out and reads back whole.
    let property = Property {
        data: &data[..16_383],
        ..property
    };
    bytes.clear();
    encode(header, &Message::PropertySet(property), &mut bytes).unwrap();
    assert_eq!(parse(&bytes), Ok((header, Message::PropertySet(property))));
}

mod broadcast;
mod damaged;
mod device_info;
