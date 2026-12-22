//! MIDI-CI 1.2 message layouts byte for byte, the responder's process inquiry, profile
//! details and endpoint answers, and an initiator talking to a responder through SysEx.

use super::*;
use crate::state::{MidiState, Protocol, Reported, report};

const ME: Muid = Muid::new(0x0123_4567);
const YOU: Muid = Muid::new(0x0765_4321);
/// ME and YOU, 7 bits at a time, low byte first.
const ME_BYTES: [u8; 4] = [0x67, 0x0a, 0x0d, 0x09];
const YOU_BYTES: [u8; 4] = [0x21, 0x06, 0x15, 0x3b];
const PROFILE: Profile = [0x7e, 0x40, 0x01, 0x01, 0x00];

fn device(model: u16) -> DeviceInfo {
    DeviceInfo {
        manufacturer: [0x00, 0x21, 0x09],
        family: 300,
        model,
        revision: [1, 0, 0, 0],
    }
}

fn bytes(address: Address, message: Message<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    encode(
        Header {
            address,
            version: VERSION,
            source: ME,
            destination: YOU,
        },
        &message,
        &mut out,
    )
    .unwrap();
    out
}

/// F0 7E <address> 0D <kind> 02 <ME> <YOU> <body> F7, as the specification's tables lay
/// it out.
fn spec(address: u8, kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0xf0, 0x7e, address, 0x0d, kind, 0x02];
    out.extend(ME_BYTES);
    out.extend(YOU_BYTES);
    out.extend(body);
    out.push(0xf7);
    out
}

#[test]
fn new_messages_have_the_spec_layout() {
    assert_eq!(Muid::new(u28(&ME_BYTES)), ME);
    assert_eq!(Muid::new(u28(&YOU_BYTES)), YOU);
    let fb = Address::FunctionBlock;
    // Tables 40–46: process inquiry.
    assert_eq!(bytes(fb, Message::ProcessInquiry), spec(0x7f, 0x40, &[]));
    assert_eq!(
        bytes(fb, Message::ProcessInquiryReply { features: 1 }),
        spec(0x7f, 0x41, &[0x01])
    );
    let asked = ReportSelection {
        data_control: report::NON_DEFAULT,
        system: report::SONG_POSITION,
        channel_controllers: report::CONTROL_CHANGE | report::PROGRAM_CHANGE,
        notes: report::NOTES,
    };
    // Message data control, system bitmap, reserved, channel controllers, note data.
    assert_eq!(
        bytes(Address::Channel(2), Message::MidiReport(asked)),
        spec(0x02, 0x42, &[0x01, 0x02, 0x00, 0x12, 0x01])
    );
    // The reply has the same bitmaps and no message data control (table 45 has none).
    assert_eq!(
        bytes(Address::Channel(2), Message::MidiReportReply(asked)),
        spec(0x02, 0x43, &[0x02, 0x00, 0x12, 0x01])
    );
    assert_eq!(bytes(fb, Message::MidiReportEnd), spec(0x7f, 0x44, &[]));
    // Tables 9 and 11: endpoint.
    assert_eq!(
        bytes(fb, Message::EndpointInquiry { status: 0 }),
        spec(0x7f, 0x72, &[0x00])
    );
    assert_eq!(
        bytes(
            fb,
            Message::EndpointReply {
                status: 0,
                data: b"AB"
            }
        ),
        spec(0x7f, 0x73, &[0x00, 0x02, 0x00, b'A', b'B'])
    );
    // Tables 20–23 and 28: profile added, removed, details, specific data.
    let mut body = PROFILE.to_vec();
    assert_eq!(
        bytes(fb, Message::ProfileAdded { profile: PROFILE }),
        spec(0x7f, 0x26, &body)
    );
    assert_eq!(
        bytes(fb, Message::ProfileRemoved { profile: PROFILE }),
        spec(0x7f, 0x27, &body)
    );
    body.push(0x40);
    assert_eq!(
        bytes(
            fb,
            Message::ProfileDetails {
                profile: PROFILE,
                target: 0x40
            }
        ),
        spec(0x7f, 0x28, &body)
    );
    body.extend([0x01, 0x00, 0x05]);
    assert_eq!(
        bytes(
            fb,
            Message::ProfileDetailsReply {
                profile: PROFILE,
                target: 0x40,
                data: &[5]
            }
        ),
        spec(0x7f, 0x29, &body)
    );
    let mut body = PROFILE.to_vec();
    body.extend([0x03, 0x00, 0x00, 0x00, 1, 2, 3]); // 28-bit length
    assert_eq!(
        bytes(
            fb,
            Message::ProfileSpecificData {
                profile: PROFILE,
                data: &[1, 2, 3]
            }
        ),
        spec(0x7f, 0x2f, &body)
    );
    // Table 15/16: a NAK with its v2 fields; "profile not supported" is 0x04.
    let mut body = vec![0x22, 0x04, 0x00];
    body.extend(PROFILE);
    body.extend([0x00, 0x00]);
    assert_eq!(
        bytes(
            fb,
            Message::Nak(Status {
                original: 0x22,
                code: status::PROFILE_NOT_SUPPORTED_ON_TARGET,
                data: 0,
                details: PROFILE,
                text: &[],
            })
        ),
        spec(0x7f, 0x7f, &body)
    );
    assert_eq!(
        (status::TERMINATE, status::MALFORMED, status::BUSY),
        (0x20, 0x41, 0x43)
    );
}

