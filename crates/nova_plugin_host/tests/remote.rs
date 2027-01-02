//! Out-of-process hosting: plugins in a helper process (the `nova-plugin-scanner` binary),
//! processing through shared memory like the same plugin in process, with parameters,
//! notes, MIDI, transport and state carried over; and the failures in-process hosting
//! can't survive (crashes and hangs in every call, from `examples/misbehaving_plugin.rs`)
//! contained, reported and recovered from.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers fail by panicking, as the tests calling them do (clippy.toml \
              exempts only the tests); what they use depends on the target"
)]
#![allow(
    clippy::mod_module_files,
    reason = "a module test binaries share has to be a `mod.rs`; clippy exempts tests/ only outside a workspace"
)]
#![cfg(any(unix, windows))]

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use nova_alloc_check::{CheckingAllocator, assert_no_alloc};
use nova_graph::{Event, EventBuffer, EventKind, Node, NoteTarget, ProcessContext, Transport};
use nova_plugin_host::{
    ClapInstance, ContextMenuTarget, HostError, HostInfo, HostRequest, HostedPlugin, MenuChoice,
    MenuItem, OnCrash, PluginDescription, PresetLocation, PresetRef, RemoteOptions, RemotePlugin,
    scan_file,
};

#[global_allocator]
static ALLOCATOR: CheckingAllocator = CheckingAllocator;

const GAIN: &str = "com.freqlab.nova-gain";
const SYNTH: &str = "com.freqlab.nova-synth";
const BLOCK: usize = 256;

fn options() -> RemoteOptions {
    let mut options = RemoteOptions::new(env!("CARGO_BIN_EXE_nova-plugin-scanner"));
    options.envs = vec![("NOVA_REMOTE_EDITOR_OFFSCREEN".into(), "1".into())];
    options.hang_timeout = Duration::from_millis(500);
    options
}

/// The helper was killed: by `SIGKILL` on Unix; on Windows by `TerminateProcess`, which
/// a kill is there (an exit code, no signal).
fn killed(crash: &nova_plugin_host::CrashInfo) -> bool {
    #[cfg(unix)]
    return crash.signal == Some(libc::SIGKILL);
    #[cfg(windows)]
    return crash.signal.is_none() && crash.code.is_some();
}

/// The helper aborted: `SIGABRT` on Unix; on Windows the C runtime's exit code 3, or the
/// fast fail Rust's `abort` raises (`STATUS_STACK_BUFFER_OVERRUN`).
fn aborted(crash: &nova_plugin_host::CrashInfo) -> bool {
    #[cfg(unix)]
    return crash.signal == Some(libc::SIGABRT);
    #[cfg(windows)]
    return matches!(crash.code, Some(3) | Some(STACK_BUFFER_OVERRUN));
}

/// What Windows reports for a process a fast fail ended.
#[cfg(windows)]
const STACK_BUFFER_OVERRUN: i32 = 0xC000_0409_u32 as i32;

/// The helper ended abnormally: by a signal on Unix, by an exception (an `NTSTATUS`
/// error code) on Windows.
fn abnormal(crash: &nova_plugin_host::CrashInfo) -> bool {
    #[cfg(unix)]
    return crash.signal.is_some();
    #[cfg(windows)]
    return crash.code.is_some_and(|code| code as u32 >= 0xC000_0000);
}

fn description(path: &Path, id: &str) -> PluginDescription {
    scan_file(path, false)
        .unwrap()
        .into_iter()
        .find(|description| description.id == id)
        .unwrap()
}

fn param_id(plugin: &dyn HostedPlugin, name: &str) -> u32 {
    plugin
        .params()
        .into_iter()
        .find(|param| param.name == name)
        .unwrap()
        .id
}

/// A deterministic test signal.
fn noise(blocks: usize) -> Vec<Vec<Vec<f32>>> {
    let mut state = 0x1234_5678_u32;
    (0..blocks)
        .map(|_| {
            (0..2)
                .map(|_| {
                    (0..BLOCK)
                        .map(|_| {
                            state ^= state << 13;
                            state ^= state >> 17;
                            state ^= state << 5;
                            (state as f32 / u32::MAX as f32) - 0.5
                        })
                        .collect()
                })
                .collect()
        })
        .collect()
}

