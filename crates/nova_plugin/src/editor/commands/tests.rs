use super::midi::send_editor_midi;
use std::sync::atomic::Ordering;

use super::*;

/// Nova's own parameter menu and bus-set requests.
mod menu;

struct NoHost;
impl nova_plugin_api::HostParams for NoHost {
    fn request_flush(&self) {}
}
impl nova_plugin_api::HostState for NoHost {
    fn mark_dirty(&self) {}
}
impl nova_plugin_api::HostLifecycle for NoHost {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {}
}

#[test]
fn an_optional_argument_of_the_wrong_type_is_an_error_not_an_absence() {
    assert_eq!(typed_optional::<String>(None, "path"), Ok(None));
    assert_eq!(
        typed_optional::<String>(Some(json!("/tmp/a.preset")), "path"),
        Ok(Some("/tmp/a.preset".to_string()))
    );
    assert_eq!(
        typed_optional::<String>(Some(json!(7)), "path"),
        Err("argument 'path': invalid type: integer `7`, expected a string".to_string())
    );
    assert!(typed_optional::<Vec<f32>>(Some(json!({ "0": 1 })), "values").is_err());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pushed {
    Begin(u32),
    Value(u32),
    End(u32),
}

/// Records each parameter event pushed into a host's output list, taking at most `room`
/// of them.
struct Recorder {
    events: Vec<Pushed>,
    room: usize,
}

impl nova_plugin_api::OutputEventList for Recorder {
    fn try_push(&mut self, event: nova_plugin_api::OutputEvent<'_>) -> bool {
        use nova_plugin_api::OutputEvent;
        if self.events.len() == self.room {
            return false;
        }
        self.events.push(match event {
            OutputEvent::ParamGestureBegin(event) => Pushed::Begin(event.param_id),
            OutputEvent::ParamValue(event) => Pushed::Value(event.param_id),
            OutputEvent::ParamGestureEnd(event) => Pushed::End(event.param_id),
            other => panic!("unexpected {other:?}"),
        });
        true
    }
}

#[test]
fn editor_gestures_reach_the_host_in_order_even_when_the_queue_is_full() {
    let shared = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    let id = shared.info.params[0].id;
    // What the editor's begin / set / set / end commands queue: the second value takes
    // the place of the first while both wait.
    shared.gestures.begin(id);
    shared.gestures.value(id, 0.25);
    shared.gestures.value(id, 0.5);
    shared.gestures.end(id);
    let mut recorder = Recorder {
        events: Vec::new(),
        room: 2,
    };
    // A host whose queue takes two events this time: the rest wait for the next call.
    shared
        .gestures
        .drain(&mut nova_plugin_api::OutputEvents::from_list(&mut recorder));
    assert_eq!(recorder.events, [Pushed::Begin(id), Pushed::Value(id)]);
    recorder.room = 16;
    shared
        .gestures
        .drain(&mut nova_plugin_api::OutputEvents::from_list(&mut recorder));
    assert_eq!(
        recorder.events,
        [Pushed::Begin(id), Pushed::Value(id), Pushed::End(id)]
    );
}

#[test]
fn user_presets_save_list_load_and_delete_natively() {
    let folder = std::env::temp_dir().join(format!("nova-user-presets-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    // SAFETY: no other test in this crate reads or writes this variable.
    unsafe { std::env::set_var("NOVA_USER_PRESETS", &folder) };
    let shared = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    let spec = shared.info.params[0];
    let quiet = spec.clamp(spec.min + 0.25 * (spec.max - spec.min));
    shared.params.set_at(0, quiet);
    let path = shared
        .save_user_preset("Quiet / Night", "Pads", None)
        .unwrap();
    assert!(path.starts_with(&folder), "into the user folder");
    let listed = crate::user_presets::list(shared.info);
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].name.as_str(), listed[0].category.as_str()),
        ("Quiet / Night", "Pads")
    );
    // Change the value, load the preset: it comes back.
    shared.params.set_at(0, spec.max);
    assert_eq!(shared.load_user_preset(&path).unwrap(), "Quiet / Night");
    assert_eq!(shared.params.get_at(0), quiet);
    // Deleting works only inside the folder.
    let outside =
        std::env::temp_dir().join(format!("nova-outside-{}.novapreset", std::process::id()));
    std::fs::write(&outside, b"{}").unwrap();
    assert!(crate::user_presets::delete(shared.info, &outside).is_err());
    crate::user_presets::delete(shared.info, &path).unwrap();
    assert!(crate::user_presets::list(shared.info).is_empty());
    let _ = std::fs::remove_file(&outside);
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn custom_text_hooks_serve_hosts_and_the_editor() {
    use nova_plugin_api::PluginParamsQuery;
    // The test plugin's parameters, with the first marked `custom_text`.
    let mut params = crate::offline::tests::INFO.params.to_vec();
    params[0].custom_text = true;
    let info: &'static crate::PluginInfo = Box::leak(Box::new(crate::PluginInfo {
        params: Box::leak(params.into_boxed_slice()),
        ..crate::offline::tests::INFO
    }));
    let shared = crate::shared::Shared::new(
        info,
        crate::shared::HostHandles {
            params: Arc::new(NoHost),
            state: Arc::new(NoHost),
            lifecycle: Arc::new(NoHost),
            gui: None,
            audio_ports: None,
            note_ports: None,
            fault: Arc::default(),
        },
        crate::shared::PluginConstants {
            // "x2.00" style text, and "half" read back as 0.5; anything else falls back.
            text: |index, plain, _| (index == 0).then(|| format!("x{plain:.2}")),
            parse: |_, text, _| (text == "half").then_some(0.5),
            ..crate::shared::PluginConstants::inert()
        },
    );
    let spec = info.params[0];
    let params = crate::shared::ParamsExtension(shared.clone());
    let host = spec.to_host(0.5);
    assert_eq!(params.value_to_text(spec.id, host).unwrap(), "x0.50");
    assert_eq!(params.text_to_value(spec.id, "half").unwrap(), host);
    // Nova's parser still reads plain numbers.
    assert_eq!(
        params.text_to_value(spec.id, "0.25").unwrap(),
        spec.to_host(0.25)
    );
    assert_eq!(shared.format_param(0, 1.0), "x1.00");
    // Text neither parser reads is refused.
    assert!(params.text_to_value(spec.id, "loud").is_err());
    // Without the flag the hook isn't called.
    let plain = crate::shared::Shared::new(
        &crate::offline::tests::INFO,
        crate::shared::HostHandles {
            params: Arc::new(NoHost),
            state: Arc::new(NoHost),
            lifecycle: Arc::new(NoHost),
            gui: None,
            audio_ports: None,
            note_ports: None,
            fault: Arc::default(),
        },
        crate::shared::PluginConstants {
            text: |_, _, _| Some("hook".into()),
            ..crate::shared::PluginConstants::inert()
        },
    );
    assert_ne!(plain.format_param(0, 0.5), "hook");
}