#[test]
fn split_finds_each_message() {
    let mut out = bytes(Address::FunctionBlock, Message::ProcessInquiry);
    out.push(0x90); // stray byte between messages
    out.extend(bytes(Address::FunctionBlock, Message::MidiReportEnd));
    out.extend([0xf0, 0x7e]); // unterminated
    let all: Vec<&[u8]> = split(&out).collect();
    assert_eq!(all.len(), 2);
    assert!(matches!(parse(all[1]), Ok((_, Message::MidiReportEnd))));
}

/// What a responder (YOU) sends back for one message from ME.
fn ask_responder(responder: &mut Responder, address: Address, message: Message<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    let request = bytes(address, message);
    responder.handle(&request, &mut out);
    out
}

fn responder() -> Responder {
    let mut swapped = Responder::new(YOU, device(1), &[PROFILE])
        .with_process_inquiry(Protocol::Midi1)
        .with_product_instance_id("SN-42\u{e9}");
    // Discovery from ME, so the responder knows us.
    let mut out = Vec::new();
    let discovery = bytes(
        Address::FunctionBlock,
        Message::Discovery {
            device: device(2),
            categories: 0,
            max_sysex: 512,
            output_path: 0,
        },
    );
    swapped.handle(&discovery, &mut out);
    let (_, reply) = parse(&out).unwrap();
    let Message::DiscoveryReply { categories, .. } = reply else {
        panic!("{reply:?}");
    };
    assert_eq!(
        categories,
        category::PROFILE_CONFIGURATION | category::PROCESS_INQUIRY
    );
    swapped
}