/// Runs `node` over `input`, one block at a time, with `events` in the first block.
fn render(
    node: &mut dyn Node,
    input: &[Vec<Vec<f32>>],
    events: &EventBuffer,
    transport: Option<&Transport>,
) -> (Vec<Vec<f32>>, Vec<Event>) {
    let outputs_count = node.layout().audio_outputs as usize;
    let mut rendered = vec![Vec::new(); outputs_count];
    let mut out_events = Vec::new();
    let mut outputs = vec![vec![0.0_f32; BLOCK]; outputs_count];
    let (empty, mut events_out) = (EventBuffer::default(), EventBuffer::default());
    for (index, block) in input.iter().enumerate() {
        events_out.clear();
        let events_in = if index == 0 { events } else { &empty };
        assert_no_alloc(|| {
            let mut context = ProcessContext::new(
                BLOCK,
                block,
                &mut outputs,
                events_in,
                &mut events_out,
                transport,
            );
            node.process(&mut context);
        });
        for (all, channel) in rendered.iter_mut().zip(&outputs) {
            all.extend_from_slice(channel);
        }
        out_events.extend(events_out.iter().copied());
    }
    (rendered, out_events)
}

#[test]
fn a_remote_plugin_processes_exactly_like_the_same_plugin_in_process() {
    let dir = common::scratch("remote-gain");
    let path = common::gain(&dir);
    let input = noise(16);
    let mut local = ClapInstance::load(&path, GAIN, &HostInfo::default()).unwrap();
    let level = param_id(&local, "Gain");
    let half = local.text_to_param(level, "-6 dB").unwrap();
    local.set_param(level, half).unwrap();
    let mut local_node = local.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let expected = render(&mut local_node, &input, &EventBuffer::default(), None).0;

    let mut remote =
        RemotePlugin::load(&description(&path, GAIN), &HostInfo::default(), options()).unwrap();
    assert_ne!(remote.process_id(), Some(std::process::id()));
    assert_eq!(remote.params(), local.params());
    remote.set_param(level, half).unwrap();
    assert_eq!(remote.param_value(level), Some(half));
    assert_eq!(
        remote.param_to_text(level, half),
        local.param_to_text(level, half)
    );
    let mut node = remote.activate(48_000.0, BLOCK as u32).unwrap();
    remote.set_offline(true).unwrap();
    assert!(remote.is_active());
    let (rendered, _) = render(node.as_mut(), &input, &EventBuffer::default(), None);
    assert_eq!(rendered, expected, "bit for bit");
    assert_eq!(remote.dropouts(), (0, 0));
    drop(node);
    remote.poll();
    assert!(
        !remote.is_active(),
        "dropping the node deactivates the plugin"
    );
}

#[test]
fn a_block_longer_than_the_activation_is_processed_whole_in_pieces() {
    let dir = common::scratch("remote-long-block");
    let path = common::gain(&dir);
    let input = noise(4);
    let mut local = ClapInstance::load(&path, GAIN, &HostInfo::default()).unwrap();
    let mut local_node = local.activate(48_000.0, 1, BLOCK as u32).unwrap();
    let expected = render(&mut local_node, &input, &EventBuffer::default(), None).0;

    // A wait no `Duration` holds falls back to the hang timeout instead of panicking.
    let mut options = options();
    options.deadline = 1e300;
    let mut remote =
        RemotePlugin::load(&description(&path, GAIN), &HostInfo::default(), options).unwrap();
    // 256-frame blocks into an activation for 100: pieces of 100, 100 and 56.
    let mut node = remote.activate(48_000.0, 100).unwrap();
    let (rendered, _) = render(node.as_mut(), &input, &EventBuffer::default(), None);
    assert_eq!(
        rendered, expected,
        "no frame past the first piece is dropped"
    );
    assert_eq!(remote.dropouts(), (0, 0));

    node.prepare(44_100.0, BLOCK);
    let (rendered, _) = render(node.as_mut(), &input[..1], &EventBuffer::default(), None);
    assert!(
        rendered.iter().flatten().all(|sample| *sample == 0.0),
        "a graph at another rate gets silence, as from a plugin in process"
    );
    assert_eq!(remote.dropouts(), (0, 0), "which is not a dropout");
    node.prepare(48_000.0, BLOCK);
    let (rendered, _) = render(node.as_mut(), &input[..1], &EventBuffer::default(), None);
    assert_eq!(rendered[0], expected[0][..BLOCK]);
}