#[test]
fn the_editor_size_and_user_scale_are_kept_with_the_session() {
    use nova_plugin_api::GuiSize;
    static RESIZABLE: crate::PluginInfo = crate::PluginInfo {
        ui: crate::UiInfo {
            min_size: (200, 150),
            max_size: (1600, 1200),
            resizable: true,
            ..crate::offline::tests::INFO.ui
        },
        ..crate::offline::tests::INFO
    };
    let make = || {
        crate::shared::Shared::bare(
            &RESIZABLE,
            Arc::new(NoHost),
            Arc::new(NoHost),
            Arc::new(NoHost),
        )
    };
    let handle = || {
        nova_gui_host::GuiResizeHandle::new(
            GuiSize {
                width: 400,
                height: 300,
            },
            nova_gui_host::GuiSizeLimits {
                min: GuiSize {
                    width: 200,
                    height: 150,
                },
                max: GuiSize {
                    width: 1600,
                    height: 1200,
                },
            },
            true,
            false,
        )
    };
    let first = make();
    let resize = handle();
    let _ = first.editor.resize.set(resize.clone());
    // The user dragged it to 800 × 500 and zoomed to 125%.
    resize.restore_size(GuiSize {
        width: 800,
        height: 500,
    });
    crate::shared::set_nova_editor_setting(
        &mut first.editor.state.lock(),
        "userScale",
        serde_json::json!(1.25),
    );
    first.remember_window();
    let saved = first.save_state_bytes().unwrap();
    let text = String::from_utf8_lossy(&saved).into_owned();
    assert!(text.contains(r#""window":[800,500]"#), "{text}");
    // Another instance (the session reopened) opens at that size and zoom.
    let second = make();
    let reopened = handle();
    let _ = second.editor.resize.set(reopened.clone());
    second
        .restore_state_bytes(&saved, crate::shared::Restore::Session)
        .unwrap();
    assert_eq!(
        reopened.current_size(),
        GuiSize {
            width: 800,
            height: 500
        }
    );
    assert_eq!(second.user_scale(), 1.25);
    // Back at plugin.toml's size, nothing is saved for it.
    reopened.restore_size(GuiSize {
        width: 400,
        height: 300,
    });
    second.remember_window();
    assert!(!String::from_utf8_lossy(&second.save_state_bytes().unwrap()).contains("window"));
    // A hand-edited size outside the limits is clamped: to max_size times the 125 % zoom,
    // so the zoomed page has max_size's room in its own pixels.
    let huge = text.replace("[800,500]", "[90000,90000]");
    second
        .restore_state_bytes(huge.as_bytes(), crate::shared::Restore::Session)
        .unwrap();
    assert_eq!(
        reopened.current_size(),
        GuiSize {
            width: 2000,
            height: 1500
        }
    );
    // Unzoomed, the limits are plugin.toml's.
    let unzoomed = huge.replace(r#""userScale":1.25"#, r#""userScale":1.0"#);
    assert_ne!(unzoomed, huge);
    second
        .restore_state_bytes(unzoomed.as_bytes(), crate::shared::Restore::Session)
        .unwrap();
    assert_eq!(
        reopened.current_size(),
        GuiSize {
            width: 1600,
            height: 1200
        }
    );
}

#[test]
fn host_modulation_reaches_the_editor_payload() {
    let shared = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    let generation = || shared.host.modulation_generation.load(Ordering::Acquire);
    let start = generation();
    assert_eq!(super::modulation_json(&shared), serde_json::json!({}));
    // Gain 0..2 at 1.0, modulated by a quarter of its range: 1.5. Atomic stores only.
    nova_alloc_check::assert_no_alloc(|| shared.host.set_modulation(0, 0.25));
    assert_eq!(generation(), start + 1);
    assert_eq!(
        super::modulation_json(&shared),
        serde_json::json!({ "gain": 1.5 })
    );
    shared.host.set_modulation(0, 0.25);
    assert_eq!(generation(), start + 1, "the same amount is no change");
    shared.host.set_modulation(0, 0.0);
    assert_eq!(
        super::modulation_json(&shared),
        serde_json::json!({}),
        "unmodulated again"
    );
}

#[test]
fn host_indications_reach_the_editor_payload() {
    use nova_plugin_api::{ParamAutomation, PluginParamIndicationExtension};
    let shared = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    let extension = crate::shared::ParamIndicationExtension(shared.clone());
    let spec = &shared.info.params[0];
    let generation = || shared.host.indication_generation.load(Ordering::Acquire);
    let start = generation();
    extension.set_mapping(
        spec.id,
        true,
        Some([255, 0, 0, 255]),
        Some("Knob 1".into()),
        None,
    );
    extension.set_automation(spec.id, ParamAutomation::Playing, None);
    assert_eq!(generation(), start + 2);
    let payload = indications_json(&shared);
    assert_eq!(
        payload[spec.key],
        json!({
            "mapped": true, "mappingColor": [255, 0, 0, 255], "label": "Knob 1",
            "description": null, "automation": "playing", "automationColor": null,
        })
    );
    // The same again changes nothing; clearing both removes the entry.
    extension.set_automation(spec.id, ParamAutomation::Playing, None);
    assert_eq!(generation(), start + 2);
    extension.set_mapping(spec.id, false, Some([1, 2, 3, 4]), None, None);
    extension.set_automation(spec.id, ParamAutomation::None, None);
    assert_eq!(indications_json(&shared), json!({}));
    // Unknown parameters are ignored.
    extension.set_mapping(0xdead, true, None, None, None);
    assert_eq!(indications_json(&shared), json!({}));
}

#[test]
fn editor_midi_reaches_the_dsp_note_queue() {
    use crate::events::EventKind;
    let shared = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    send_editor_midi(&shared, &[[0x90, 60, 100], [0xb1, 1, 64], [0xe0, 0, 0x40]]).unwrap();
    let mut received = Vec::new();
    while let Some(event) = shared.editor.notes.pop() {
        received.push(event);
    }
    assert_eq!(received.len(), 3, "{received:?}");
    assert!(matches!(
        received[0].kind,
        EventKind::NoteOn { key: 60, .. }
    ));
    // A bad message refuses the whole batch.
    assert!(send_editor_midi(&shared, &[[0x90, 60, 100], [0xf0, 0, 0]]).is_err());
    assert!(send_editor_midi(&shared, &[[0x90, 200, 100]]).is_err());
    assert!(shared.editor.notes.pop().is_none());
}

#[test]
fn host_midi_reaches_a_listening_editor_as_midi1() {
    use crate::events::{Event, EventKind};
    let shared = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    let on = Event {
        time: 3,
        kind: EventKind::NoteOn {
            key: 60,
            channel: 2,
            velocity: 0.0,
            note_id: 7,
            port: 0,
        },
    };
    // Nobody listening: nothing queued.
    shared.editor.mirror_midi(&on);
    assert!(shared.editor.midi.pop().is_none());
    shared.editor.midi_wanted.store(true, Ordering::Relaxed);
    let events = [
        on,
        Event {
            time: 4,
            kind: EventKind::NoteOff {
                key: Some(60),
                channel: Some(2),
                velocity: 0.5,
                note_id: 7,
                port: 0,
            },
        },
        // A wildcard release has no MIDI 1.0 form.
        Event {
            time: 4,
            kind: EventKind::NoteOff {
                key: None,
                channel: None,
                velocity: 0.0,
                note_id: 7,
                port: 0,
            },
        },
        Event {
            time: 5,
            kind: EventKind::Control {
                channel: 0,
                controller: 74,
                value: 1.0,
            },
        },
        Event {
            time: 6,
            kind: EventKind::PitchBend {
                channel: 1,
                value: 0.0,
            },
        },
    ];
    for event in &events {
        shared.editor.mirror_midi(event);
    }
    let mut received = Vec::new();
    while let Some(data) = shared.editor.midi.pop() {
        received.push(data);
    }
    assert_eq!(
        received,
        vec![
            [0x92, 60, 1], // velocity 0 would read as a release
            [0x82, 60, 64],
            [0xb0, 74, 127],
            [0xe1, 0, 0x40],
        ]
    );
}

#[test]
fn the_editor_cannot_write_read_only_parameters() {
    static OUTPUT_PARAMS: &[nova_params::ParamSpec] = &[nova_params::ParamSpec {
        readonly: true,
        ..crate::offline::tests::INFO.params[0]
    }];
    static OUTPUT_INFO: crate::PluginInfo = crate::PluginInfo {
        params: OUTPUT_PARAMS,
        ..crate::offline::tests::INFO
    };
    let output = crate::shared::Shared::bare(
        &OUTPUT_INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    assert!(writable(&output, 0).is_err());
    let input = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    assert_eq!(writable(&input, 0), Ok(0));
}

#[test]
fn nova_editor_settings_survive_a_malformed_restored_state() {
    // A restored chunk whose editor state holds a non-object where Nova's settings go
    // (or isn't an object at all) is replaced instead of panicking.
    for restored in [
        json!({ "nova": 5, "page": "main" }),
        json!("text"),
        json!(null),
    ] {
        let mut editor = restored.clone();
        set_nova_editor_setting(&mut editor, "preset", json!("Warm"));
        set_nova_editor_setting(&mut editor, "keyboardMode", json!("host"));
        assert_eq!(editor[NOVA_EDITOR_KEY]["preset"], "Warm");
        assert_eq!(editor[NOVA_EDITOR_KEY]["keyboardMode"], "host");
        if restored.is_object() {
            assert_eq!(editor["page"], "main", "the page's own state stays");
        }
    }
}

#[test]
fn renaming_a_parameter_asks_the_host_to_rescan_its_info() {
    use nova_plugin_api::PluginParamsQuery;
    /// Records each `host_params.rescan` call's flags.
    #[derive(Default)]
    struct Rescans(std::sync::Mutex<Vec<nova_plugin_api::ParamRescanFlags>>);
    impl nova_plugin_api::HostParams for Rescans {
        fn request_flush(&self) {}
        fn rescan(&self, flags: nova_plugin_api::ParamRescanFlags) {
            self.0.lock().unwrap().push(flags);
        }
    }
    let host = Arc::new(Rescans::default());
    let shared = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        host.clone(),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    let params = crate::shared::ParamsExtension(shared.clone());
    shared.rename_param(0, Some("Drive".into())).unwrap();
    assert_eq!(params.get_info(0).unwrap().name, "Drive");
    // Info, once: the same name again changes nothing.
    shared.rename_param(0, Some("Drive".into())).unwrap();
    assert_eq!(
        *host.0.lock().unwrap(),
        [nova_plugin_api::ParamRescanFlags::INFO]
    );
    shared.rename_param(0, None).unwrap();
    assert_eq!(params.get_info(0).unwrap().name, "Gain");
    assert_eq!(host.0.lock().unwrap().len(), 2);
    assert!(shared.rename_param(9, None).is_err());
}

#[test]
fn a_hidden_page_gets_the_latest_value_of_each_changed_parameter_when_it_shows() {
    let shared = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    let signals = Rc::new(
        SignalBridge::new(
            shared.sources.clone(),
            crate::editor::signal_specs(crate::offline::tests::INFO.signals, &shared.sources),
        )
        .unwrap(),
    );
    let session = EditorSession::new(shared.clone(), signals.clone());
    shared.params.drain_dirty(|_, _| {});
    let spec = &shared.info.params[0];
    let pushed_value = |values: &[Value]| -> Vec<f64> {
        values
            .iter()
            .map(|value| value[1].as_f64().unwrap())
            .collect()
    };

    session.hold_params(true);
    // Automation while the page is hidden: nothing goes out.
    shared.params.set_at(0, spec.denormalize(0.2));
    let latest = shared.params.set_at(0, spec.denormalize(0.6));
    assert!(session.params_to_push().is_empty(), "held");
    // Shown: one value, the latest.
    session.params_held.set(false);
    let values = session.params_to_push();
    assert_eq!(values.len(), 1);
    assert_eq!(values[0][0], json!(spec.id));
    assert_eq!(pushed_value(&values), [latest]);

    // A state load while hidden goes out whole: its values with it.
    session.hold_params(true);
    let loaded = shared.params.set_at(0, spec.denormalize(0.9));
    shared
        .editor
        .state_generation
        .fetch_add(1, Ordering::AcqRel);
    assert_eq!(pushed_value(&session.params_to_push()), [loaded]);

    // A reloaded page starts unheld.
    session.forget_page_state();
    shared.params.set_at(0, spec.denormalize(0.1));
    assert_eq!(session.params_to_push().len(), 1);
    signals.shutdown();
}

#[test]
fn a_reloaded_page_starts_without_the_old_pages_keyboard_and_midi_state() {
    let shared = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    let signals = Rc::new(
        SignalBridge::new(
            shared.sources.clone(),
            crate::editor::signal_specs(crate::offline::tests::INFO.signals, &shared.sources),
        )
        .unwrap(),
    );
    let session = EditorSession::new(shared.clone(), signals.clone());
    session.text_focused.set(true);
    session
        .claimed_keys
        .replace(vec![parse_chord("Space").unwrap()]);
    shared.editor.midi_wanted.store(true, Ordering::Relaxed);

    session.forget_page_state();
    let routing = session.routing();
    assert_eq!(
        routing.key_event_default(),
        nova_webview_editor::nova_webview::KeyEventDestination::Parent,
        "keys go back to the host"
    );
    assert!(routing.key_event_rules().is_empty(), "no stale claims");
    assert!(!shared.editor.midi_wanted.load(Ordering::Relaxed));
    signals.shutdown();
}

#[test]
fn the_pages_initial_data_is_the_hello_answer_and_leaves_the_session_as_it_was() {
    let shared = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        Arc::new(NoHost),
    );
    let signals = Rc::new(
        SignalBridge::new(
            shared.sources.clone(),
            crate::editor::signal_specs(crate::offline::tests::INFO.signals, &shared.sources),
        )
        .unwrap(),
    );
    let session = EditorSession::new(shared.clone(), signals.clone());
    let (host_context, _writer) = nova_plugin_api::HostContext::detect_current(None);
    shared.params.drain_dirty(|_, _| {});
    let spec = &shared.info.params[0];
    let value = shared.params.set_at(0, spec.denormalize(0.7));
    session.hold_params(true);

    let data = session.hello(&host_context);
    assert_eq!(data["params"][0]["id"], json!(spec.id));
    assert_eq!(data["params"][0]["value"], json!(value));
    assert_eq!(data["plugin"]["id"], json!(shared.info.id));
    // The page hides its resize grip when plugin.toml says the editor doesn't resize.
    assert_eq!(
        data["plugin"]["ui"]["resizable"],
        json!(shared.info.ui.resizable)
    );
    // Read, not answered: the change still waits for the page's own hello, and a hidden
    // page's hold stands.
    assert!(session.params_held.get());
    let mut dirty = Vec::new();
    shared.params.drain_dirty(|index, _| dirty.push(index));
    assert_eq!(dirty, [0]);
    signals.shutdown();
}

/// A host that counts restart requests.
#[derive(Default)]
struct Restarts(std::sync::atomic::AtomicU32);
impl nova_plugin_api::HostLifecycle for Restarts {
    fn request_restart(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
    fn request_process(&self) {}
    fn request_callback(&self) {}
}

#[test]
fn a_processor_fault_reaches_the_page_and_its_reload_asks_the_host_to_restart() {
    let restarts = Arc::new(Restarts::default());
    let shared = crate::shared::Shared::bare(
        &crate::offline::tests::INFO,
        Arc::new(NoHost),
        Arc::new(NoHost),
        restarts.clone(),
    );
    let signals = Rc::new(
        SignalBridge::new(
            shared.sources.clone(),
            crate::editor::signal_specs(crate::offline::tests::INFO.signals, &shared.sources),
        )
        .unwrap(),
    );
    let session = EditorSession::new(shared.clone(), signals.clone());
    let (host_context, _writer) = nova_plugin_api::HostContext::detect_current(None);
    assert_eq!(session.hello(&host_context)["fault"], Value::Null);
    assert_eq!(session.fault_to_push(), None);
    assert!(!shared.host.reload(), "nothing to reload while it runs");

    // The backend's latch trips on the audio thread: allocation-free.
    nova_alloc_check::assert_no_alloc(|| {
        shared
            .host
            .fault
            .trip(Some(std::borrow::Cow::Borrowed("index out of bounds")));
    });
    let message = if cfg!(debug_assertions) {
        json!("index out of bounds")
    } else {
        Value::Null
    };
    assert_eq!(
        session.fault_to_push(),
        Some(json!({ "message": message })),
        "the panic's text in debug builds only"
    );
    assert_eq!(session.fault_to_push(), None, "pushed once");
    assert_eq!(
        session.hello(&host_context)["fault"],
        json!({ "message": message })
    );

    assert!(shared.host.reload());
    assert_eq!(restarts.0.load(Ordering::Relaxed), 1);
    // The restart's activation rearms the latch: the page hears it ran again.
    shared.host.fault.clear();
    assert_eq!(session.fault_to_push(), Some(Value::Null));
    signals.shutdown();
}
