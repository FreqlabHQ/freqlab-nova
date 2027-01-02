//! Nova's own parameter menu and the editor's bus-set requests.

use std::sync::atomic::AtomicU32;

use super::*;
use crate::param_menu::{ParamMenuAction, ParamMenuItem};
use crate::{BusConfig, ContextMenuItem, ContextMenuTarget, MainContext, MainThread};

static BUS_CONFIGS: &[BusConfig] = &[
    BusConfig {
        name: "Stereo",
        inputs: 0,
        outputs: 0,
    },
    BusConfig {
        name: "With side-chain",
        inputs: 1,
        outputs: 0,
    },
];

static INFO: crate::PluginInfo = crate::PluginInfo {
    midi_learn: true,
    bus_configs: BUS_CONFIGS,
    ..crate::offline::tests::INFO
};

/// A host that counts its main-thread callback requests.
#[derive(Default)]
struct Callbacks(AtomicU32);
impl nova_plugin_api::HostLifecycle for Callbacks {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// A plugin that adds one item and a submenu, and counts what was picked.
struct Items(Arc<AtomicU32>);
impl MainThread for Items {
    fn context_menu(&mut self, _target: ContextMenuTarget, items: &mut Vec<ContextMenuItem>) {
        items.extend([
            ContextMenuItem::Entry {
                label: "Copy Curve".into(),
                action_id: 7,
                enabled: true,
                checked: false,
            },
            ContextMenuItem::BeginSubmenu {
                label: "Range".into(),
            },
            ContextMenuItem::Entry {
                label: "Wide".into(),
                action_id: 8,
                enabled: true,
                checked: true,
            },
            ContextMenuItem::EndSubmenu,
        ]);
    }

    fn context_menu_action(
        &mut self,
        _target: ContextMenuTarget,
        action_id: u32,
        _context: &mut MainContext<'_>,
    ) {
        self.0.store(action_id, Ordering::Relaxed);
    }
}

fn session_over(shared: &Arc<crate::shared::Shared>) -> (EditorSession, Rc<SignalBridge>) {
    let signals = Rc::new(
        SignalBridge::new(
            shared.sources.clone(),
            crate::editor::signal_specs(INFO.signals, &shared.sources),
        )
        .unwrap(),
    );
    (EditorSession::new(shared.clone(), signals.clone()), signals)
}

fn entry(label: &str, action: ParamMenuAction, enabled: bool, checked: bool) -> ParamMenuItem {
    ParamMenuItem::Entry {
        label: label.into(),
        action,
        enabled,
        checked,
    }
}

#[test]
fn the_own_menu_has_the_same_items_in_the_same_order_as_a_hosts() {
    let shared =
        crate::shared::Shared::bare(&INFO, Arc::new(NoHost), Arc::new(NoHost), Arc::new(NoHost));
    let picked = Arc::new(AtomicU32::new(0));
    *shared.main_thread.plugin.lock() = Some(Box::new(Items(picked.clone())));

    let menu = crate::param_menu::items(&shared, 0);
    let learn = match &menu[3] {
        ParamMenuItem::Entry {
            action: ParamMenuAction::Perform(id),
            ..
        } => *id,
        other => panic!("MIDI learn comes after the separator, not {other:?}"),
    };
    assert_eq!(
        menu,
        [
            entry("Enter Value…", ParamMenuAction::EnterValue, true, false),
            entry("Reset to Default", ParamMenuAction::Reset, false, false),
            ParamMenuItem::Separator,
            entry("MIDI Learn", ParamMenuAction::Perform(learn), true, false),
            ParamMenuItem::Separator,
            entry("Copy Curve", ParamMenuAction::Perform(7), true, false),
            ParamMenuItem::Submenu {
                label: "Range".into(),
                items: vec![entry("Wide", ParamMenuAction::Perform(8), true, true)],
            },
        ]
    );

    // Away from its default, the parameter can be reset.
    let spec = shared.info.params[0];
    shared.params.set_at(0, spec.max);
    assert!(matches!(
        &crate::param_menu::items(&shared, 0)[1],
        ParamMenuItem::Entry { enabled: true, .. }
    ));

    // Picking the plugin's item reaches it; picking MIDI learn starts learning.
    assert!(crate::param_menu::perform(&shared, 0, 7));
    assert_eq!(picked.load(Ordering::Relaxed), 7);
    assert!(crate::param_menu::perform(&shared, 0, learn));
    assert_eq!(shared.midi.map.learning(), Some(0));
    assert!(matches!(
        &crate::param_menu::items(&shared, 0)[3],
        ParamMenuItem::Entry { label, checked: true, .. } if label == "Cancel MIDI Learn"
    ));
}

#[test]
fn a_read_only_parameter_has_no_value_items() {
    static PARAMS: &[nova_params::ParamSpec] = &[nova_params::ParamSpec {
        readonly: true,
        ..nova_params::ParamSpec::new("meter", nova_params::ParamKind::Float, 0.0, 1.0, 0.0)
    }];
    static METER: crate::PluginInfo = crate::PluginInfo {
        params: PARAMS,
        ..INFO
    };
    let shared =
        crate::shared::Shared::bare(&METER, Arc::new(NoHost), Arc::new(NoHost), Arc::new(NoHost));
    assert!(crate::param_menu::items(&shared, 0).is_empty());
}

#[test]
fn the_editor_asks_for_a_bus_set_and_hears_when_it_changes() {
    let callbacks = Arc::new(Callbacks::default());
    let shared =
        crate::shared::Shared::bare(&INFO, Arc::new(NoHost), Arc::new(NoHost), callbacks.clone());
    let (session, signals) = session_over(&shared);
    let (host_context, _writer) = nova_plugin_api::HostContext::detect_current(None);
    assert_eq!(
        session.hello(&host_context)["busConfig"],
        json!({ "index": 0, "names": ["Stereo", "With side-chain"] })
    );

    assert!(!session.request_bus_config(2), "out of range");
    assert_eq!(callbacks.0.load(Ordering::Relaxed), 0);
    assert!(session.request_bus_config(1));
    assert_eq!(
        shared.ports.bus_config_request.load(Ordering::Acquire),
        2,
        "as MainContext::request_bus_config leaves it"
    );
    assert_eq!(
        callbacks.0.load(Ordering::Relaxed),
        1,
        "applied in a main-thread callback"
    );

    assert_eq!(session.bus_config_to_push(), None);
    // The entry applies it while inactive, with a port rescan.
    shared.ports.bus_config.store(1, Ordering::Release);
    assert_eq!(
        session.bus_config_to_push(),
        Some(json!({ "index": 1, "names": ["Stereo", "With side-chain"] }))
    );
    assert_eq!(session.bus_config_to_push(), None, "pushed once");
    signals.shutdown();
}
