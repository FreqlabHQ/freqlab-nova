//! Property requests at the initiator's limits: names too long to set, the subscription
//! cap, and request IDs a peer's update reuses.

use super::*;

/// The answer to subscribe request `request_id`: status 200 and `subscribe_id`.
fn subscribed(request_id: u8, subscribe_id: &str) -> Vec<u8> {
    let header = format!(r#"{{"status":200,"subscribeId":"{subscribe_id}"}}"#);
    from_you(
        Address::FunctionBlock,
        Message::PropertySubscribeReply(Property {
            request_id,
            header: header.as_bytes(),
            chunks: 1,
            chunk: 1,
            data: &[],
        }),
    )
}

#[test]
fn setting_a_resource_whose_name_leaves_no_room_for_data_is_refused() {
    let mut initiator = Initiator::new(ME, device(2), category::PROPERTY_EXCHANGE);
    let mut out = Vec::new();
    // The header `{"resource":"…"}` with the 25 bytes around it and 64 of data pass 16383.
    let resource = "r".repeat(16_300);
    assert_eq!(initiator.set(YOU, &resource, b"1", &mut out), None);
    assert!(out.is_empty());
    // The slot was given back: eight more requests go out.
    for _ in 0..8 {
        assert!(initiator.set(YOU, "Patch", b"1", &mut out).is_some());
    }
}

#[test]
fn a_seventeenth_subscription_is_refused_and_a_repeat_takes_the_new_id() {
    let mut initiator = Initiator::new(ME, device(2), category::PROPERTY_EXCHANGE);
    let mut out = Vec::new();
    for n in 0..16 {
        let request_id = initiator
            .subscribe(YOU, &format!("R{n}"), &mut out)
            .unwrap();
        let reply = subscribed(request_id, &format!("id{n}"));
        assert!(matches!(
            initiator.handle(&reply, &mut out),
            Some(InitiatorEvent::Subscribed { status: 200, .. })
        ));
    }
    assert_eq!(initiator.subscriptions(YOU).count(), 16);

    // No room: nothing is sent, so the device holds no subscription this side lost.
    out.clear();
    assert_eq!(initiator.subscribe(YOU, "R16", &mut out), None);
    assert!(out.is_empty());

    // Subscribing again to a held resource replaces its ID.
    let request_id = initiator.subscribe(YOU, "R3", &mut out).unwrap();
    assert!(
        initiator
            .handle(&subscribed(request_id, "again"), &mut out)
            .is_some()
    );
    assert_eq!(initiator.subscriptions(YOU).count(), 16);
    assert_eq!(
        initiator
            .subscriptions(YOU)
            .find(|(resource, _)| *resource == "R3"),
        Some(("R3", "again"))
    );
}

#[test]
fn an_update_under_the_same_request_id_does_not_hide_a_subscribe_request() {
    let mut initiator = Initiator::new(ME, device(2), category::PROPERTY_EXCHANGE);
    let mut out = Vec::new();
    let first = initiator.subscribe(YOU, "Meter", &mut out).unwrap();
    assert!(
        initiator
            .handle(&subscribed(first, "sub1"), &mut out)
            .is_some()
    );
    // A get takes the first slot and is given up, so the device's update lands in a slot
    // ahead of the subscribe request sent meanwhile.
    let get = initiator.get(YOU, "ResourceList", &mut out).unwrap();
    let subscribe = initiator.subscribe(YOU, "Patch", &mut out).unwrap();
    assert!(initiator.abort(YOU, get, &mut out));
    let unfinished_update = from_you(
        Address::FunctionBlock,
        Message::PropertySubscribe(Property {
            request_id: subscribe,
            header: br#"{"command":"partial","subscribeId":"sub1"}"#,
            chunks: 2,
            chunk: 1,
            data: b"[0.",
        }),
    );
    assert!(initiator.handle(&unfinished_update, &mut out).is_none());

    assert!(matches!(
        initiator.handle(&subscribed(subscribe, "sub2"), &mut out),
        Some(InitiatorEvent::Subscribed {
            status: 200,
            subscribe_id: Some("sub2"),
            ..
        })
    ));
    assert_eq!(
        initiator.subscriptions(YOU).collect::<Vec<_>>(),
        [("Meter", "sub1"), ("Patch", "sub2")]
    );
    assert_eq!(initiator.requests_in_flight(YOU), 0);
}
