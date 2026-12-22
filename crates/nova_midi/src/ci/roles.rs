//! A device that is both a responder and an initiator under one MUID: which side each
//! message is for.

use super::{Initiator, InitiatorEvent, Message, Responder, ResponderEvent, json, parse};

/// What one message meant to each side of a device ([`handle_both`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Events<'a> {
    /// What the responder asks the plugin to act on.
    pub responder: Option<ResponderEvent<'a>>,
    /// What the initiator learned.
    pub initiator: Option<InitiatorEvent<'a>>,
}

/// Handles one SysEx message for a `responder` and an `initiator` that share a MUID;
/// what either answers is appended to `out`.
///
/// Every message goes to both sides (each ignores what isn't for it) but one: a
/// subscription's `end` reads the same whether a subscriber is ending a subscription the
/// responder gave it or a device is ending one it gave the initiator, so handing it to
/// both would end two subscriptions and answer twice. It goes to the responder if the
/// responder gave that ID to the sender, else to the initiator if it holds that ID with
/// the sender, else to the responder, which answers that there is no such subscription.
/// When the two sides hold the same ID with each other in both directions the message
/// can't say which is meant, and the responder's is ended.
pub fn handle_both<'a>(
    responder: &'a mut Responder,
    initiator: &'a mut Initiator,
    sysex: &'a [u8],
    out: &mut Vec<u8>,
) -> Events<'a> {
    let ended = match parse(sysex) {
        Ok((header, Message::PropertySubscribe(property)))
            if json::string(property.header, "command") == Some("end") =>
        {
            let id = json::string(property.header, "subscribeId").unwrap_or("");
            Some((header.source, id))
        }
        _ => None,
    };
    let for_initiator = ended.is_some_and(|(source, id)| {
        !responder.issued_subscription(source, id) && initiator.holds_subscription(source, id)
    });
    Events {
        responder: if for_initiator {
            None
        } else {
            responder.handle(sysex, out)
        },
        initiator: if ended.is_none() || for_initiator {
            initiator.handle(sysex, out)
        } else {
            None
        },
    }
}