#[test]
fn notes_midi_parameter_events_transport_and_state_reach_a_remote_instrument() {
    let dir = common::scratch("remote-synth");
    let path = common::synth(&dir);
    let mut remote =
        RemotePlugin::load(&description(&path, SYNTH), &HostInfo::default(), options()).unwrap();
    let state = remote.save_state().unwrap();
    assert!(!state.is_empty());
    let mut node = remote.activate(48_000.0, BLOCK as u32).unwrap();
    remote.set_offline(true).unwrap();
    let silence = vec![vec![vec![0.0_f32; BLOCK]; 2]; 8];
    let peak = |rendered: &[Vec<f32>]| {
        rendered
            .iter()
            .flatten()
            .fold(0.0_f32, |peak, x| peak.max(x.abs()))
    };
    let transport = Transport {
        playing: true,
        tempo: Some(120.0),
        position_beats: Some(0.0),
        ..Transport::default()
    };
    let mut events = EventBuffer::default();
    events.push(Event {
        time: 10,
        kind: EventKind::NoteOn {
            note: NoteTarget::key(60),
            velocity: 0.9,
        },
    });
    let (rendered, _) = render(node.as_mut(), &silence, &events, Some(&transport));
    assert!(peak(&rendered) > 0.01, "a CLAP note sounds");
    let mut events = EventBuffer::default();
    events.push(Event {
        time: 0,
        kind: EventKind::NoteOff {
            note: NoteTarget::key(60),
            velocity: 0.0,
        },
    });
    let release = vec![vec![vec![0.0_f32; BLOCK]; 2]; 400];
    render(node.as_mut(), &release, &events, None);
    let mut events = EventBuffer::default();
    events.push(Event {
        time: 0,
        kind: EventKind::Midi {
            port: 0,
            data: [0x90, 64, 100],
        },
    });
    let (rendered, _) = render(node.as_mut(), &silence, &events, None);
    assert!(peak(&rendered) > 0.01, "a MIDI note sounds");
    drop(node);
    remote.poll();
    // State and parameters survive a trip through the helper.
    let first = remote.params()[0].clone();
    let changed = if first.default == first.max {
        first.min
    } else {
        first.max
    };
    remote.set_param(first.id, changed).unwrap();
    let saved = remote.save_state().unwrap();
    remote.load_state(&state).unwrap();
    remote.poll();
    remote.load_state(&saved).unwrap();
    assert_eq!(remote.param_value(first.id), Some(changed));
}

#[test]
fn a_killed_helper_is_restarted_with_its_last_state_under_the_same_graph_node() {
    let dir = common::scratch("remote-restart");
    let path = common::gain(&dir);
    let mut remote =
        RemotePlugin::load(&description(&path, GAIN), &HostInfo::default(), options()).unwrap();
    let level = param_id(&remote, "Gain");
    let local = ClapInstance::load(&path, GAIN, &HostInfo::default()).unwrap();
    let quarter = local.text_to_param(level, "-12 dB").unwrap();
    // Set before activating: Nova Gain ramps changes made while it runs.
    remote.set_param(level, quarter).unwrap();
    let mut node = remote.activate(48_000.0, BLOCK as u32).unwrap();
    remote.set_offline(true).unwrap();
    let input = noise(4);
    let before = render(node.as_mut(), &input, &EventBuffer::default(), None).0;
    let first = remote.process_id();
    remote.kill();
    let requests = next_requests(&mut remote);
    assert!(
        matches!(requests[..], [HostRequest::Crashed(ref crash), HostRequest::Restarted, ..] if killed(crash)),
        "{requests:?}"
    );
    assert_ne!(remote.process_id(), first);
    assert_eq!(
        remote.param_value(level),
        Some(quarter),
        "parameters restored"
    );
    assert!(remote.is_active(), "activation restored");
    let after = render(node.as_mut(), &input, &EventBuffer::default(), None).0;
    assert_eq!(after, before, "the same node, the same sound");
}

#[test]
fn a_remote_plugin_is_configured_to_5_1_and_7_1_4_and_a_restart_keeps_its_layout() {
    let dir = common::scratch("remote-layouts");
    let path = common::gain(&dir);
    let mut remote =
        RemotePlugin::load(&description(&path, GAIN), &HostInfo::default(), options()).unwrap();
    common::gain_takes_surround_layouts(&mut remote, true);
    let five_one = nova_plugin_host::PortLayout::Surround(common::FIVE_ONE.to_vec());
    remote
        .configure_ports(&common::main_ports(6, five_one))
        .unwrap();
    let configured = remote.port_shapes();
    let node = remote.activate(48_000.0, BLOCK as u32).unwrap();
    remote.kill();
    let requests = next_requests(&mut remote);
    assert!(
        matches!(
            requests[..],
            [HostRequest::Crashed(_), HostRequest::Restarted, ..]
        ),
        "{requests:?}"
    );
    assert_eq!(
        remote.port_shapes(),
        configured,
        "the layout asked for again"
    );
    assert_eq!(node.layout().audio_outputs, 6);
    assert!(remote.is_active(), "activated again at 5.1");
}

