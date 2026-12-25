use super::*;
use nova_midi::ci::{Address, DeviceInfo, Header, Message};

const PROFILE: Profile = [0x7d, 0, 0, 1, 0];
pub(crate) const CONFIG: MidiCi = MidiCi {
    device: DeviceInfo {
        manufacturer: [0x7d, 0, 0],
        family: 1,
        model: 2,
        revision: [0, 0, 0, 1],
    },
    profiles: &[PROFILE],
    process_inquiry: true,
    product_instance_id: "nova-1",
    properties: &["X-Scale"],
};

/// Plugin data, and hooks serving `X-Scale` from its `scale` field.
#[derive(Default)]
struct State(parking_lot::Mutex<crate::DataMap>);

impl CiState for State {
    fn params(&self) -> Vec<f32> {
        vec![0.5]
    }
    fn data(&self) -> crate::DataMap {
        self.0.lock().clone()
    }
    fn set_data(&self, data: crate::DataMap) {
        *self.0.lock() = data;
    }
}

fn get(
    resource: &str,
    context: &crate::midi::PropertyContext<'_>,
) -> Result<Vec<u8>, PropertyStatus> {
    match resource {
        "X-Scale" => Ok(serde_json::to_vec(
            context
                .data
                .get("scale")
                .unwrap_or(&serde_json::Value::Null),
        )
        .unwrap()),
        _ => Err(PropertyStatus::NOT_FOUND),
    }
}

fn set(resource: &str, value: &[u8], data: &mut crate::DataMap) -> Result<(), PropertyStatus> {
    let value: serde_json::Value =
        serde_json::from_slice(value).map_err(|_| PropertyStatus::BAD_REQUEST)?;
    if resource != "X-Scale" || !value.is_string() {
        return Err(PropertyStatus::BAD_REQUEST);
    }
    data.insert("scale".into(), value);
    Ok(())
}

fn details(_: Profile, target: u8) -> Vec<u8> {
    vec![target, 1, 2]
}

pub(crate) const HOOKS: PropertyHooks = PropertyHooks { get, set, details };
const PEER: Muid = Muid::new(0x0222_3333);

pub(crate) fn sysex(destination: Muid, message: &Message<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    ci::encode(
        Header {
            address: Address::FunctionBlock,
            version: 2,
            source: PEER,
            destination,
        },
        message,
        &mut out,
    )
    .unwrap();
    out
}

#[test]
fn messages_are_routed_by_their_destination() {
    let me = Muid::new(0x0101_0101);
    let discovery = sysex(
        Muid::BROADCAST,
        &Message::Discovery {
            device: DeviceInfo::default(),
            categories: 0,
            max_sysex: 512,
            output_path: 0,
        },
    );
    assert_eq!(route(&discovery, me), Route::Both);
    assert_eq!(
        route(&sysex(me, &Message::ProfileInquiry), me),
        Route::Runtime
    );
    assert_eq!(
        route(&sysex(Muid::new(5), &Message::ProfileInquiry), me),
        Route::Dsp,
        "for another device"
    );
    assert_eq!(
        route(&[0xf0, 0x43, 1, 2, 0xf7], me),
        Route::Dsp,
        "not MIDI-CI"
    );
}

#[test]
fn profile_changes_reach_the_dsp_and_replies_go_out_in_order() {
    let shared = CiShared::new(CONFIG, Protocol::Midi1, HOOKS);
    let mut processor = CiProcessor::new(&shared);
    let on = sysex(
        shared.muid(),
        &Message::ProfileOn {
            profile: PROFILE,
            channels: 0,
        },
    );
    let endpoint = sysex(shared.muid(), &Message::EndpointInquiry { status: 0 });
    assert!(shared.incoming.push(&on));
    assert!(shared.incoming.push(&endpoint));
    assert!(
        shared.respond(&State::default()),
        "something was queued for the audio thread"
    );
    let mut profiles = Vec::new();
    let mut sent = Vec::new();
    nova_alloc_check::assert_no_alloc(|| {
        processor.drain(
            &shared,
            |out| {
                if let CiOut::SysEx(bytes) = out {
                    sent.push(ci::parse(bytes).map(|(_, message)| match message {
                        Message::ProfileEnabled { .. } => "enabled",
                        Message::EndpointReply { .. } => "endpoint",
                        _ => "other",
                    }));
                }
                true
            },
            |profile, enabled| profiles.push((profile, enabled)),
        )
    });
    assert_eq!(profiles, [(PROFILE, true)]);
    assert_eq!(sent, [Ok("enabled"), Ok("endpoint")]);
    // A new DSP (reactivation) hears about the profile again.
    shared.announce_profiles();
    assert_eq!(shared.profiles.pop(), Some((PROFILE, true)));
}

