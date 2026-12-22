//! Damaged and truncated MIDI-CI messages against the parser, responder and initiator.

use super::*;

#[test]
fn damaged_ci_messages_never_panic_the_parser_responder_or_initiator() {
    const MPE: Profile = [0x7e, 0x31, 0x00, 0x01, 0x01];
    let responder_muid = Muid::new(0x1111);
    let initiator_muid = Muid::new(0x3333);
    let peer = Muid::new(0x2222);
    let mut responder = Responder::new(responder_muid, DeviceInfo::default(), &[MPE])
        .with_process_inquiry(crate::state::Protocol::Midi1)
        .with_product_instance_id("SN-1")
        .with_properties(&["DeviceInfo", "ChannelList", "X-Patch"]);
    let mut initiator = Initiator::new(
        initiator_muid,
        DeviceInfo::default(),
        category::PROPERTY_EXCHANGE,
    );
    let property = |header: &'static [u8], data: &'static [u8]| Property {
        request_id: 3,
        header,
        chunks: 1,
        chunk: 1,
        data,
    };
    let status = Status {
        original: 0x34,
        code: status::BUSY,
        data: 1,
        details: [1, 2, 3, 4, 5],
        text: b"later",
    };
    let profile_bytes = [0x7e, 0x31, 0x00, 0x01, 0x01, 0x7e, 0x41, 0x02, 0x01, 0x00];
    let messages = [
        Message::Discovery {
            device: DeviceInfo::default(),
            categories: 0x7f,
            max_sysex: 512,
            output_path: 0,
        },
        Message::DiscoveryReply {
            device: DeviceInfo::default(),
            categories: 0x7f,
            max_sysex: 4096,
            output_path: 0,
            function_block: 0x7f,
        },
        Message::InvalidateMuid {
            target: responder_muid,
        },
        Message::Ack(status),
        Message::Nak(status),
        Message::ProfileInquiry,
        Message::ProfileInquiryReply {
            enabled: profiles(&profile_bytes[..5]),
            disabled: profiles(&profile_bytes[5..]),
        },
        Message::ProfileOn {
            profile: MPE,
            channels: 16,
        },
        Message::ProfileOff { profile: MPE },
        Message::ProfileDetails {
            profile: MPE,
            target: 0x01,
        },
        Message::ProfileSpecificData {
            profile: MPE,
            data: &[1, 2, 3],
        },
        Message::PropertyCapabilities {
            simultaneous: 4,
            major: 0,
            minor: 2,
        },
        Message::PropertyGet(property(br#"{"resource":"DeviceInfo"}"#, b"")),
        Message::PropertyGet(property(
            br#"{"resource":"X-Patch","offset":0,"limit":10}"#,
            b"",
        )),
        Message::PropertySet(property(br#"{"resource":"X-Patch"}"#, br#"{"a":1}"#)),
        Message::PropertySubscribe(property(
            br#"{"command":"start","resource":"X-Patch"}"#,
            b"",
        )),
        Message::PropertyGetReply(property(br#"{"status":200}"#, br#"{"name":"Nova"}"#)),
        Message::PropertyNotify(property(br#"{"command":"notify"}"#, b"")),
        Message::ProcessInquiry,
        Message::MidiReport(ReportSelection {
            data_control: 0x7f,
            system: 0x07,
            channel_controllers: 0x3f,
            notes: 0x1f,
        }),
        Message::EndpointInquiry { status: 0 },
    ];
    let mut seeds = Vec::new();
    for destination in [responder_muid, initiator_muid, Muid::new(0x0fff_ffff)] {
        for message in &messages {
            let mut bytes = Vec::new();
            let header = Header {
                address: Address::FunctionBlock,
                version: VERSION,
                source: peer,
                destination,
            };
            encode(header, message, &mut bytes).unwrap();
            seeds.push(bytes);
        }
    }
    // xorshift64*, seeded so a failure reproduces.
    let mut state = 0x006d_6964_692d_6369_u64;
    let mut next = move || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_f491_4f6c_dd1d)
    };
    let mut out = Vec::new();
    for round in 0..30_000 {
        let mut bytes = seeds[round % seeds.len()].clone();
        match next() % 4 {
            0 => {
                for _ in 0..1 + next() % 4 {
                    let at = (next() as usize) % bytes.len();
                    // Mostly 7-bit data, sometimes a stray status byte.
                    bytes[at] = if next() % 8 == 0 {
                        next() as u8
                    } else {
                        next() as u8 & 0x7f
                    };
                }
            }
            1 => bytes.truncate((next() as usize) % bytes.len()),
            2 => {
                let at = (next() as usize) % bytes.len();
                let extra = (next() % 32) as usize;
                bytes.splice(at..at, (0..extra).map(|_| next() as u8 & 0x7f));
            }
            _ => {
                bytes.truncate(14);
                bytes.extend((0..next() % 64).map(|_| next() as u8 & 0x7f));
            }
        }
        if let Ok((_, Message::ProfileInquiryReply { enabled, disabled })) = parse(&bytes) {
            let _ = enabled.iter().count() + disabled.iter().count();
        }
        for piece in split(&bytes) {
            let _ = parse(piece);
        }
        out.clear();
        let _ = responder.handle(&bytes, &mut out);
        let _ = initiator.handle(&bytes, &mut out);
    }
}
