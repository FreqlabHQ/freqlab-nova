//! Parameter names and text that follow the plugin's state (`Dsp::param_name`,
//! `Dsp::param_text`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use nova_plugin_api::{ParamRescanFlags, PluginParamsQuery};

use crate::data::DataMap;
use crate::shared::{HostHandles, ParamsExtension, PluginConstants, Shared};

/// Records the host's rescans and main-thread callback requests.
#[derive(Default)]
struct Host {
    rescans: Mutex<Vec<ParamRescanFlags>>,
    callbacks: AtomicUsize,
}

impl nova_plugin_api::HostParams for Host {
    fn request_flush(&self) {}
    fn rescan(&self, flags: ParamRescanFlags) {
        self.rescans.lock().unwrap().push(flags);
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
            #[cfg(any(feature = "editor", feature = "native-editor"))]
            fault: Arc::default(),
        },
        constants,
    );
    assert_eq!(ParamsExtension(shared).get_info(0).unwrap().name, "Drive");
    assert!(host.rescans.lock().unwrap().is_empty());
}

#[test]
fn a_values_text_follows_the_plugin_data() {
    let shared = slot_plugin(&Arc::new(Host::default()));
    let params = ParamsExtension(shared.clone());
    let spec = shared.info.params[0];
    let text = || params.value_to_text(spec.id, spec.to_host(2.0)).unwrap();
    assert_ne!(text(), "500 ms", "Nova's text with no effect");
    shared.set_data(data("Delay"), true);
    assert_eq!(text(), "500 ms");
}

#[cfg(any(feature = "editor", feature = "native-editor"))]
#[test]
fn editor_edits_ask_for_one_main_thread_callback_to_refresh_the_names() {
    let host = Arc::new(Host::default());
    let shared = slot_plugin(&host);
    shared.set_param_from_editor(0, 0.5);
    shared.set_param_from_editor(0, 0.7);
    assert_eq!(host.callbacks.load(Ordering::Relaxed), 1);
    assert!(shared.names_stale.load(Ordering::Acquire));
    shared.refresh_param_names();
    assert!(!shared.names_stale.load(Ordering::Acquire));
    shared.set_param_from_editor(0, 0.9);
    assert_eq!(host.callbacks.load(Ordering::Relaxed), 2);
}
