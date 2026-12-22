//! Chunked replies and updates that arrive out of order or without a count.

use super::*;

/// One chunk of a get reply from YOU to request `request_id`.
fn get_reply_chunk(request_id: u8, chunk: u16, chunks: u16, data: &[u8]) -> Vec<u8> {
    from_you(
        Address::FunctionBlock,
        Message::PropertyGetReply(Property {
            request_id,
            header: if chunk == 1 {
                br#"{"status":200}"#
            } else {
                b""
            },
            chunks,
            chunk,
            data,
        }),
    )
}

/// The NAK in `out`: the message it refuses, its status code and the request ID.
fn nak_in(out: &[u8]) -> (u8, u8, u8) {
    let naks: Vec<_> = split(out)
        .filter_map(|message| match parse(message).unwrap().1 {
            Message::Nak(status) => Some((status.original, status.code, status.details[0])),
            _ => None,
        })
        .collect();
    assert_eq!(naks.len(), 1, "{naks:?}");
    naks[0]
}

#[test]
fn a_get_reply_with_a_lost_or_repeated_chunk_is_aborted_not_reported() {
    for (second, what) in [(3, "chunk 2 lost"), (1, "chunk 1 again, then 3")] {
        let mut link = Link::new(4096);
        link.send(|initiator, out| initiator.discover(out));
        link.take();
        let mut out = Vec::new();
        let id = link.initiator.get(YOU, "Patch", &mut out).unwrap();
        out.clear();
        let first = get_reply_chunk(id, 1, 3, b"[1,");
        assert_eq!(link.initiator.handle(&first, &mut out), None);
        let next = get_reply_chunk(id, second, 3, b"3]");
        let mut event = link.initiator.handle(&next, &mut out).map(|e| describe(&e));
        if second == 1 {
            // A first chunk starts the reply over; the gap after it is what aborts.
            assert_eq!(event, None, "{what}");
            let last = get_reply_chunk(id, 3, 3, b"3]");
            event = link.initiator.handle(&last, &mut out).map(|e| describe(&e));
        }
        let aborted = InitiatorEvent::PropertyAborted {
            muid: YOU,
            request_id: id,
        };
        assert_eq!(event, Some(describe(&aborted)), "{what}");
        assert_eq!(
            nak_in(&out),
            (0x35, status::CHUNKS_OUT_OF_SEQUENCE, id),
            "{what}"
        );
        assert_eq!(link.initiator.requests_in_flight(YOU), 0, "{what}");
    }
}

#[test]
fn a_reply_of_unknown_length_ends_at_the_chunk_that_gives_the_count() {
    let mut link = Link::new(4096);
    link.send(|initiator, out| initiator.discover(out));
    link.take();
    let mut out = Vec::new();
    let id = link.initiator.get(YOU, "Patch", &mut out).unwrap();
    // A chunk count of 0 means "not known yet"; the last chunk carries the real count.
    for chunk in 1..=2 {
        let message = get_reply_chunk(id, chunk, 0, b"ab");
        assert_eq!(link.initiator.handle(&message, &mut out), None);
    }
    let last = get_reply_chunk(id, 3, 3, b"c");
    let event = link.initiator.handle(&last, &mut out);
    let Some(InitiatorEvent::GetReply(reply)) = event else {
        panic!("{event:?}")
    };
    assert_eq!((reply.status, reply.data), (200, &b"ababc"[..]));
}

#[test]
fn a_subscription_update_with_a_lost_chunk_is_refused() {
    let mut link = Link::new(256);
    link.send(|initiator, out| initiator.discover(out));
    link.send(|i, out| {
        i.subscribe(YOU, "Meter", out).unwrap();
    });
    link.take();
    let update = |chunk: u16, data: &'static [u8]| {
        from_you(
            Address::FunctionBlock,
            Message::PropertySubscribe(Property {
                request_id: 5,
                header: if chunk == 1 {
                    br#"{"command":"full","subscribeId":"sub1"}"#
                } else {
                    b""
                },
                chunks: 3,
                chunk,
                data,
            }),
        )
    };
    let mut out = Vec::new();
    assert_eq!(link.initiator.handle(&update(1, b"[0."), &mut out), None);
    assert_eq!(link.initiator.handle(&update(3, b"5]"), &mut out), None);
    assert_eq!(nak_in(&out), (0x38, status::CHUNKS_OUT_OF_SEQUENCE, 5));
    // The transfer is over: nothing of it is left to finish.
    out.clear();
    assert_eq!(link.initiator.handle(&update(2, b"2"), &mut out), None);
    assert!(out.is_empty());
}