#[test]
fn a_profile_change_the_queue_has_no_room_for_reaches_the_dsp_later() {
    let shared = CiShared::new(CONFIG, Protocol::Midi1, HOOKS);
    // The audio thread hasn't run for a while: the queue to it is full.
    while shared.profiles.push((PROFILE, false)) {}
    let on = sysex(
        shared.muid(),
        &Message::ProfileOn {
            profile: PROFILE,
            channels: 0,
        },
    );
    assert!(shared.incoming.push(&on));
    shared.respond(&State::default());
    while shared.profiles.pop().is_some() {}
    // The responder switched the profile and said so; the DSP hears it at the next pass.
    assert!(shared.respond(&State::default()));
    assert_eq!(shared.profiles.pop(), Some((PROFILE, true)));
    assert_eq!(shared.profiles.pop(), None);
}

#[test]
fn a_new_dsp_hears_of_every_profile_on_even_when_the_queue_is_full() {
    let shared = CiShared::new(CONFIG, Protocol::Midi1, HOOKS);
    let on = sysex(
        shared.muid(),
        &Message::ProfileOn {
            profile: PROFILE,
            channels: 0,
        },
    );
    assert!(shared.incoming.push(&on));
    shared.respond(&State::default());
    // The last DSP stopped before it read its queue.
    while shared.profiles.push((PROFILE, false)) {}
    shared.announce_profiles();
    while shared.profiles.pop().is_some() {}
    assert!(shared.respond(&State::default()));
    assert_eq!(shared.profiles.pop(), Some((PROFILE, true)));
    assert_eq!(shared.profiles.pop(), None);
}

#[test]
fn a_report_too_big_for_one_block_finishes_in_the_next_ones_in_order() {
    let shared = CiShared::new(CONFIG, Protocol::Midi1, HOOKS);
    let mut processor = CiProcessor::new(&shared);
    // A full notes report: a note message for every key of every channel.
    processor.state.feed_midi1([0x90, 60, 100]);
    let request = sysex(
        shared.muid(),
        &Message::MidiReport(nova_midi::state::ReportSelection {
            data_control: nova_midi::state::report::FULL,
            system: 0,
            channel_controllers: 0,
            notes: nova_midi::state::report::NOTES,
        }),
    );
    assert!(shared.incoming.push(&request));
    shared.respond(&State::default());
    let mut kinds = Vec::new();
    for _ in 0..10 {
        let mut room = 1000;
        processor.drain(
            &shared,
            |out| {
                if room == 0 {
                    return false;
                }
                room -= 1;
                kinds.push(matches!(out, CiOut::SysEx(_)));
                true
            },
            |_, _| {},
        );
    }
    // Reply, 16 × 128 notes (and the held note's off), end.
    assert_eq!(kinds.len(), 2 + 16 * 128 + 1);
    assert!(kinds[0] && kinds[kinds.len() - 1]);
    assert!(kinds[1..kinds.len() - 1].iter().all(|sysex| !sysex));
}

#[test]
fn reports_past_the_backlog_are_counted_not_lost_in_silence() {
    let shared = CiShared::new(CONFIG, Protocol::Midi1, HOOKS);
    let mut processor = CiProcessor::new(&shared);
    let request = sysex(
        shared.muid(),
        &Message::MidiReport(nova_midi::state::ReportSelection {
            data_control: nova_midi::state::report::FULL,
            system: 0,
            channel_controllers: 0,
            notes: nova_midi::state::report::NOTES,
        }),
    );
    // Five full notes reports at once: about 2,050 messages each, into a backlog of
    // 8,192.
    for _ in 0..5 {
        assert!(shared.incoming.push(&request));
    }
    shared.respond(&State::default());
    let mut sent = 0_usize;
    nova_alloc_check::assert_no_alloc(|| {
        processor.drain(
            &shared,
            |_| {
                sent += 1;
                true
            },
            |_, _| {},
        );
    });
    let produced = 5 * (2 + 16 * 128);
    assert!(sent < produced, "the backlog can't hold five reports");
    assert_eq!(processor.dropped as usize, produced - sent);
}

