//! What the interface every format shares asks beyond audio, answered the same through
//! the helper as in process: text to values, tails, remote controls, voice info, note
//! names, track info and saving presets.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
#![cfg(any(unix, windows))]

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use nova_plugin_host::{
    ClapInstance, HostError, HostInfo, HostRequest, HostedPlugin, OnCrash, PluginDescription,
    RemoteOptions, RemotePlugin, Tail, TrackInfo, scan_file,
};

const SYNTH: &str = "com.freqlab.nova-synth";

fn options() -> RemoteOptions {
    let mut options = RemoteOptions::new(env!("CARGO_BIN_EXE_nova-plugin-scanner"));
    options.envs = vec![("NOVA_REMOTE_EDITOR_OFFSCREEN".into(), "1".into())];
    options
}

fn description(path: &Path, id: &str) -> PluginDescription {
    scan_file(path, false)
        .unwrap()
        .into_iter()
        .find(|description| description.id == id)
        .unwrap()
}

/// Polls until the helper reports `wanted` (or a few seconds pass).
fn poll_for(remote: &mut RemotePlugin, wanted: &HostRequest) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if remote.poll().contains(wanted) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn a_remote_instrument_answers_as_the_same_one_in_process() {
    let dir = common::scratch("remote-extras-synth");
    let path = common::synth(&dir);
    let mut local = ClapInstance::load(&path, SYNTH, &HostInfo::default()).unwrap();
    let mut options = options();
    options.on_crash = OnCrash::Restart { max_restarts: 1 };
    let mut remote =
        RemotePlugin::load(&description(&path, SYNTH), &HostInfo::default(), options).unwrap();
    let attack = remote
        .params()
        .into_iter()
        .find(|param| param.name == "Attack")
        .unwrap()
        .id;
    assert_eq!(
        remote.text_to_param(attack, "0.25"),
        HostedPlugin::text_to_param(&local, attack, "0.25")
    );
    assert!(remote.text_to_param(attack, "0.25").is_some());
    assert_eq!(remote.tail(48_000.0), HostedPlugin::tail(&local, 48_000.0));
    assert!(!remote.tail_is_estimate());
    let pages = remote.remote_control_pages();
    assert_eq!(pages, HostedPlugin::remote_control_pages(&local));
    assert_eq!(
        pages
            .iter()
            .map(|page| page.name.as_str())
            .collect::<Vec<_>>(),
        ["Tone", "Envelope"]
    );
    assert!(remote.note_names().is_empty());
    let node = remote.activate(48_000.0, 256).unwrap();
    let voices = remote.voice_info().unwrap();
    assert_eq!(voices.voice_capacity, 16);
    let track = TrackInfo {
        name: Some("Lead".into()),
        color: Some([0, 128, 255, 255]),
        ..TrackInfo::default()
    };
    assert!(remote.set_track_info(&track));
    assert!(HostedPlugin::set_track_info(&mut local, &track));
    // Neither format keeps presets the user saves through the plugin.
    assert!(!remote.can_save_presets());
    assert!(matches!(
        remote.save_preset("Mine"),
        Err(HostError::Remote(_))
    ));
    // A restarted helper's plugin is told its track again, and answers as before.
    remote.kill();
    assert!(poll_for(&mut remote, &HostRequest::Restarted));
    assert_eq!(remote.remote_control_pages(), pages);
    drop(node);
}

#[test]
fn a_remote_lv2_plugins_tail_is_the_default_estimate() {
    let dir = common::scratch("remote-extras-lv2");
    let (bundle, _) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    let remote = RemotePlugin::load(&description, &HostInfo::default(), options()).unwrap();
    assert_eq!(remote.tail(48_000.0), Some(Tail::Samples(96_000)));
    assert_eq!(remote.tail(44_100.0), Some(Tail::Samples(88_200)));
    assert!(remote.tail_is_estimate());
    // Text becomes a value in the helper as in process.
    assert_eq!(remote.text_to_param(3, "12"), Some(12.0));
}

#[test]
fn a_remote_lv2_plugin_saves_presets_in_the_users_lv2_folder() {
    let dir = common::scratch("remote-extras-lv2-presets");
    let (bundle, _) = common::lv2_gain(&dir, "");
    let description = scan_file(&bundle, false).unwrap().remove(0);
    // The helper's home (and application data) folder is a scratch one.
    let home = dir.join("home");
    let mut options = options();
    options.envs.push(("HOME".into(), home.clone().into()));
    options.envs.push(("APPDATA".into(), home.into()));
    let mut remote = RemotePlugin::load(&description, &HostInfo::default(), options).unwrap();
    assert!(remote.can_save_presets());
    let saved = remote.save_preset("Mine").unwrap();
    assert!(!saved.factory);
    assert!(remote.presets().contains(&saved));
    remote.delete_preset(&saved.preset).unwrap();
    assert!(!remote.presets().contains(&saved));
}

#[test]
fn a_remote_value_is_read_on_the_hosts_side_and_follows_automation() {
    use nova_graph::{Event, EventBuffer, EventKind, NoteTarget, ProcessContext};

    const GAIN: &str = "com.freqlab.nova-gain";
    let dir = common::scratch("remote-extras-values");
    let path = common::gain(&dir);
    let mut remote =
        RemotePlugin::load(&description(&path, GAIN), &HostInfo::default(), options()).unwrap();
    let level = remote
        .params()
        .into_iter()
        .find(|param| param.name == "Gain")
        .unwrap()
        .id;
    let before = remote.param_value(level).unwrap();
    // The host's own change is there at once.
    remote.set_param(level, 0.25).unwrap();
    assert_eq!(remote.param_value(level), Some(0.25));
    // Automation changes it in the helper; a poll or two later the host has it.
    let mut node = remote.activate(48_000.0, 64).unwrap();
    let mut events = EventBuffer::default();
    events.push(Event {
        time: 0,
        kind: EventKind::ParamValue {
            param_id: level,
            note: NoteTarget::ALL,
            value: 0.75,
        },
    });
    let inputs = vec![vec![0.0_f32; 64]; 2];
    let mut outputs = vec![vec![0.0_f32; 64]; 2];
    let mut events_out = EventBuffer::default();
    node.process(&mut ProcessContext::new(
        64,
        &inputs,
        &mut outputs,
        &events,
        &mut events_out,
        None,
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    while remote.param_value(level) != Some(0.75) && Instant::now() < deadline {
        remote.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(remote.param_value(level), Some(0.75), "was {before}");
    drop(node);
}
