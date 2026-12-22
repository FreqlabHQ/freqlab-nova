//! Requests sent to the broadcast MUID: which the responder serves.

use super::*;

const ME: Muid = Muid::new(0x1000);
const HOST: Muid = Muid::new(0x2000);
const MPE: Profile = [0x7e, 0x31, 0x00, 0x01, 0x01];

/// `message` from HOST to `destination`.
fn from_host(message: Message<'_>, destination: Muid) -> Vec<u8> {
    let mut bytes = Vec::new();
    encode(
        Header {
            address: Address::FunctionBlock,
            version: VERSION,
            source: HOST,
            destination,
        },
        &message,
        &mut bytes,
    )
    .unwrap();
    bytes
}

fn property(header: &[u8]) -> Property<'_> {
    Property {
        request_id: 1,
        header,
        chunks: 1,
        chunk: 1,
        data: b"1",
    }
}

#[test]
fn broadcast_requests_that_change_something_are_ignored() {
    let mut responder = Responder::new(ME, DeviceInfo::default(), &[MPE])
        .with_properties(&["Patch"])
        .with_process_inquiry(crate::state::Protocol::Midi1);
    let on = Message::ProfileOn {
        profile: MPE,
        channels: 0,
    };
    let requests = [
        on,
        Message::PropertyCapabilities {
            simultaneous: 1,
            major: 0,
            minor: 2,
        },
        Message::PropertyGet(property(br#"{"resource":"Patch"}"#)),
        Message::PropertySet(property(br#"{"resource":"Patch"}"#)),
        Message::PropertySubscribe(property(br#"{"command":"start","resource":"Patch"}"#)),
    ];
    let mut out = Vec::new();
    for request in &requests {
        let broadcast = from_host(*request, Muid::BROADCAST);
        assert_eq!(responder.handle(&broadcast, &mut out), None, "{request:?}");
        assert!(out.is_empty(), "{request:?}");
    }
    assert!(!responder.is_enabled(MPE));
    assert_eq!(responder.subscribers("Patch"), 0);

    // The same requests addressed to the responder are served.
    assert_eq!(
        responder.handle(&from_host(on, ME), &mut out),
        Some(ResponderEvent::ProfileChanged {
            profile: MPE,
            enabled: true
        })
    );
    responder.handle(&from_host(requests[4], ME), &mut out);
    assert_eq!(responder.subscribers("Patch"), 1);

    // Switching the profile off by broadcast doesn't work either.
    out.clear();
    let off = from_host(Message::ProfileOff { profile: MPE }, Muid::BROADCAST);
    assert_eq!(responder.handle(&off, &mut out), None);
    assert!(out.is_empty());
    assert!(responder.is_enabled(MPE));
}

#[test]
fn broadcast_inquiries_that_change_nothing_are_answered() {
    let mut responder = Responder::new(ME, DeviceInfo::default(), &[MPE])
        .with_process_inquiry(crate::state::Protocol::Midi1);
    let mut out = Vec::new();
    responder.handle(
        &from_host(Message::ProfileInquiry, Muid::BROADCAST),
        &mut out,
    );
    responder.handle(
        &from_host(Message::ProcessInquiry, Muid::BROADCAST),
        &mut out,
    );
    let replies = messages(&out);
    assert_eq!(replies.len(), 2);
    assert!(
        replies
            .iter()
            .all(|(header, _)| (header.source, header.destination) == (ME, HOST))
    );
    assert!(matches!(replies[0].1, Message::ProfileInquiryReply { .. }));
    assert!(matches!(
        replies[1].1,
        Message::ProcessInquiryReply { features: 1 }
    ));
}