#[test]
fn the_responder_reports_its_midi_state() {
    let mut responder = responder();
    let out = ask_responder(
        &mut responder,
        Address::FunctionBlock,
        Message::ProcessInquiry,
    );
    assert_eq!(
        parse(&out).unwrap().1,
        Message::ProcessInquiryReply {
            features: process::MIDI_MESSAGE_REPORT
        }
    );

    let mut state = MidiState::new(0);
    state.feed_midi1([0x91, 60, 100]);
    state.feed_midi1([0xb1, 74, 20]);
    state.feed_midi1([0xf3, 3, 0]);
    let asked = ReportSelection {
        data_control: report::NON_DEFAULT,
        system: 0x07,
        channel_controllers: 0x3f,
        notes: 0x1f,
    };
    let request = bytes(Address::Channel(1), Message::MidiReport(asked));
    let mut out = Vec::new();
    let Some(ResponderEvent::MidiReport(report)) = responder.handle(&request, &mut out) else {
        panic!("no report event");
    };
    assert!(out.is_empty(), "the reply goes out with the report");
    let mut count = 0;
    nova_alloc_check::assert_no_alloc(|| {
        responder.midi_report(report, &state, |_| count += 1);
    });
    let mut sent = Vec::new();
    responder.midi_report(report, &state, |item| match item {
        ReportOut::SysEx(bytes) => sent.push(Err(bytes.to_vec())),
        ReportOut::Midi(message) => sent.push(Ok(message)),
    });
    assert_eq!(count, sent.len());
    // A reply naming what it can send on channel 2 (no system messages for a channel
    // request, no per-note bend or controllers in MIDI 1.0), the state, the end.
    let mut reply = vec![0xf0, 0x7e, 0x01, 0x0d, 0x43, 0x02];
    reply.extend(YOU_BYTES);
    reply.extend(ME_BYTES);
    reply.extend([0x00, 0x00, 0x3f, 0x03, 0xf7]);
    let mut end = vec![0xf0, 0x7e, 0x01, 0x0d, 0x44, 0x02];
    end.extend(YOU_BYTES);
    end.extend(ME_BYTES);
    end.push(0xf7);
    assert_eq!(
        sent,
        vec![
            Err(reply),
            Ok(Reported::Midi1([0xb1, 74, 20])),
            Ok(Reported::Midi1([0x91, 60, 100])),
            Ok(Reported::Midi1([0x81, 60, 0])),
            Err(end),
        ]
    );
    // Broadcast report requests are ignored; a responder without process inquiry NAKs.
    let mut out = Vec::new();
    let mut broadcast = request.clone();
    broadcast[10..14].copy_from_slice(&[0x7f; 4]);
    assert_eq!(responder.handle(&broadcast, &mut out), None);
    let mut plain = Responder::new(YOU, device(1), &[]);
    plain.handle(&request, &mut out);
    assert!(matches!(
        parse(&out),
        Ok((
            _,
            Message::Nak(Status {
                original: 0x42,
                code: status::NOT_SUPPORTED,
                ..
            })
        ))
    ));
}