#[test]
fn a_restart_that_changes_the_latency_is_reported() {
    let dir = common::scratch("remote-restart-latency");
    let (bundle, _) = common::misbehaving(&dir);
    let mut remote = RemotePlugin::load(
        &description(&bundle, "com.nova.test.misbehave.quiet-latency"),
        &HostInfo::default(),
        options(),
    )
    .unwrap();
    let node = remote.activate(48_000.0, BLOCK as u32).unwrap();
    assert_eq!(node.latency(), 100);
    // The plugin says nothing of what this does to its latency. The helper started in
    // its place is activated with the value, and so with another latency than the node
    // in the graph was made with.
    remote.set_param(0, 2.0).unwrap();
    remote.kill();
    let requests = next_requests(&mut remote);
    assert!(
        matches!(
            requests[..],
            [
                HostRequest::Crashed(_),
                HostRequest::Restarted,
                HostRequest::LatencyChanged
            ]
        ),
        "{requests:?}"
    );
    // Re-activating, as an application does on that request, makes a node with it.
    drop(node);
    remote.poll();
    let node = remote.activate(48_000.0, BLOCK as u32).unwrap();
    assert_eq!(node.latency(), 200);

    // A restart that changes nothing reports none.
    remote.kill();
    let requests = next_requests(&mut remote);
    assert!(
        matches!(
            requests[..],
            [HostRequest::Crashed(_), HostRequest::Restarted]
        ),
        "{requests:?}"
    );
}

#[test]
fn a_restart_that_fails_leaves_the_crash_it_followed_reported_once() {
    let dir = common::scratch("remote-restart-fails");
    let (bundle, _) = common::misbehaving(&dir);
    let mut options = options();
    options.on_crash = OnCrash::Restart { max_restarts: 1 };
    let mut remote = RemotePlugin::load(
        &description(&bundle, &common::misbehave_id("crash-state-load")),
        &HostInfo::default(),
        options,
    )
    .unwrap();
    // The restart restores this state, and the plugin crashes loading it.
    remote.save_state().unwrap();
    remote.kill();
    let requests = next_requests(&mut remote);
    assert!(
        matches!(requests[..], [HostRequest::Crashed(ref crash)] if killed(crash)),
        "{requests:?}"
    );
    assert!(
        remote.process_id().is_none(),
        "the failed restart's helper is gone"
    );
    let result = remote.save_state();
    assert!(
        matches!(result, Err(HostError::Crashed(ref crash)) if killed(crash)),
        "the crash is still the one reported: {result:?}"
    );
}

