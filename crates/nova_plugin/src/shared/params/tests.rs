//! Parameter names and text that follow the plugin's state (`Dsp::param_name`,
//! `Dsp::param_text`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use nova_plugin_api::{ParamRescanFlags, PluginParamsQuery};

use crate::data::DataMap;
use crate::shared::{HostHandles, ParamsExtension, PluginConstants, Shared};

/// Records the host's rescans, main-thread callback requests, and news of note names and
/// controller pages.
#[derive(Default)]
struct Host {
    rescans: Mutex<Vec<ParamRescanFlags>>,
    callbacks: AtomicUsize,
    note_names_changed: AtomicUsize,
    pages_changed: AtomicUsize,
}

impl nova_plugin_api::HostParams for Host {
    fn request_flush(&self) {}
    fn rescan(&self, flags: ParamRescanFlags) {
        self.rescans.lock().unwrap().push(flags);
    }
    fn remote_controls_changed(&self) {
        self.pages_changed.fetch_add(1, Ordering::Relaxed);
    }
}
impl nova_plugin_api::HostNotePorts for Host {
    fn note_names_changed(&self) {
        self.note_names_changed.fetch_add(1, Ordering::Relaxed);
    }
}
impl nova_plugin_api::HostState for Host {
    fn mark_dirty(&self) {}
}
impl nova_plugin_api::HostLifecycle for Host {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {
        self.callbacks.fetch_add(1, Ordering::Relaxed);
    }
}

/// The effect the plugin data names, if any.
fn effect<'a>(state: &crate::ParamState<'a>) -> Option<&'a str> {
    state.data().get("effect")?.as_str()
}

/// The test plugin, its one parameter named and shown for the effect the plugin data names:
/// a slot's control.
fn slot_plugin(host: &Arc<Host>) -> Arc<Shared> {
    let mut params = crate::offline::tests::INFO.params.to_vec();
    params[0].custom_text = true;
    let info: &'static crate::PluginInfo = Box::leak(Box::new(crate::PluginInfo {
        params: Box::leak(params.into_boxed_slice()),
        ..crate::offline::tests::INFO
    }));
    Shared::new(
        info,
        HostHandles {
            params: host.clone(),
            state: host.clone(),
            lifecycle: host.clone(),
            gui: None,
            audio_ports: None,
            note_ports: None,
            #[cfg(any(feature = "editor", feature = "native-editor"))]
            fault: Arc::default(),
        },
        PluginConstants {
            name: |index, state| {
                let effect = effect(state)?;
                (index == 0).then(|| format!("FX 1 {effect}"))
            },
            text: |index, plain, state| {
                (index == 0 && effect(state) == Some("Delay"))
                    .then(|| format!("{:.0} ms", plain * 250.0))
            },
            parse: |index, text, state| {
                let ms = text.strip_suffix(" ms")?.parse::<f64>().ok()?;
                (index == 0 && effect(state) == Some("Delay")).then_some(ms / 250.0)
            },
            ..PluginConstants::inert()
        },
    )
}

fn data(effect: &str) -> DataMap {
    DataMap::from_iter([("effect".to_string(), effect.into())])
}

#[test]
fn a_name_follows_the_plugin_data_and_the_host_hears_when_it_changes() {
    let host = Arc::new(Host::default());
    let shared = slot_plugin(&host);
    let params = ParamsExtension(shared.clone());
    let name = || params.get_info(0).unwrap().name;
    assert_eq!(name(), "Gain");
    shared.set_data(data("Delay"), true);
    assert_eq!(name(), "FX 1 Delay");
    assert_eq!(
        *host.rescans.lock().unwrap(),
        [ParamRescanFlags::INFO | ParamRescanFlags::TEXT]
    );
    // The same names again tell the host nothing.
    shared.set_data(data("Delay"), true);
    assert_eq!(host.rescans.lock().unwrap().len(), 1);
    // A session load is a data change too.
    shared.set_data(data("Reverb"), true);
    assert_eq!(name(), "FX 1 Reverb");
    assert_eq!(host.rescans.lock().unwrap().len(), 2);
    shared.set_data(DataMap::new(), true);
    assert_eq!(name(), "Gain", "plugin.toml's");
}

#[cfg(feature = "editor")]
#[test]
fn the_editors_name_for_a_parameter_comes_before_the_plugins() {
    let shared = slot_plugin(&Arc::new(Host::default()));
    let params = ParamsExtension(shared.clone());
    shared.set_data(data("Delay"), true);
    shared.rename_param(0, Some("Echo".into())).unwrap();
    assert_eq!(params.get_info(0).unwrap().name, "Echo");
    shared.rename_param(0, None).unwrap();
    assert_eq!(params.get_info(0).unwrap().name, "FX 1 Delay");
}