#[test]
fn the_responder_answers_profile_details_endpoint_and_profile_changes() {
    let mut responder = responder();
    // Endpoint: the product instance ID, printable ASCII only.
    let out = ask_responder(
        &mut responder,
        Address::FunctionBlock,
        Message::EndpointInquiry { status: 0 },
    );
    assert_eq!(
        parse(&out).unwrap().1,
        Message::EndpointReply {
            status: 0,
            data: b"SN-42"
        }
    );
    let out = ask_responder(
        &mut responder,
        Address::FunctionBlock,
        Message::EndpointInquiry { status: 5 },
    );
    assert!(matches!(
        parse(&out).unwrap().1,
        Message::Nak(Status { original: 0x72, .. })
    ));

    // Profile details: an event for an offered profile, NAK 0x04 for another.
    let mut out = Vec::new();
    let request = bytes(
        Address::Channel(0),
        Message::ProfileDetails {
            profile: PROFILE,
            target: 0x41,
        },
    );
    let Some(ResponderEvent::ProfileDetails {
        request: details,
        target: 0x41,
        ..
    }) = responder.handle(&request, &mut out)
    else {
        panic!("no details event");
    };
    responder.reply_profile_details(details, &[7, 8], &mut out);
    assert_eq!(
        parse(&out).unwrap(),
        (
            Header {
                address: Address::Channel(0),
                version: VERSION,
                source: YOU,
                destination: ME
            },
            Message::ProfileDetailsReply {
                profile: PROFILE,
                target: 0x41,
                data: &[7, 8]
            }
        )
    );
    let other = [0x7e, 0x41, 0, 0, 0];
    let out = ask_responder(
        &mut responder,
        Address::Channel(0),
        Message::ProfileDetails {
            profile: other,
            target: 0,
        },
    );
    assert!(matches!(
        parse(&out).unwrap().1,
        Message::Nak(Status { original: 0x28, code: 0x04, details, .. }) if details == other
    ));

    // An unknown inquiry sent to it alone is NAKed; an unknown reply is not.
    let out = ask_responder(
        &mut responder,
        Address::FunctionBlock,
        Message::Other {
            kind: 0x50,
            body: &[],
        },
    );
    assert!(matches!(
        parse(&out).unwrap().1,
        Message::Nak(Status {
            original: 0x50,
            code: 0x01,
            ..
        })
    ));
    let out = ask_responder(
        &mut responder,
        Address::FunctionBlock,
        Message::ProcessInquiryReply { features: 1 },
    );
    assert!(out.is_empty());

    // Switch the profile on, then remove it: disabled report, then removed report.
    ask_responder(
        &mut responder,
        Address::Channel(0),
        Message::ProfileOn {
            profile: PROFILE,
            channels: 1,
        },
    );
    let mut out = Vec::new();
    responder.remove_profile(PROFILE, Address::Channel(0), &mut out);
    let sent: Vec<_> = split(&out).map(|m| parse(m).unwrap()).collect();
    assert!(matches!(
        sent[0].1,
        Message::ProfileDisabled {
            profile: PROFILE,
            ..
        }
    ));
    assert_eq!(sent[1].1, Message::ProfileRemoved { profile: PROFILE });
    assert!(
        sent.iter()
            .all(|(header, _)| header.destination.is_broadcast())
    );
    out.clear();
    responder.add_profile(PROFILE, Address::Channel(0), &mut out);
    assert_eq!(
        parse(&out).unwrap().1,
        Message::ProfileAdded { profile: PROFILE }
    );
    assert!(!responder.is_enabled(PROFILE));
}

/// An initiator (ME) and a responder (YOU) wired back to back: every message one writes
/// is split and handed to the other.
struct Link {
    initiator: Initiator,
    responder: Responder,
    state: MidiState,
    /// What the initiator heard: a short description of each event.
    heard: Vec<String>,
    /// The MIDI messages of reports, as the initiator's mirror state received them.
    mirror: MidiState,
}

impl Link {
    fn new(max_sysex: u32) -> Self {
        Self {
            initiator: Initiator::new(ME, device(2), category::PROPERTY_EXCHANGE)
                .with_max_sysex(max_sysex),
            responder: Responder::new(YOU, device(1), &[PROFILE])
                .with_properties(&["Patch", "Meter"])
                .with_process_inquiry(Protocol::Midi1)
                .with_product_instance_id("SN-42"),
            state: MidiState::new(0),
            heard: Vec::new(),
            mirror: MidiState::new(0),
        }
    }