/// An initiator that keeps 8 bytes of property data, subscribed to YOU's `Meter` as
/// `sub1`.
fn subscribed_with_a_small_limit() -> Initiator {
    let mut initiator =
        Initiator::new(ME, device(2), category::PROPERTY_EXCHANGE).with_property_limit(8);
    let mut out = Vec::new();
    let request_id = initiator.subscribe(YOU, "Meter", &mut out).unwrap();
    let reply = from_you(
        Address::FunctionBlock,
        Message::PropertySubscribeReply(Property {
            request_id,
            header: br#"{"status":200,"subscribeId":"sub1"}"#,
            chunks: 1,
            chunk: 1,
            data: &[],
        }),
    );
    assert!(initiator.handle(&reply, &mut out).is_some());
    initiator
}

/// The one subscription reply in `out`: its request ID, header and chunk numbers.
fn subscription_reply_in(out: &[u8]) -> (u8, &str, u16, u16) {
    let mut replies = split(out).map(|message| match parse(message).unwrap().1 {
        Message::PropertySubscribeReply(property) => (
            property.request_id,
            std::str::from_utf8(property.header).unwrap(),
            property.chunks,
            property.chunk,
        ),
        other => panic!("{other:?}"),
    });
    let reply = replies.next().unwrap();
    assert_eq!(replies.next(), None);
    reply
}

#[test]
fn an_update_past_the_property_limit_is_answered_413_and_not_reported() {
    let mut initiator = subscribed_with_a_small_limit();
    let update = |chunks: u16, chunk: u16, data: &'static [u8]| {
        from_you(
            Address::FunctionBlock,
            Message::PropertySubscribe(Property {
                request_id: 5,
                header: if chunk == 1 {
                    br#"{"command":"full","subscribeId":"sub1"}"#
                } else {
                    b""
                },
                chunks,
                chunk,
                data,
            }),
        )
    };
    // The second chunk passes the limit; the third alone would still fit.
    let mut out = Vec::new();
    assert_eq!(initiator.handle(&update(3, 1, b"[1,2,"), &mut out), None);
    assert_eq!(initiator.handle(&update(3, 2, b"3,4,5,6,"), &mut out), None);
    assert_eq!(initiator.handle(&update(3, 3, b"7]"), &mut out), None);
    assert_eq!(subscription_reply_in(&out), (5, r#"{"status":413}"#, 1, 1));

    // The subscription stands: an update that fits is reported and answered 200.
    out.clear();
    let small = update(1, 1, b"[9]");
    assert_eq!(
        initiator.handle(&small, &mut out),
        Some(InitiatorEvent::SubscriptionUpdate {
            muid: YOU,
            resource: "Meter",
            command: "full",
            data: b"[9]",
        })
    );
    assert_eq!(subscription_reply_in(&out), (5, r#"{"status":200}"#, 1, 1));
}

#[test]
fn a_get_reply_past_the_property_limit_keeps_only_what_came_before_it() {
    let mut initiator = subscribed_with_a_small_limit();
    let mut out = Vec::new();
    let id = initiator.get(YOU, "Patch", &mut out).unwrap();
    let first = get_reply_chunk(id, 1, 3, b"[1,2,");
    assert_eq!(initiator.handle(&first, &mut out), None);
    let second = get_reply_chunk(id, 2, 3, b"3,4,5,6,");
    assert_eq!(initiator.handle(&second, &mut out), None);
    let last = get_reply_chunk(id, 3, 3, b"7]");
    let Some(InitiatorEvent::GetReply(reply)) = initiator.handle(&last, &mut out) else {
        panic!("the last chunk completes the reply")
    };
    assert_eq!((reply.status, reply.data), (413, &b"[1,2,"[..]));
}