#[test]
fn the_first_names_are_there_before_any_host_asks() {
    let host = Arc::new(Host::default());
    let mut constants = PluginConstants::inert();
    constants.name = |_, _| Some("Drive".into());
    let shared = Shared::new(
        &crate::offline::tests::INFO,
        HostHandles {
            params: host.clone(),
            state: host.clone(),
            lifecycle: host.clone(),
            gui: None,
            audio_ports: None,
            note_ports: None,
            #[cfg(any(feature = "editor", feature = "native-editor"))]
            fault: Arc::default(),
        },
        constants,
    );
    assert_eq!(ParamsExtension(shared).get_info(0).unwrap().name, "Drive");
    assert!(host.rescans.lock().unwrap().is_empty());
}

#[test]
fn a_values_text_and_typed_text_follow_the_plugin_data() {
    let shared = slot_plugin(&Arc::new(Host::default()));
    let params = ParamsExtension(shared.clone());
    let spec = shared.info.params[0];
    let text = || params.value_to_text(spec.id, spec.to_host(2.0)).unwrap();
    assert_ne!(text(), "500 ms", "Nova's text with no effect");
    let typed = |text: &str| params.text_to_value(spec.id, text).ok();
    assert_eq!(typed("500 ms"), None, "not a delay yet");
    shared.set_data(data("Delay"), true);
    assert_eq!(text(), "500 ms");
    // What it shows, typed back in.
    assert_eq!(typed("500 ms"), Some(spec.to_host(2.0)));
}

#[cfg(any(feature = "editor", feature = "native-editor"))]
#[test]
fn editor_edits_ask_for_one_main_thread_callback_to_refresh_the_names() {
    let host = Arc::new(Host::default());
    let shared = slot_plugin(&host);
    shared.set_param_from_editor(0, 0.5);
    shared.set_param_from_editor(0, 0.7);
    assert_eq!(host.callbacks.load(Ordering::Relaxed), 1);
    assert!(shared.host_info_stale.load(Ordering::Acquire));
    shared.refresh_host_info();
    assert!(!shared.host_info_stale.load(Ordering::Acquire));
    shared.set_param_from_editor(0, 0.9);
    assert_eq!(host.callbacks.load(Ordering::Relaxed), 2);
}

/// A sampler: its pads (keys 36 up) named after the samples the plugin data lists, and one
/// controller page per pad, holding the plugin's one parameter.
fn sampler(host: &Arc<Host>) -> Arc<Shared> {
    fn pads<'a>(state: &crate::ParamState<'a>) -> Vec<&'a str> {
        state
            .data()
            .get("pads")
            .and_then(|pads| pads.as_array())
            .map(|pads| pads.iter().filter_map(|pad| pad.as_str()).collect())
            .unwrap_or_default()
    }
    Shared::new(
        &crate::offline::tests::INFO,
        HostHandles {
            params: host.clone(),
            state: host.clone(),
            lifecycle: host.clone(),
            gui: None,
            audio_ports: None,
            note_ports: Some(host.clone()),
            #[cfg(any(feature = "editor", feature = "native-editor"))]
            fault: Arc::default(),
        },
        PluginConstants {
            note_names: Some(|state| {
                let names = pads(state)
                    .into_iter()
                    .zip(36..)
                    .map(|(pad, key)| crate::KeyName::new(key, pad));
                // A key past 127 is left out.
                Some(names.chain([crate::KeyName::new(200, "Lost")]).collect())
            }),
            remote_pages: Some(|state| {
                let pages = pads(state)
                    .into_iter()
                    .zip(1..)
                    .map(|(pad, id)| crate::RemotePage {
                        id,
                        section: "Pads".into(),
                        name: pad.into(),
                        params: vec![Some(0), None, Some(99)],
                    });
                Some(pages.collect())
            }),
            ..PluginConstants::inert()
        },
    )
}

fn pads(names: &[&str]) -> DataMap {
    DataMap::from_iter([("pads".to_string(), serde_json::json!(names))])
}

#[test]
fn note_names_follow_the_plugin_data_and_the_host_hears_when_they_change() {
    use nova_plugin_api::PluginNoteNameExtension;
    let host = Arc::new(Host::default());
    let shared = sampler(&host);
    let names = crate::shared::NoteNameExtension(shared.clone());
    assert!(names.current_names().is_empty());
    shared.set_data(pads(&["Kick", "Snare"]), true);
    let current = names.current_names();
    assert_eq!(
        current
            .iter()
            .map(|name| (name.key, name.channel, name.name.as_str()))
            .collect::<Vec<_>>(),
        [(36, -1, "Kick"), (37, -1, "Snare")]
    );
    assert_eq!(host.note_names_changed.load(Ordering::Relaxed), 1);
    shared.set_data(pads(&["Kick", "Snare"]), true);
    assert_eq!(
        host.note_names_changed.load(Ordering::Relaxed),
        1,
        "unchanged"
    );
}