    /// Delivers the initiator's output to the responder, and the replies back, until
    /// both are quiet. The responder's plugin side answers gets with `"{resource}!"`
    /// repeated (long, so it chunks) and applies sets.
    fn run(&mut self, mut to_responder: Vec<u8>) {
        while !to_responder.is_empty() {
            let mut to_initiator = Vec::new();
            for message in split(&to_responder).map(<[u8]>::to_vec).collect::<Vec<_>>() {
                match self.responder.handle(&message, &mut to_initiator) {
                    Some(ResponderEvent::PropertyGet { request, resource }) => {
                        let data = format!("\"{}\"", format!("{resource}!").repeat(200));
                        self.responder.reply_get(
                            request,
                            PropertyStatus::OK,
                            data.as_bytes(),
                            &mut to_initiator,
                        );
                    }
                    Some(ResponderEvent::PropertySet {
                        request,
                        resource,
                        data,
                    }) => {
                        self.heard.push(format!("set {resource} {}", data.len()));
                        self.responder
                            .reply_set(request, PropertyStatus::OK, &mut to_initiator);
                    }
                    Some(ResponderEvent::MidiReport(request)) => {
                        let mirror = &mut self.mirror;
                        let mut sysex = Vec::new();
                        self.responder
                            .midi_report(request, &self.state, |item| match item {
                                ReportOut::SysEx(bytes) => sysex.push(bytes.to_vec()),
                                ReportOut::Midi(Reported::Midi1(bytes)) => mirror.feed_midi1(bytes),
                                ReportOut::Midi(Reported::Ump(words)) => mirror.feed_ump(&words),
                            });
                        for bytes in sysex {
                            to_initiator.extend(bytes);
                        }
                    }
                    _ => {}
                }
            }
            to_responder = Vec::new();
            for message in split(&to_initiator).map(<[u8]>::to_vec).collect::<Vec<_>>() {
                if let Some(event) = self.initiator.handle(&message, &mut to_responder) {
                    let line = describe(&event);
                    self.heard.push(line);
                }
            }
        }
    }

    fn send(&mut self, f: impl FnOnce(&mut Initiator, &mut Vec<u8>)) {
        let mut out = Vec::new();
        f(&mut self.initiator, &mut out);
        self.run(out);
    }

    fn take(&mut self) -> Vec<String> {
        std::mem::take(&mut self.heard)
    }
}

fn describe(event: &InitiatorEvent<'_>) -> String {
    match event {
        InitiatorEvent::Discovered { .. } => "discovered".into(),
        InitiatorEvent::Profiles {
            enabled, disabled, ..
        } => {
            format!("profiles {} on {} off", enabled.len(), disabled.len())
        }
        InitiatorEvent::ProfileChanged { enabled, .. } => format!("profile {enabled:?}"),
        InitiatorEvent::PropertyCapabilities { simultaneous, .. } => {
            format!("capabilities {simultaneous}")
        }
        InitiatorEvent::GetReply(reply) => format!(
            "get {} {} {} {}",
            reply.request_id,
            reply.resource,
            reply.status,
            reply.data.len()
        ),
        InitiatorEvent::SetReply { status, .. } => format!("set reply {status}"),
        InitiatorEvent::Subscribed {
            status,
            subscribe_id,
            ..
        } => {
            format!("subscribed {status} {subscribe_id:?}")
        }
        InitiatorEvent::SubscriptionUpdate {
            resource,
            command,
            data,
            ..
        } => {
            format!(
                "update {resource} {command} {}",
                String::from_utf8_lossy(data)
            )
        }
        InitiatorEvent::SubscriptionEnded { resource, .. } => format!("ended {resource}"),
        InitiatorEvent::ProcessCapabilities { features, .. } => format!("process {features}"),
        InitiatorEvent::MidiReportBegin { selection, .. } => format!(
            "report {:x} {:x} {:x}",
            selection.system, selection.channel_controllers, selection.notes
        ),
        InitiatorEvent::MidiReportEnd { .. } => "report end".into(),
        InitiatorEvent::Endpoint { data, .. } => {
            format!("endpoint {}", String::from_utf8_lossy(data))
        }
        InitiatorEvent::Nak { status, .. } => {
            format!("nak {:x} {:x}", status.original, status.code)
        }
        other => format!("{other:?}"),
    }
}

