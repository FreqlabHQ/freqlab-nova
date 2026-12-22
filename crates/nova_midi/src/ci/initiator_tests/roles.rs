//! Devices that run a responder and an initiator under one MUID, subscribed to each other.

use super::*;

/// Both sides of one device.
struct Device {
    responder: Responder,
    initiator: Initiator,
}

impl Device {
    /// A device offering `resource`.
    fn new(muid: Muid, resource: &'static str) -> Self {
        Self {
            responder: Responder::new(muid, device(1), &[]).with_properties(&[resource]),
            initiator: Initiator::new(muid, device(1), category::PROPERTY_EXCHANGE),
        }
    }

    /// Delivers every message in `bytes`: what the device answers, and what its initiator
    /// reported.
    fn deliver(&mut self, bytes: &[u8]) -> (Vec<u8>, Vec<String>) {
        let mut out = Vec::new();
        let mut heard = Vec::new();
        for message in split(bytes) {
            let events = handle_both(&mut self.responder, &mut self.initiator, message, &mut out);
            heard.extend(events.initiator.map(|event| describe(&event)));
        }
        (out, heard)
    }

    /// Subscribes to `resource` of `other`, which answers.
    fn subscribe_to(&mut self, other: &mut Device, resource: &str) {
        let mut request = Vec::new();
        self.initiator
            .subscribe(other.responder.muid(), resource, &mut request)
            .unwrap();
        let (reply, _) = other.deliver(&request);
        let (nothing, heard) = self.deliver(&reply);
        assert!(nothing.is_empty());
        assert_eq!(heard, ["subscribed 200 Some(\"sub1\")"]);
    }
}

/// The subscription replies in `bytes`: each one's request ID, header and chunk numbers.
fn subscription_replies(bytes: &[u8]) -> Vec<(u8, String, u16, u16)> {
    split(bytes)
        .map(|message| match parse(message).unwrap().1 {
            Message::PropertySubscribeReply(property) => (
                property.request_id,
                String::from_utf8_lossy(property.header).into_owned(),
                property.chunks,
                property.chunk,
            ),
            other => panic!("{other:?}"),
        })
        .collect()
}

/// A subscription `end` for `subscribe_id` from ME to YOU, under request ID 9.
fn end_from_me(subscribe_id: &str) -> Vec<u8> {
    let header = format!(r#"{{"command":"end","subscribeId":"{subscribe_id}"}}"#);
    bytes(
        Address::FunctionBlock,
        Message::PropertySubscribe(Property {
            request_id: 9,
            header: header.as_bytes(),
            chunks: 1,
            chunk: 1,
            data: &[],
        }),
    )
}

#[test]
fn an_unsubscribe_ends_one_subscription_when_both_devices_hold_the_same_id() {
    let mut a = Device::new(ME, "RA");
    let mut b = Device::new(YOU, "RB");
    // Each responder numbers its subscriptions from 1, so both directions are "sub1".
    a.subscribe_to(&mut b, "RB");
    b.subscribe_to(&mut a, "RA");

    let mut request = Vec::new();
    assert!(a.initiator.unsubscribe(YOU, "RB", &mut request));
    let (reply, heard) = b.deliver(&request);

    // B's responder ended A's subscription and answered once; B's own subscription to A,
    // under the same ID, stands.
    let request_id = match parse(&request).unwrap().1 {
        Message::PropertySubscribe(property) => property.request_id,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        subscription_replies(&reply),
        [(request_id, r#"{"status":200}"#.to_string(), 1, 1)]
    );
    assert_eq!(heard, [""; 0]);
    assert_eq!(b.responder.subscribers("RB"), 0);
    assert_eq!(
        b.initiator.subscriptions(ME).collect::<Vec<_>>(),
        [("RA", "sub1")]
    );

    let (nothing, heard) = a.deliver(&reply);
    assert!(nothing.is_empty());
    assert_eq!(heard, [""; 0]);
    assert_eq!(a.responder.subscribers("RA"), 1);
    assert_eq!(a.initiator.subscriptions(YOU).count(), 0);
}

#[test]
fn a_device_ending_a_subscription_it_gave_reaches_the_initiator_alone() {
    let mut b = Device::new(YOU, "RB");
    // ME gave B a subscription under an ID B's responder never issued.
    let mut request = Vec::new();
    let request_id = b.initiator.subscribe(ME, "RA", &mut request).unwrap();
    let subscribed = bytes(
        Address::FunctionBlock,
        Message::PropertySubscribeReply(Property {
            request_id,
            header: br#"{"status":200,"subscribeId":"meter7"}"#,
            chunks: 1,
            chunk: 1,
            data: &[],
        }),
    );
    assert_eq!(
        b.deliver(&subscribed).1,
        ["subscribed 200 Some(\"meter7\")"]
    );

    let (reply, heard) = b.deliver(&end_from_me("meter7"));
    assert_eq!(
        subscription_replies(&reply),
        [(9, r#"{"status":200}"#.to_string(), 1, 1)],
        "one answer, from the initiator: the responder doesn't add a 404"
    );
    assert_eq!(heard, ["ended RA"]);
    assert_eq!(b.initiator.subscriptions(ME).count(), 0);
}

#[test]
fn an_end_for_a_subscription_neither_side_knows_is_answered_404_once() {
    let mut b = Device::new(YOU, "RB");
    let (reply, heard) = b.deliver(&end_from_me("sub4"));
    assert_eq!(
        subscription_replies(&reply),
        [(9, r#"{"status":404}"#.to_string(), 1, 1)]
    );
    assert_eq!(heard, [""; 0]);
}