/// Stops or watches the helper by its process ID with Unix signals.
#[cfg(unix)]
#[test]
fn a_helper_that_takes_nothing_cannot_hold_the_host_in_a_send() {
    let dir = common::scratch("remote-unread");
    let path = common::gain(&dir);
    let mut options = options();
    options.on_crash = OnCrash::Silence;
    options.call_timeout = Duration::from_millis(500);
    let mut remote =
        RemotePlugin::load(&description(&path, GAIN), &HostInfo::default(), options).unwrap();
    // Stopped, it reads nothing, as a helper whose main thread is stuck in the plugin.
    let pid = remote.process_id().unwrap() as i32;
    // SAFETY: `kill` takes a pid and a signal number; the pid is the helper's, which this
    // test owns and has not reaped.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
    // Far more state than the socket's buffers hold.
    let state = vec![0_u8; 8 << 20];
    let started = Instant::now();
    let result = remote.load_state(&state);
    assert!(
        matches!(result, Err(HostError::TimedOut { ref call, .. }) if call == "load_state"),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(remote.process_id().is_none(), "the hung helper was stopped");
}

/// The first poll that reports anything, within five seconds: what a plugin (or its
/// helper's end) asks of the host arrives a poll or two after it happens.
fn next_requests(remote: &mut RemotePlugin) -> Vec<HostRequest> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let requests = remote.poll();
        if !requests.is_empty() || Instant::now() > deadline {
            return requests;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The fixture's plugins, each misbehaving in a way that ends its process.
fn misbehaving(name: &str) -> (std::path::PathBuf, RemoteOptions) {
    let dir = common::scratch(&format!("remote-{name}"));
    let (bundle, _) = common::misbehaving(&dir);
    let mut options = options();
    options.on_crash = OnCrash::Silence;
    options.call_timeout = Duration::from_secs(2);
    (bundle, options)
}

#[test]
fn crashes_in_every_kind_of_call_are_contained_and_reported() {
    let (bundle, options) = misbehaving("crashes");
    let load = |behaviour: &str| {
        RemotePlugin::load(
            &description(&bundle, &common::misbehave_id(behaviour)),
            &HostInfo::default(),
            options.clone(),
        )
    };
    let crashed = |result: Result<_, HostError>, what: &str| match result {
        Err(HostError::Crashed(info)) => {
            assert!(abnormal(&info), "{what}: {info}");
            info
        }
        Err(other) => panic!("{what}: {other}"),
        Ok(_) => panic!("{what} didn't crash"),
    };
    crashed(load("crash-init").map(drop), "init");
    let mut plugin = load("crash-activate").unwrap();
    crashed(plugin.activate(48_000.0, 64).map(drop), "activate");
    assert!(
        matches!(plugin.save_state(), Err(HostError::Crashed(_))),
        "it stays down"
    );
    let mut plugin = load("crash-state-load").unwrap();
    crashed(plugin.load_state(&1.0_f64.to_le_bytes()), "state load");
    #[cfg(target_os = "macos")]
    {
        let mut plugin = load("crash-gui").unwrap();
        crashed(plugin.open_editor("Crash").map(drop), "editor");
    }
    // A panic in the plugin's `process`, on the helper's audio thread.
    let mut plugin = load("panic-process").unwrap();
    let mut node = plugin.activate(48_000.0, 64).unwrap();
    let silence = vec![vec![vec![0.0_f32; BLOCK]; 2]; 2];
    let (rendered, _) = render(node.as_mut(), &silence, &EventBuffer::default(), None);
    assert!(rendered.iter().flatten().all(|&x| x == 0.0));
    let started = Instant::now();
    let requests = loop {
        let requests = plugin.poll();
        if !requests.is_empty() || started.elapsed() > Duration::from_secs(5) {
            break requests;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        matches!(requests[..], [HostRequest::Crashed(ref info)] if info.stderr.contains("panics in process")),
        "{requests:?}"
    );
    // Still silent, without waiting on a helper that is gone.
    let started = Instant::now();
    render(node.as_mut(), &silence, &EventBuffer::default(), None);
    assert!(started.elapsed() < Duration::from_millis(50));
}

#[test]
fn hangs_in_process_and_on_the_main_thread_are_stopped_with_a_typed_error() {
    let (bundle, options) = misbehaving("hangs");
    let load = |behaviour: &str| {
        RemotePlugin::load(
            &description(&bundle, &common::misbehave_id(behaviour)),
            &HostInfo::default(),
            options.clone(),
        )
        .unwrap()
    };
    let mut plugin = load("hang-main");
    let started = Instant::now();
    assert!(matches!(
        plugin.load_state(&1.0_f64.to_le_bytes()),
        Err(HostError::TimedOut { ref call, millis: 2000 }) if call == "load_state"
    ));
    assert!(started.elapsed() < Duration::from_secs(5));

    let mut plugin = load("hang-process");
    let mut node = plugin.activate(48_000.0, 64).unwrap();
    let block = vec![vec![vec![0.0_f32; BLOCK]; 2]; 1];
    // The first block misses its deadline (a few ms), the rest are skipped at once.
    let started = Instant::now();
    for _ in 0..20 {
        render(node.as_mut(), &block, &EventBuffer::default(), None);
    }
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(plugin.dropouts(), (1, 19));
    let started = Instant::now();
    let requests = loop {
        let requests = plugin.poll();
        if !requests.is_empty() {
            break requests;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "hang not detected"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        matches!(requests[..], [HostRequest::Crashed(ref info)] if killed(info)),
        "{requests:?}"
    );
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn a_remote_plugins_editor_opens_in_the_helpers_own_window() {
    let dir = common::scratch("remote-editor");
    let path = common::gain(&dir);
    let mut remote =
        RemotePlugin::load(&description(&path, GAIN), &HostInfo::default(), options()).unwrap();
    assert!(remote.has_gui());
    let (width, height) = remote.open_editor("Nova Gain").unwrap();
    assert!(width > 0 && height > 0, "{width} x {height}");
    remote.poll();
    remote.close_editor().unwrap();
    // Opened again after closing, as a user would.
    remote.open_editor("Nova Gain").unwrap();
    remote.close_editor().unwrap();
}

/// Runs one block that carries a parameter change, as a host's automation does: what the
/// host last read of the plugin's state is stale after it, so the next poll asks again.
fn automate(node: &mut dyn Node, param_id: u32, value: f64) {
    let mut events = EventBuffer::default();
    events.push(Event {
        time: 0,
        kind: EventKind::ParamValue {
            param_id,
            note: NoteTarget::ALL,
            value,
        },
    });
    let block = vec![vec![vec![0.0_f32; BLOCK]; 2]; 1];
    render(node, &block, &events, None);
}

fn crashes(requests: &[HostRequest]) -> usize {
    requests
        .iter()
        .filter(|request| matches!(request, HostRequest::Crashed(_)))
        .count()
}

#[test]
fn a_plugin_slow_to_save_neither_holds_a_poll_nor_is_taken_for_hung() {
    let (bundle, mut options) = misbehaving("slow-save");
    options.on_crash = OnCrash::Restart { max_restarts: 1 };
    // Far above the 400 ms save even under a sanitizer, which slows the helper several
    // times over: a save past this limit is a hang (the next test).
    options.call_timeout = Duration::from_secs(10);
    let mut plugin = RemotePlugin::load(
        &description(&bundle, &common::misbehave_id("slow-save")),
        &HostInfo::default(),
        options,
    )
    .unwrap();
    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    plugin.set_offline(true).unwrap();
    automate(node.as_mut(), 0, 1.5);
    let first = plugin.process_id();

    // This poll asks for the state; the fixture takes 400 ms to give it.
    let mut requests = plugin.poll();
    let asked = Instant::now();
    while asked.elapsed() < Duration::from_millis(700) {
        let started = Instant::now();
        requests.extend(plugin.poll());
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "a poll waited {:?} for the state",
            started.elapsed()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(crashes(&requests), 0, "{requests:?}");
    assert_eq!(plugin.process_id(), first);

    // Until the state arrives (400 ms, longer under a sanitizer): it alone holds the
    // automated value a restart restores.
    let started = Instant::now();
    while !plugin.state_is_current() && started.elapsed() < Duration::from_secs(10) {
        assert_eq!(crashes(&plugin.poll()), 0);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(plugin.state_is_current(), "the state never arrived");
    plugin.kill();
    // Until the crash is seen: the helper's exit can take a while under a sanitizer.
    let started = Instant::now();
    let requests = loop {
        let requests = plugin.poll();
        if !requests.is_empty() || started.elapsed() > Duration::from_secs(10) {
            break requests;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        matches!(
            requests[..],
            [HostRequest::Crashed(_), HostRequest::Restarted, ..]
        ),
        "{requests:?}"
    );
    assert_eq!(plugin.param_value(0), Some(1.5));
}

#[test]
fn a_save_that_outlasts_the_call_timeout_is_a_hung_helper() {
    let (bundle, mut options) = misbehaving("hung-save");
    options.call_timeout = Duration::from_millis(150);
    let mut plugin = RemotePlugin::load(
        &description(&bundle, &common::misbehave_id("slow-save")),
        &HostInfo::default(),
        options,
    )
    .unwrap();
    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    automate(node.as_mut(), 0, 1.5);
    let asked = Instant::now();
    let requests = loop {
        let requests = plugin.poll();
        if !requests.is_empty() {
            break requests;
        }
        assert!(asked.elapsed() < Duration::from_secs(5), "never stopped");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(
        asked.elapsed() >= Duration::from_millis(150),
        "stopped after {:?}, inside its time limit",
        asked.elapsed()
    );
    assert!(
        matches!(requests[..], [HostRequest::Crashed(ref info)] if killed(info)),
        "{requests:?}"
    );
    assert!(plugin.process_id().is_none());
}

#[test]
fn a_crash_found_while_a_state_is_due_costs_one_restart() {
    let (bundle, mut options) = misbehaving("crash-slow-save");
    options.on_crash = OnCrash::Restart { max_restarts: 3 };
    let mut plugin = RemotePlugin::load(
        &description(&bundle, &common::misbehave_id("crash-slow-save")),
        &HostInfo::default(),
        options,
    )
    .unwrap();
    let mut node = plugin.activate(48_000.0, BLOCK as u32).unwrap();
    automate(node.as_mut(), 0, 1.5);
    let first = plugin.process_id();
    // Asks for the state; the fixture aborts 400 ms into saving it.
    assert_eq!(crashes(&plugin.poll()), 0);

    // The next call waits for that answer first and finds the helper gone.
    let result = plugin.set_param(0, 0.5);
    assert!(
        matches!(result, Err(HostError::Crashed(ref info)) if aborted(info)),
        "{result:?}"
    );
    let second = plugin.process_id();
    assert!(second.is_some() && second != first, "restarted once");
    let requests = plugin.poll();
    assert!(
        matches!(
            requests[..],
            [HostRequest::Crashed(_), HostRequest::Restarted]
        ),
        "{requests:?}"
    );
    assert_eq!(plugin.process_id(), second, "the new helper was left alone");
}

/// A host that dies can't stop its helper, and a helper whose main thread is stuck in the
/// plugin never reads the end of the host's stream: it has to notice by itself.
/// Stops or watches the helper by its process ID with Unix signals.
#[cfg(unix)]
#[test]
fn a_helper_stuck_in_its_plugin_exits_once_its_host_has_died() {
    let dir = common::scratch("remote-orphan");
    let pid_file = dir.join("helper.pid");
    let mut host = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "dying_host_child",
            "--include-ignored",
            "--nocapture",
        ])
        .env("NOVA_DYING_HOST", &pid_file)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    host.wait().unwrap();
    let helper: i32 = std::fs::read_to_string(&pid_file)
        .expect("the host child loaded its plugin")
        .parse()
        .unwrap();
    // SAFETY: `kill` with signal 0 only asks whether the process exists.
    let alive = || unsafe { libc::kill(helper, 0) } == 0;
    let died = Instant::now();
    while alive() && died.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let outlived = alive();
    if outlived {
        // SAFETY: the helper this test's child started; not left behind by a failure.
        unsafe { libc::kill(helper, libc::SIGKILL) };
    }
    assert!(!outlived, "the helper outlived its host by ten seconds");
}

#[cfg(unix)]
#[test]
#[ignore = "run by a_helper_stuck_in_its_plugin_exits_once_its_host_has_died"]
fn dying_host_child() {
    let Some(pid_file) = std::env::var_os("NOVA_DYING_HOST") else {
        return;
    };
    let (bundle, mut options) = misbehaving("orphan");
    options.call_timeout = Duration::from_secs(60);
    let marker = std::path::PathBuf::from(&pid_file).with_extension("hanging");
    options
        .envs
        .push(("NOVA_MISBEHAVE_HANG_MARKER".into(), marker.clone().into()));
    let mut plugin = RemotePlugin::load(
        &description(&bundle, &common::misbehave_id("hang-main")),
        &HostInfo::default(),
        options,
    )
    .unwrap();
    std::fs::write(pid_file, plugin.process_id().unwrap().to_string()).unwrap();
    std::thread::spawn(move || {
        // Dies once the helper is inside the plugin's `state.load`, which the fixture
        // marks (or after ten seconds without the mark).
        let asked = Instant::now();
        while !marker.exists() && asked.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::process::abort();
    });
    let _ = plugin.load_state(&1.0_f64.to_le_bytes());
}

#[test]
fn a_remote_plugins_presets_are_listed_and_loaded_by_its_helper() {
    let dir = common::scratch("remote-presets");
    let path = common::synth(&dir);
    let mut remote =
        RemotePlugin::load(&description(&path, SYNTH), &HostInfo::default(), options()).unwrap();
    let presets = remote.presets();
    let names: Vec<&str> = presets.iter().map(|preset| preset.name.as_str()).collect();
    assert_eq!(names, ["Warm Pad", "Pluck", "Sub Bass"], "{presets:?}");
    assert!(presets.iter().all(|preset| preset.factory));
    let bass = presets[2].preset.clone();
    assert_eq!(
        bass,
        PresetRef::Clap {
            location: PresetLocation::Plugin,
            load_key: "03-sub-bass".into()
        }
    );
    remote.load_preset(&bass).unwrap();
    let state = String::from_utf8(remote.save_state().unwrap()).unwrap();
    assert!(state.contains("\"cutoff\":600.0"), "{state}");
    // Another format's preset, and a file that isn't there, are refused.
    assert!(
        remote
            .load_preset(&PresetRef::Program { index: 0 })
            .is_err()
    );
    let missing = PresetRef::Clap {
        location: PresetLocation::Plugin,
        load_key: "no-such-preset".into(),
    };
    assert!(remote.load_preset(&missing).is_err());
}

#[test]
fn a_remote_plugins_menus_have_the_hosts_items_even_after_a_restart() {
    let dir = common::scratch("remote-menu");
    let (bundle, _) = common::menu_plugin(&dir);
    let mut options = options();
    options.on_crash = OnCrash::Restart { max_restarts: 1 };
    let mut remote = RemotePlugin::load(
        &description(&bundle, "com.nova.test.menu"),
        &HostInfo::default(),
        options,
    )
    .unwrap();
    let items = vec![MenuItem::Entry {
        label: "Learn MIDI".into(),
        enabled: true,
        action: 101,
    }];
    remote.set_context_menu_items(&items);
    let target = ContextMenuTarget::Param(7);
    let menu = remote.popup_menu(target).unwrap();
    assert_eq!(menu.host, items);
    assert!(!menu.plugin.is_empty());
    remote
        .choose_context_menu_item(target, MenuChoice::Plugin(2))
        .unwrap();
    assert!(
        remote
            .choose_context_menu_item(target, MenuChoice::Plugin(99))
            .is_err(),
        "the plugin refuses an action it doesn't have"
    );
    remote.poll();
    remote
        .choose_context_menu_item(target, MenuChoice::Host(101))
        .unwrap();
    assert!(
        next_requests(&mut remote).contains(&HostRequest::ContextMenuAction {
            target,
            action: 101
        })
    );
    // A new helper is told the items again.
    remote.kill();
    let requests = next_requests(&mut remote);
    assert!(requests.contains(&HostRequest::Restarted), "{requests:?}");
    assert_eq!(remote.popup_menu(target).unwrap().host, items);
}

/// How long the host's main thread spends in each poll of a helper whose plugin keeps its
/// own main thread busy (40 ms at a time, as a heavily drawing editor does), over a second
/// of polls at a host's pace: the host must not wait on the helper's work.
#[test]
fn polling_a_helper_busy_on_its_main_thread_costs_the_host_nothing() {
    let (bundle, options) = misbehaving("slow-main");
    let mut plugin = RemotePlugin::load(
        &description(&bundle, &common::misbehave_id("slow-main")),
        &HostInfo::default(),
        options,
    )
    .unwrap();
    let mut times = Vec::new();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(1) {
        let poll = Instant::now();
        plugin.poll();
        times.push(poll.elapsed());
        std::thread::sleep(Duration::from_millis(15));
    }
    times.sort();
    let worst = times.last().copied().unwrap_or_default();
    let median = times[times.len() / 2];
    println!(
        "{} polls: median {:.2} ms, worst {:.2} ms",
        times.len(),
        median.as_secs_f64() * 1e3,
        worst.as_secs_f64() * 1e3
    );
    // Waiting on the helper would cost a poll a good part of its 40 ms of work. A poll the
    // scheduler preempts can take one of its ticks (about 15.6 ms on Windows) without the
    // host having waited, so the worst poll is held under half the helper's work, and
    // nearly every poll to a few milliseconds.
    let p95 = times[times.len() * 95 / 100];
    assert!(
        p95 < Duration::from_millis(5),
        "polls waited on the helper: 95% took up to {p95:?}"
    );
    assert!(
        worst < Duration::from_millis(20),
        "a poll waited {worst:?} on the helper"
    );
    // The parameter list and a value's text cross once; asked again, they don't wait.
    let params = plugin.params();
    let first = params.first().expect("the fixture has a parameter");
    let text = plugin.param_to_text(first.id, first.default);
    let again = Instant::now();
    assert_eq!(plugin.params().len(), params.len());
    assert_eq!(plugin.param_to_text(first.id, first.default), text);
    assert!(
        again.elapsed() < Duration::from_millis(2),
        "asked again, the list and the text waited {:?}",
        again.elapsed()
    );
}

/// Two helpers that never answer a block, in series in one graph's block: with a shared
/// budget the audio thread waits on both for no more than it, where each alone would wait
/// for its own (much longer) deadline.
#[test]
fn out_of_process_plugins_in_one_block_share_its_time() {
    let (bundle, mut options) = misbehaving("shared-budget");
    // Each would wait twenty blocks' time on its own.
    options.deadline = 20.0;
    let budget = std::sync::Arc::new(nova_plugin_host::BlockBudget::new());
    options.budget = Some(budget.clone());
    let load = || {
        RemotePlugin::load(
            &description(&bundle, &common::misbehave_id("hang-process")),
            &HostInfo::default(),
            options.clone(),
        )
        .unwrap()
    };
    let (mut first, mut second) = (load(), load());
    let mut nodes = [
        first.activate(48_000.0, BLOCK as u32).unwrap(),
        second.activate(48_000.0, BLOCK as u32).unwrap(),
    ];
    let silence = vec![vec![0.0_f32; BLOCK]; 2];
    let mut outputs = vec![vec![0.0_f32; BLOCK]; 2];
    let (events_in, mut events_out) = (EventBuffer::default(), EventBuffer::default());
    budget.start(Duration::from_millis(5));
    let started = Instant::now();
    for node in &mut nodes {
        let mut context = ProcessContext::new(
            BLOCK,
            &silence,
            &mut outputs,
            &events_in,
            &mut events_out,
            None,
        );
        node.process(&mut context);
    }
    let waited = started.elapsed();
    println!("two hung helpers, one 5 ms budget: waited {waited:?}");
    // Twenty blocks of 256 frames at 48 kHz is over 100 ms each.
    assert!(waited < Duration::from_millis(30), "waited {waited:?}");
}