#[test]
fn an_initiator_discovers_a_responder_and_uses_everything_it_offers() {
    let mut link = Link::new(256);
    link.send(|initiator, out| initiator.discover(out));
    assert_eq!(link.take(), ["discovered"]);
    let peer = link.initiator.peer(YOU).unwrap();
    assert_eq!(peer.device, device(1));
    assert_eq!(peer.max_sysex, 4096);
    assert!(peer.categories & category::PROPERTY_EXCHANGE != 0);

    // Profiles: listed, switched on, cached.
    link.send(|i, out| i.inquire_profiles(YOU, Address::Channel(0), out));
    assert_eq!(link.take(), ["profiles 0 on 1 off"]);
    assert_eq!(
        link.initiator
            .peer(YOU)
            .unwrap()
            .profile(Address::Channel(0), PROFILE),
        Some(false)
    );
    link.send(|i, out| i.set_profile(YOU, Address::Channel(0), PROFILE, true, 0, out));
    assert_eq!(link.take(), ["profile Some(true)"]);
    assert_eq!(
        link.initiator
            .peer(YOU)
            .unwrap()
            .profile(Address::Channel(0), PROFILE),
        Some(true)
    );
    link.send(|i, out| i.set_profile(YOU, Address::Channel(0), [0x7e, 9, 9, 9, 9], true, 0, out));
    assert_eq!(link.take(), ["nak 22 4"]);

    // Property exchange: capabilities, the built-in resources (cached), a plugin
    // resource whose reply is chunked to the initiator's 256-byte limit.
    link.send(|i, out| i.inquire_property_capabilities(YOU, out));
    assert_eq!(link.take(), ["capabilities 1"]);
    link.send(|i, out| {
        i.get(YOU, "ResourceList", out).unwrap();
    });
    let heard = link.take();
    assert!(heard[0].starts_with("get 1 ResourceList 200"), "{heard:?}");
    let peer = link.initiator.peer(YOU).unwrap();
    assert_eq!(
        peer.resource_list,
        br#"[{"resource":"DeviceInfo"},{"resource":"Patch"},{"resource":"Meter"}]"#
    );
    link.send(|i, out| {
        i.get(YOU, "DeviceInfo", out).unwrap();
    });
    link.take();
    assert!(
        link.initiator
            .peer(YOU)
            .unwrap()
            .device_info
            .starts_with(b"{\"manufacturerId\":[0,33,9]")
    );
    link.send(|i, out| {
        i.get(YOU, "Patch", out).unwrap();
    });
    assert_eq!(link.take(), ["get 3 Patch 200 1202"]);
    link.send(|i, out| {
        i.get(YOU, "Nothing", out).unwrap();
    });
    assert_eq!(link.take(), ["get 4 Nothing 404 0"]);

    // A set larger than the responder's 4096-byte messages goes in chunks and arrives
    // whole.
    let data = format!("\"{}\"", "x".repeat(9000));
    link.send(|i, out| {
        i.set(YOU, "Patch", data.as_bytes(), out).unwrap();
        assert!(split(out).count() >= 3, "chunked");
    });
    assert_eq!(link.take(), ["set Patch 9002", "set reply 200"]);

    // Subscribe, hear an update (answered, so the responder keeps the subscription),
    // unsubscribe.
    link.send(|i, out| {
        i.subscribe(YOU, "Meter", out).unwrap();
    });
    assert_eq!(link.take(), ["subscribed 200 Some(\"sub1\")"]);
    assert_eq!(
        link.initiator.subscriptions(YOU).collect::<Vec<_>>(),
        [("Meter", "sub1")]
    );
    let mut out = Vec::new();
    assert_eq!(link.responder.notify("Meter", b"[0.5]", &mut out), 1);
    link.heard.clear();
    let mut answers = Vec::new();
    for message in split(&out).map(<[u8]>::to_vec).collect::<Vec<_>>() {
        if let Some(event) = link.initiator.handle(&message, &mut answers) {
            link.heard.push(describe(&event));
        }
    }
    assert_eq!(link.take(), ["update Meter full [0.5]"]);
    assert!(matches!(
        parse(&answers),
        Ok((
            _,
            Message::PropertySubscribeReply(Property {
                header: b"{\"status\":200}",
                ..
            })
        ))
    ));
    link.send(|i, out| assert!(i.unsubscribe(YOU, "Meter", out)));
    assert_eq!(link.responder.subscribers("Meter"), 0);
    assert_eq!(link.initiator.subscriptions(YOU).count(), 0);

    // Process inquiry: the report's messages rebuild the responder's state.
    link.state.feed_midi1([0x90, 62, 90]);
    link.state.feed_midi1([0xb3, 1, 64]);
    link.state.feed_midi1([0xe3, 0, 0x60]);
    link.send(|i, out| i.inquire_process(YOU, out));
    assert_eq!(link.take(), ["process 1"]);
    let selection = ReportSelection {
        data_control: report::NON_DEFAULT,
        system: 0,
        channel_controllers: report::PITCH_BEND | report::CONTROL_CHANGE,
        notes: report::NOTES,
    };
    link.send(|i, out| i.request_midi_report(YOU, Address::FunctionBlock, selection, out));
    assert_eq!(link.take(), ["report 0 3 1", "report end"]);
    assert_eq!(link.mirror.controller(3, 1), link.state.controller(3, 1));
    assert_eq!(link.mirror.pitch_bend(3), link.state.pitch_bend(3));
    // The report ends every note it lists: the mirror heard the note and its note off.
    assert_eq!(link.mirror.note_velocity(0, 62), None);

    // Endpoint.
    link.send(|i, out| i.inquire_endpoint(YOU, out));
    assert_eq!(link.take(), ["endpoint SN-42"]);
    assert_eq!(
        link.initiator
            .peer(YOU)
            .unwrap()
            .product_instance_id
            .as_deref(),
        Some("SN-42")
    );
}

