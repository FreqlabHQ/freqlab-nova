//! MIDI-CI answered by Nova for the Arp (`Dsp::MIDI_CI`), through its real CLAP entry:
//! discovery gets a reply (and, being a broadcast, still passes through), and process
//! inquiry reports the notes the Arp is receiving, in order: reply, MIDI, end; property
//! exchange gets and sets the pattern in the plugin data.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests)"
)]

use nova::plugin::midi::ci::{self, Address, DeviceInfo, Header, Message, Muid};
use nova::plugin::midi::state::{ReportSelection, report};
use nova::plugin::testing::{ClapTestHost, TestEvent, TestOutput};

const ME: Muid = Muid::new(0x0123_4567);

fn host() -> ClapTestHost {
    nova::test_host!(nova_arp)
}

fn sysex(destination: Muid, message: &Message<'_>) -> &'static [u8] {
    let mut out = Vec::new();
    ci::encode(
        Header {
            address: Address::FunctionBlock,
            version: 2,
            source: ME,
            destination,
        },
        message,
        &mut out,
    )
    .unwrap();
    Box::leak(out.into_boxed_slice())
}

/// Processes blocks, and runs the main-thread callbacks the plugin asks for as a host
/// does, until one block has SysEx from the plugin's MIDI-CI responder (the worker answers
/// within about 50 ms; a property set is applied on the main thread first), up to 5 s.
fn until_answered(host: &mut ClapTestHost, events: &[TestEvent]) -> (TestOutput, TestOutput) {
    let first = host.process(64, &[], events, None);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        host.run_main_thread();
        let out = host.process(64, &[], &[], None);
        if out
            .sysex
            .iter()
            .any(|(_, bytes)| ci::parse(bytes).is_ok_and(|(header, _)| header.destination == ME))
        {
            return (first, out);
        }
        assert!(std::time::Instant::now() < deadline, "no MIDI-CI answer");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn discovery_is_answered_and_the_broadcast_still_passes_through() {
    let mut host = host();
    let discovery = sysex(
        Muid::BROADCAST,
        &Message::Discovery {
            device: DeviceInfo::default(),
            categories: 0,
            max_sysex: 512,
            output_path: 0,
        },
    );
    let (first, answer) = until_answered(
        &mut host,
        &[TestEvent::SysEx {
            time: 0,
            data: discovery,
        }],
    );
    assert_eq!(first.sysex.len(), 1, "the Arp passes SysEx through");
    assert_eq!(first.sysex[0].1, discovery);
    let (header, message) = ci::parse(&answer.sysex[0].1).unwrap();
    assert_eq!(header.destination, ME);
    let Message::DiscoveryReply {
        device, categories, ..
    } = message
    else {
        panic!("not a discovery reply: {message:?}");
    };
    assert_eq!(device.manufacturer, [0x7d, 0, 0]);
    assert_ne!(categories & ci::category::PROCESS_INQUIRY, 0);
}

#[test]
fn process_inquiry_reports_held_notes_in_order() {
    let mut host = host();
    let discovery = sysex(
        Muid::BROADCAST,
        &Message::Discovery {
            device: DeviceInfo::default(),
            categories: 0,
            max_sysex: 512,
            output_path: 0,
        },
    );
    let (_, answer) = until_answered(
        &mut host,
        &[TestEvent::SysEx {
            time: 0,
            data: discovery,
        }],
    );
    let (reply, _) = ci::parse(&answer.sysex[0].1).unwrap();
    let plugin = reply.source;
    // Addressed to the plugin: answered by Nova, not passed through.
    let request = sysex(
        plugin,
        &Message::MidiReport(ReportSelection {
            data_control: report::NON_DEFAULT,
            system: 0,
            channel_controllers: 0,
            notes: report::NOTES,
        }),
    );
    let (first, answer) = until_answered(
        &mut host,
        &[
            TestEvent::Midi {
                time: 0,
                data: [0x92, 60, 100],
            },
            TestEvent::SysEx {
                time: 1,
                data: request,
            },
        ],
    );
    assert!(
        first.sysex.is_empty(),
        "a request addressed to the plugin isn't passed on"
    );
    use nova::plugin::testing::clap_sys::events::{CLAP_EVENT_MIDI, CLAP_EVENT_MIDI_SYSEX};
    let kinds: Vec<u16> = answer
        .order
        .iter()
        .copied()
        .filter(|kind| [CLAP_EVENT_MIDI, CLAP_EVENT_MIDI_SYSEX].contains(kind))
        .collect();
    assert_eq!(
        kinds,
        [
            CLAP_EVENT_MIDI_SYSEX,
            CLAP_EVENT_MIDI,
            CLAP_EVENT_MIDI,
            CLAP_EVENT_MIDI_SYSEX
        ],
        "reply, the report's MIDI, end: {:?}",
        answer.midi
    );
    assert!(matches!(
        ci::parse(&answer.sysex[0].1).unwrap().1,
        Message::MidiReportReply(_)
    ));
    // The held note on its channel, then (as MIDI-CI asks) its note off before the end.
    assert_eq!(
        [answer.midi[0].1, answer.midi[1].1],
        [[0x92, 60, 100], [0x82, 60, 0]]
    );
    assert!(matches!(
        ci::parse(&answer.sysex[1].1).unwrap().1,
        Message::MidiReportEnd
    ));
}

/// Discovers the plugin and returns its MUID.
fn discover(host: &mut ClapTestHost) -> Muid {
    let discovery = sysex(
        Muid::BROADCAST,
        &Message::Discovery {
            device: DeviceInfo::default(),
            categories: 0,
            max_sysex: 4096,
            output_path: 0,
        },
    );
    let (_, answer) = until_answered(
        host,
        &[TestEvent::SysEx {
            time: 0,
            data: discovery,
        }],
    );
    let (reply, message) = ci::parse(&answer.sysex[0].1).unwrap();
    let Message::DiscoveryReply { categories, .. } = message else {
        panic!("{message:?}");
    };
    assert_ne!(categories & ci::category::PROPERTY_EXCHANGE, 0);
    reply.source
}

fn property_request(plugin: Muid, id: u8, set: Option<&'static [u8]>) -> &'static [u8] {
    let property = ci::Property {
        request_id: id,
        header: br#"{"resource":"X-ArpPattern"}"#,
        chunks: 1,
        chunk: 1,
        data: set.unwrap_or(&[]),
    };
    sysex(
        plugin,
        &match set {
            Some(_) => Message::PropertySet(property),
            None => Message::PropertyGet(property),
        },
    )
}

/// The data of the property reply in `out`.
fn reply_of(out: &TestOutput) -> (String, Vec<u8>) {
    for (_, bytes) in &out.sysex {
        if let Ok((_, Message::PropertyGetReply(p) | Message::PropertySetReply(p))) =
            ci::parse(bytes)
        {
            return (
                String::from_utf8_lossy(p.header).into_owned(),
                p.data.to_vec(),
            );
        }
    }
    panic!("no property reply in {:?}", out.sysex);
}

#[test]
fn the_pattern_is_a_property_a_device_can_get_and_set() {
    let mut host = host();
    let plugin = discover(&mut host);
    let (_, answer) = until_answered(
        &mut host,
        &[TestEvent::SysEx {
            time: 0,
            data: property_request(plugin, 1, None),
        }],
    );
    let (status, data) = reply_of(&answer);
    assert!(status.contains("200"), "{status}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&data).unwrap(),
        serde_json::json!([0, 7, 12, 7])
    );

    let (_, answer) = until_answered(
        &mut host,
        &[TestEvent::SysEx {
            time: 0,
            data: property_request(plugin, 2, Some(b"[0,null,5]")),
        }],
    );
    assert!(reply_of(&answer).0.contains("200"));
    // It is the plugin data now: saved with the state, and a get returns it.
    let state = String::from_utf8_lossy(&host.save_state()).into_owned();
    assert!(state.contains("pattern"), "{state}");
    let (_, answer) = until_answered(
        &mut host,
        &[TestEvent::SysEx {
            time: 0,
            data: property_request(plugin, 3, None),
        }],
    );
    assert_eq!(reply_of(&answer).1, b"[0,null,5]");

    let (_, answer) = until_answered(
        &mut host,
        &[TestEvent::SysEx {
            time: 0,
            data: property_request(plugin, 4, Some(b"\"up\"")),
        }],
    );
    assert!(reply_of(&answer).0.contains("400"), "not a pattern");
}