#[test]
fn controller_pages_follow_the_plugin_data_and_the_host_hears_when_they_change() {
    use nova_plugin_api::{PluginRemoteControlsExtension, RemoteControlsPage};
    let host = Arc::new(Host::default());
    let shared = sampler(&host);
    let pages = crate::shared::RemoteControlsExtension(shared.clone());
    shared.set_data(pads(&["Kick"]), true);
    let current = pages.current_pages();
    assert_eq!(current.len(), 1);
    assert_eq!(
        (current[0].section.as_str(), current[0].name.as_str()),
        ("Pads", "Kick")
    );
    // The parameter's host ID, then empty slots: no parameter 99.
    let gain = shared.info.params[0].id;
    assert_eq!(
        current[0].params[..3],
        [
            gain,
            RemoteControlsPage::EMPTY_SLOT,
            RemoteControlsPage::EMPTY_SLOT
        ]
    );
    assert_eq!(host.pages_changed.load(Ordering::Relaxed), 1);
    shared.set_data(pads(&["Kick"]), true);
    assert_eq!(host.pages_changed.load(Ordering::Relaxed), 1, "unchanged");
}

#[test]
fn without_names_that_follow_state_the_lists_are_plugin_tomls_and_never_change() {
    let host = Arc::new(Host::default());
    let shared = slot_plugin(&host);
    shared.set_data(data("Delay"), true);
    assert!(shared.note_names.lock().is_empty());
    assert!(shared.remote_pages.lock().is_empty());
    assert_eq!(host.note_names_changed.load(Ordering::Relaxed), 0);
    assert_eq!(host.pages_changed.load(Ordering::Relaxed), 0);
}

/// A shared state for `params`, with a host that ignores everything.
fn shared_with(params: &'static [nova_params::ParamSpec]) -> Arc<Shared> {
    let host = Arc::new(Host::default());
    let info: &'static crate::PluginInfo = Box::leak(Box::new(crate::PluginInfo {
        params,
        ..crate::offline::tests::INFO
    }));
    Shared::bare(info, host.clone(), host.clone(), host)
}

#[test]
fn a_gain_reduction_meter_in_db_is_the_gain_adjustment() {
    use nova_params::{MeterKind, ParamKind, ParamSpec};

    static PARAMS: [ParamSpec; 3] = [
        ParamSpec {
            unit: "%",
            readonly: true,
            meter: Some(MeterKind::GainReduction),
            ..ParamSpec::new("percent", ParamKind::Float, 0.0, 100.0, 0.0)
        },
        ParamSpec {
            unit: "dB",
            readonly: true,
            meter: Some(MeterKind::ExpanderGainReduction),
            ..ParamSpec::new("gate", ParamKind::Float, 0.0, 60.0, 0.0)
        },
        ParamSpec {
            unit: "dB",
            readonly: true,
            meter: Some(MeterKind::GainReduction),
            ..ParamSpec::new("reduction", ParamKind::Float, -30.0, 0.0, 0.0)
        },
    ];
    let shared = shared_with(&PARAMS);
    let params = ParamsExtension(shared.clone());
    assert_eq!(
        params.meter(PARAMS[1].id),
        Some(MeterKind::ExpanderGainReduction)
    );
    assert_eq!(params.gain_adjustment_db(), Some(0.0));
    // The compressor's meter, not the gate's or the one in percent.
    shared.params.set_at(0, 50.0);
    shared.params.set_at(1, 12.0);
    shared.params.set_at(2, -6.5);
    assert_eq!(params.gain_adjustment_db(), Some(-6.5));

    // Without it, the gate's, which counts up from 0 dB.
    let shared = shared_with(&PARAMS[..2]);
    shared.params.set_at(1, 12.0);
    assert_eq!(ParamsExtension(shared).gain_adjustment_db(), Some(-12.0));

    let shared = shared_with(&PARAMS[..1]);
    assert_eq!(ParamsExtension(shared).gain_adjustment_db(), None);
}

#[test]
fn hosts_read_the_release_order_params_lock_keeps() {
    static ORDERED: crate::PluginInfo = crate::PluginInfo {
        param_order: &[7, 3],
        ..crate::offline::tests::INFO
    };
    let host = Arc::new(Host::default());
    let shared = Shared::new(
        &ORDERED,
        HostHandles {
            params: host.clone(),
            state: host.clone(),
            lifecycle: host,
            gui: None,
            audio_ports: None,
            note_ports: None,
            #[cfg(any(feature = "editor", feature = "native-editor"))]
            fault: Arc::default(),
        },
        PluginConstants::inert(),
    );
    assert_eq!(ParamsExtension(shared).release_order(), [7, 3]);
}