#[test]
fn the_initiator_limits_requests_and_survives_aborts_naks_and_lost_peers() {
    let mut link = Link::new(4096);
    link.send(|i, out| i.discover(out));
    link.send(|i, out| i.inquire_property_capabilities(YOU, out));
    link.take();
    // The responder takes one request at once: a second waits for the first.
    let mut out = Vec::new();
    let first = link.initiator.get(YOU, "Patch", &mut out).unwrap();
    assert_eq!(link.initiator.get(YOU, "Meter", &mut out), None);
    assert_eq!(link.initiator.requests_in_flight(YOU), 1);
    // Aborting sends a notify (status 144) and frees the slot.
    out.clear();
    assert!(link.initiator.abort(YOU, first, &mut out));
    assert!(matches!(
        parse(&out),
        Ok((
            _,
            Message::PropertyNotify(Property {
                header: b"{\"status\":144}",
                ..
            })
        ))
    ));
    assert!(!link.initiator.abort(YOU, first, &mut out));
    assert_eq!(link.initiator.requests_in_flight(YOU), 0);

    // A NAK of a property request (its request ID in the details) frees its slot.
    let mut out = Vec::new();
    let request = link.initiator.get(YOU, "Patch", &mut out).unwrap();
    let mut nak = Vec::new();
    encode(
        Header {
            address: Address::FunctionBlock,
            version: VERSION,
            source: YOU,
            destination: ME,
        },
        &Message::Nak(Status {
            original: 0x34,
            code: status::BUSY,
            details: [request, 0, 0, 0, 0],
            ..Status::default()
        }),
        &mut nak,
    )
    .unwrap();
    assert!(matches!(
        link.initiator.handle(&nak, &mut out),
        Some(InitiatorEvent::Nak { .. })
    ));
    assert_eq!(link.initiator.requests_in_flight(YOU), 0);

    // Another device with our MUID is a collision; a new MUID rediscovers.
    let mut echo = Vec::new();
    encode(
        Header {
            address: Address::FunctionBlock,
            version: VERSION,
            source: ME,
            destination: Muid::BROADCAST,
        },
        &Message::Discovery {
            device: device(9),
            categories: 0,
            max_sysex: 512,
            output_path: 0,
        },
        &mut echo,
    )
    .unwrap();
    assert_eq!(
        link.initiator.handle(&echo, &mut out),
        Some(InitiatorEvent::MuidCollision)
    );
    // Our own discovery echoed back is not.
    out.clear();
    link.initiator.discover(&mut out);
    let own = out.clone();
    assert_eq!(link.initiator.handle(&own, &mut out), None);

    // An invalidated peer is forgotten with its requests.
    link.initiator.get(YOU, "Patch", &mut out).unwrap();
    let mut gone = Vec::new();
    encode(
        Header {
            address: Address::FunctionBlock,
            version: VERSION,
            source: Muid::new(5),
            destination: Muid::BROADCAST,
        },
        &Message::InvalidateMuid { target: YOU },
        &mut gone,
    )
    .unwrap();
    assert_eq!(
        link.initiator.handle(&gone, &mut out),
        Some(InitiatorEvent::PeerLost { muid: YOU })
    );
    assert!(link.initiator.peer(YOU).is_none());
    assert_eq!(link.initiator.requests_in_flight(YOU), 0);

    let mut out = Vec::new();
    link.initiator.set_muid(Muid::new(0x777), &mut out);
    let sent: Vec<_> = split(&out).map(|m| parse(m).unwrap().1).collect();
    assert!(matches!(sent[0], Message::InvalidateMuid { target: ME }));
    assert!(matches!(sent[1], Message::Discovery { .. }));
    assert_eq!(link.initiator.muid(), Muid::new(0x777));
}

