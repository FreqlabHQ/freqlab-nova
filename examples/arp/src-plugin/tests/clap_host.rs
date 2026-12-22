//! Nova Arp through its CLAP entry: a note effect with note ports and no audio.

use nova::plugin::testing::{ClapTestHost, TestEvent, TestOutput};

fn host() -> ClapTestHost {
    nova::test_host!(nova_arp)
}

fn run(host: &mut ClapTestHost, first: &[TestEvent], blocks: usize) -> Vec<TestOutput> {
    (0..blocks)
        .map(|block| host.process(512, &[], if block == 0 { first } else { &[] }, None))
        .collect()
}

fn keys(outputs: &[TestOutput]) -> Vec<i16> {
    outputs
        .iter()
        .flat_map(|out| out.notes_on.iter().map(|on| on.1))
        .collect()
}

#[test]
fn has_note_ports_and_no_audio() {
    let host = host();
    assert_eq!(host.note_ports(), (1, 1));
    assert!(host.input_ports().is_empty());
    assert!(host.output_ports().is_empty());
}

#[test]
fn arpeggiates_held_notes_as_clap_note_events() {
    let mut host = host();
    let chord = [
        TestEvent::note_on(0, 60, 0.8, -1),
        TestEvent::note_on(0, 64, 0.8, -1),
        TestEvent::note_on(0, 67, 0.8, -1),
    ];
    let outputs = run(&mut host, &chord, 60);
    assert_eq!(&keys(&outputs)[..4], &[60, 64, 67, 60]);
    let offs: usize = outputs.iter().map(|out| out.notes_off.len()).sum();
    assert!(offs >= 3);
}

#[test]
fn program_change_midi_and_sysex_pass_through() {
    let mut host = host();
    const SYSEX: &[u8] = &[0xf0, 0x7d, 0x10, 0x20, 0xf7];
    let events = [
        TestEvent::Midi {
            time: 0,
            data: [0xc0, 1, 0],
        },
        TestEvent::Midi {
            time: 4,
            data: [0xb0, 1, 100],
        },
        TestEvent::SysEx {
            time: 8,
            data: SYSEX,
        },
        TestEvent::note_on(10, 60, 0.8, -1),
        TestEvent::note_on(10, 64, 0.8, -1),
    ];
    let outputs = run(&mut host, &events, 30);
    assert_eq!(&keys(&outputs)[..2], &[64, 60], "program 1 = Down");
    assert!(
        outputs[0]
            .midi
            .iter()
            .any(|(_, data)| data[..2] == [0xb0, 1]),
        "CC 1 passed through"
    );
    assert_eq!(
        outputs[0].sysex,
        vec![(8, SYSEX.to_vec())],
        "SysEx passed through"
    );
}

#[test]
fn plugin_data_round_trips_through_the_state_and_reaches_the_dsp() {
    let mut host = host();
    let state = String::from_utf8(host.save_state()).unwrap();
    // Pattern mode with a custom pattern in the plugin data (the editor's useData).
    let edited = state
        .replace("\"mode\":0.0", "\"mode\":3.0")
        // The mode is saved by choice key too, and the key wins when both are there.
        .replace("\"mode\":\"up\"", "\"mode\":\"pattern\"")
        .replace("\"extra\":{}", "\"extra\":{\"pattern\":[0,5,10]}");
    assert!(edited.contains("\"pattern\":[0,5,10]"), "{edited}");
    let woken = host.host_calls().process_requested;
    assert!(host.load_state(edited.as_bytes()));
    assert_eq!(
        String::from_utf8(host.save_state()).unwrap(),
        edited,
        "saved back unchanged"
    );
    // The pattern is prepared on the plugin's background worker; give it a moment.
    std::thread::sleep(std::time::Duration::from_millis(100));
    // Prepared data wakes the plugin (CLAP request_process), so a host that put it to
    // sleep while quiet delivers it.
    assert!(
        host.host_calls().process_requested > woken,
        "request_process after preparing data"
    );
    let outputs = run(&mut host, &[TestEvent::note_on(0, 50, 0.8, -1)], 40);
    assert_eq!(&keys(&outputs)[..4], &[50, 55, 60, 50]);
}

#[test]
fn program_change_sets_the_mode_parameter_as_an_edit() {
    use nova_arp::nova_generated::param;
    let mut host = host();
    let out = host.process(
        512,
        &[],
        &[TestEvent::Midi {
            time: 0,
            data: [0xc0, 2, 0],
        }],
        None,
    );
    assert_eq!(
        out.gestures,
        vec![(param::MODE, true), (param::MODE, false)],
        "wrapped in a gesture"
    );
    assert_eq!(out.params, vec![(param::MODE, 2.0)], "Up/Down");
    let state = String::from_utf8(host.save_state()).unwrap();
    assert!(state.contains("\"mode\":2.0"), "{state}");
}

#[test]
fn the_mode_is_saved_by_its_choice_key() {
    let mut host = nova::test_host!(nova_arp);
    host.process(
        64,
        &[],
        &[nova::plugin::testing::TestEvent::param(
            0,
            nova_arp::nova_generated::param::MODE,
            3.0,
        )],
        None,
    );
    let state = String::from_utf8(host.save_state()).unwrap();
    assert!(state.contains(r#""choices":{"mode":"pattern"}"#), "{state}");
}