/// Every SysEx message the audio thread would send now.
fn drained(shared: &CiShared, processor: &mut CiProcessor) -> Vec<Vec<u8>> {
    let mut sent = Vec::new();
    processor.drain(
        shared,
        |out| {
            if let CiOut::SysEx(bytes) = out {
                sent.push(bytes.to_vec());
            }
            true
        },
        |_, _| {},
    );
    sent
}

fn property(message: &Message<'_>) -> (Vec<u8>, Vec<u8>) {
    match message {
        Message::PropertyGetReply(p)
        | Message::PropertySetReply(p)
        | Message::PropertySubscribe(p)
        | Message::PropertySubscribeReply(p) => (p.header.to_vec(), p.data.to_vec()),
        other => panic!("not a property message: {other:?}"),
    }
}

fn header(request_id: u8, json: &'static str) -> nova_midi::ci::Property<'static> {
    nova_midi::ci::Property {
        request_id,
        header: json.as_bytes(),
        chunks: 1,
        chunk: 1,
        data: &[],
    }
}

#[test]
fn properties_are_served_from_plugin_data_and_subscribers_hear_changes() {
    let shared = CiShared::new(CONFIG, Protocol::Midi1, HOOKS);
    let mut processor = CiProcessor::new(&shared);
    let state = State::default();
    state.0.lock().insert("scale".into(), "Ré mineur".into());
    let me = shared.muid();
    assert!(shared.incoming.push(&sysex(
        me,
        &Message::PropertySubscribe(header(1, r#"{"resource":"X-Scale","command":"start"}"#)),
    )));
    assert!(shared.incoming.push(&sysex(
        me,
        &Message::PropertyGet(header(2, r#"{"resource":"X-Scale"}"#)),
    )));
    assert!(shared.respond(&state));
    let sent = drained(&shared, &mut processor);
    assert_eq!(sent.len(), 2);
    let (_, get) = ci::parse(&sent[1]).unwrap();
    let (status, value) = property(&get);
    assert!(String::from_utf8_lossy(&status).contains("200"));
    assert_eq!(value, br#""R\u00e9 mineur""#, "escaped to 7-bit");

    // A set changes the plugin data, is answered 200 and updates the subscriber.
    let mut set = header(3, r#"{"resource":"X-Scale"}"#);
    set.data = br#""Dorian""#;
    assert!(shared.incoming.push(&sysex(me, &Message::PropertySet(set))));
    shared.respond(&state);
    assert!(shared.apply_set(&state));
    let sent = drained(&shared, &mut processor);
    assert_eq!(state.data()["scale"], "Dorian");
    let kinds: Vec<&str> = sent
        .iter()
        .map(|bytes| match ci::parse(bytes).unwrap().1 {
            Message::PropertySetReply(_) => "set reply",
            Message::PropertySubscribe(_) => "update",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["set reply", "update"]);

    // A bad value is refused and changes nothing.
    let mut bad = header(4, r#"{"resource":"X-Scale"}"#);
    bad.data = b"12";
    shared.incoming.push(&sysex(me, &Message::PropertySet(bad)));
    shared.respond(&state);
    assert!(shared.apply_set(&state));
    let sent = drained(&shared, &mut processor);
    let (_, reply) = ci::parse(&sent[0]).unwrap();
    assert!(String::from_utf8_lossy(&property(&reply).0).contains("400"));
    assert_eq!(state.data()["scale"], "Dorian");

    // The DSP says it changed: one update, however many times it said so.
    state.0.lock().insert("scale".into(), "Lydian".into());
    shared.notify.fetch_or(1, Ordering::AcqRel);
    shared.notify.fetch_or(1, Ordering::AcqRel);
    assert!(shared.respond(&state));
    let sent = drained(&shared, &mut processor);
    assert_eq!(sent.len(), 1);
    let (_, update) = ci::parse(&sent[0]).unwrap();
    assert_eq!(property(&update).1, br#""Lydian""#);

    // Unknown resources: 404.
    shared.incoming.push(&sysex(
        me,
        &Message::PropertyGet(header(5, r#"{"resource":"X-Nope"}"#)),
    ));
    shared.respond(&state);
    let sent = drained(&shared, &mut processor);
    let (_, reply) = ci::parse(&sent[0]).unwrap();
    assert!(String::from_utf8_lossy(&property(&reply).0).contains("404"));
}

#[test]
fn a_property_set_waits_for_the_main_thread_and_later_messages_wait_behind_it() {
    let shared = CiShared::new(CONFIG, Protocol::Midi1, HOOKS);
    let mut processor = CiProcessor::new(&shared);
    let state = State::default();
    state.0.lock().insert("scale".into(), "Major".into());
    let me = shared.muid();
    let mut set = header(1, r#"{"resource":"X-Scale"}"#);
    set.data = br#""Dorian""#;
    assert!(shared.incoming.push(&sysex(me, &Message::PropertySet(set))));
    assert!(shared.incoming.push(&sysex(
        me,
        &Message::PropertyGet(header(2, r#"{"resource":"X-Scale"}"#)),
    )));

    // The worker alone changes nothing and answers nothing, however often it runs.
    assert!(!shared.respond(&state));
    assert!(!shared.respond(&state));
    assert!(shared.set_waiting());
    assert_eq!(state.data()["scale"], "Major");
    assert!(drained(&shared, &mut processor).is_empty());

    // The main thread applies it once; the get behind it then reads the new value.
    assert!(shared.apply_set(&state));
    assert!(!shared.apply_set(&state));
    assert!(shared.respond(&state));
    let sent = drained(&shared, &mut processor);
    assert_eq!(sent.len(), 2);
    assert!(matches!(
        ci::parse(&sent[0]).unwrap().1,
        Message::PropertySetReply(_)
    ));
    let (_, get) = ci::parse(&sent[1]).unwrap();
    assert_eq!(property(&get).1, br#""Dorian""#);
}

#[derive(Default)]
struct Host {
    dirty: std::sync::atomic::AtomicU32,
    callbacks: std::sync::atomic::AtomicU32,
}
impl nova_plugin_api::HostParams for Host {
    fn request_flush(&self) {}
}
impl nova_plugin_api::HostState for Host {
    fn mark_dirty(&self) {
        self.dirty.fetch_add(1, Ordering::Relaxed);
    }
}
impl nova_plugin_api::HostLifecycle for Host {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {
        self.callbacks.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn a_property_set_changes_the_plugin_data_on_the_main_thread_and_marks_the_session_changed() {
    let host = std::sync::Arc::new(Host::default());
    let plugin = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        host.clone(),
        host.clone(),
        host.clone(),
    );
    let shared = plugin
        .midi
        .ci
        .get_or_init(|| CiShared::new(CONFIG, Protocol::Midi1, HOOKS));
    let mut set = header(1, r#"{"resource":"X-Scale"}"#);
    set.data = br#""Dorian""#;
    let set = sysex(shared.muid(), &Message::PropertySet(set));
    assert!(shared.incoming.push(&set));

    // The worker's pass: it asks for the main thread and leaves the data alone.
    plugin.start_worker();
    plugin.pipeline.worker.wake();
    let asked = std::time::Instant::now();
    while host.callbacks.load(Ordering::Relaxed) == 0 {
        assert!(asked.elapsed() < std::time::Duration::from_secs(10));
        std::thread::yield_now();
    }
    assert!(plugin.pipeline.data.lock().is_empty());
    assert_eq!(host.dirty.load(Ordering::Relaxed), 0);

    plugin.apply_ci_property_set();
    assert_eq!(plugin.pipeline.data.lock()["scale"], "Dorian");
    assert_eq!(host.dirty.load(Ordering::Relaxed), 1);

    // Setting the value it already has changes nothing, so nothing to save.
    assert!(shared.incoming.push(&set));
    shared.respond(&*plugin);
    plugin.apply_ci_property_set();
    assert_eq!(host.dirty.load(Ordering::Relaxed), 1);
}

#[test]
fn profile_details_come_from_the_hook() {
    let shared = CiShared::new(CONFIG, Protocol::Midi1, HOOKS);
    let mut processor = CiProcessor::new(&shared);
    shared.incoming.push(&sysex(
        shared.muid(),
        &Message::ProfileDetails {
            profile: PROFILE,
            target: 7,
        },
    ));
    shared.respond(&State::default());
    let sent = drained(&shared, &mut processor);
    let (_, reply) = ci::parse(&sent[0]).unwrap();
    assert!(
        matches!(reply, Message::ProfileDetailsReply { target: 7, data, .. } if data == [7, 1, 2]),
        "{reply:?}"
    );
}