#[test]
fn a_reply_past_the_property_limit_reports_413() {
    let mut link = Link::new(4096);
    link.initiator = Initiator::new(ME, device(2), 0).with_property_limit(100);
    link.send(|i, out| i.discover(out));
    link.take();
    link.send(|i, out| {
        i.get(YOU, "Patch", out).unwrap();
    });
    assert_eq!(link.take(), ["get 1 Patch 413 0"]);
}

/// A message from the responder (YOU) to the initiator (ME).
fn from_you(address: Address, message: Message<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    encode(
        Header {
            address,
            version: VERSION,
            source: YOU,
            destination: ME,
        },
        &message,
        &mut out,
    )
    .unwrap();
    out
}

#[test]
fn a_peer_cannot_starve_the_initiator_with_unfinished_updates_or_endless_profiles() {
    let mut link = Link::new(256);
    link.send(|initiator, out| initiator.discover(out));
    link.send(|i, out| {
        i.subscribe(YOU, "Meter", out).unwrap();
    });
    assert_eq!(link.take(), ["discovered", "subscribed 200 Some(\"sub1\")"]);

    // First chunks of updates that never finish, under many request IDs.
    let mut answers = Vec::new();
    for request_id in 0..40u8 {
        let message = from_you(
            Address::FunctionBlock,
            Message::PropertySubscribe(Property {
                request_id,
                header: br#"{"command":"partial","subscribeId":"sub1"}"#,
                chunks: 2,
                chunk: 1,
                data: b"[0.",
            }),
        );
        assert!(link.initiator.handle(&message, &mut answers).is_none());
    }
    // The initiator's own requests still get slots.
    link.send(|i, out| {
        i.get(YOU, "ResourceList", out).unwrap();
    });
    assert!(link.take()[0].starts_with("get"));

    // Profiles past the per-peer limit are ignored, not stored.
    for n in 0..1000u32 {
        let profile = [
            0x7e,
            (n >> 14) as u8 & 0x7f,
            (n >> 7) as u8 & 0x7f,
            n as u8 & 0x7f,
            1,
        ];
        let message = from_you(Address::Channel(0), Message::ProfileAdded { profile });
        let _ = link.initiator.handle(&message, &mut answers);
    }
    let peer = link.initiator.peer(YOU).unwrap();
    assert_eq!(
        peer.profile(Address::Channel(0), [0x7e, 0, 0, 0, 1]),
        Some(false)
    );
    assert_eq!(
        peer.profile(Address::Channel(0), [0x7e, 0, 7, 0x67, 1]),
        None
    );
}

mod chunks;
mod roles;
mod subscriptions;
