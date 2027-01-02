//! The main-thread side's requests to the host that go through the shared state, and the
//! progress a state load shows.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use nova_plugin_api::{HostAudioPorts, HostLifecycle, HostParams, HostState, ProgressKind};
use parking_lot::Mutex;

use super::{HostHandles, PluginConstants, Shared};
use crate::{BusConfig, BusDecl, BusDirection, ChannelLayout};

static BUSES: &[BusDecl] = &[
    BusDecl {
        key: "sidechain",
        name: "Side-chain",
        direction: BusDirection::Input,
        channels: 2,
        layout: &ChannelLayout::STEREO,
        default_active: false,
    },
    BusDecl {
        key: "aux_out",
        name: "Aux Out",
        direction: BusDirection::Output,
        channels: 2,
        layout: &ChannelLayout::STEREO,
        default_active: true,
    },
];

static INFO: crate::PluginInfo = crate::PluginInfo {
    buses: BUSES,
    ..crate::offline::tests::INFO
};

static INSTRUMENT: crate::PluginInfo = crate::PluginInfo {
    buses: BUSES,
    ..crate::offline::tests::INSTRUMENT_INFO
};

static MAIN_ONLY: crate::PluginInfo = crate::PluginInfo {
    buses: BUSES,
    bus_configs: &[BusConfig {
        name: "Main only",
        inputs: 0,
        outputs: 0,
    }],
    ..crate::offline::tests::INFO
};

/// A host that takes every bus request, and records them and the progress it is shown.
#[derive(Default)]
struct BusHost(
    Mutex<Vec<(bool, u32, bool)>>,
    Mutex<Vec<(ProgressKind, Option<f64>)>>,
);

impl HostParams for BusHost {
    fn request_flush(&self) {}
}
impl HostState for BusHost {
    fn mark_dirty(&self) {}
    fn progress(&self, kind: ProgressKind, fraction: Option<f64>) {
        self.1.lock().push((kind, fraction));
    }
}
impl HostLifecycle for BusHost {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {}
}
impl HostAudioPorts for BusHost {
    fn request_bus_active(&self, is_input: bool, index: u32, active: bool) -> bool {
        self.0.lock().push((is_input, index, active));
        true
    }
}

fn plugin(info: &'static crate::PluginInfo, host: &Arc<BusHost>) -> Arc<Shared> {
    let handles = HostHandles {
        params: host.clone(),
        state: host.clone(),
        lifecycle: host.clone(),
        gui: None,
        audio_ports: Some(host.clone()),
        note_ports: None,
        #[cfg(any(feature = "editor", feature = "native-editor"))]
        fault: Arc::default(),
    };
    Shared::new(info, handles, PluginConstants::inert())
}

#[test]
fn an_aux_bus_request_reaches_the_host_as_its_port() {
    let host = Arc::new(BusHost::default());
    let shared = plugin(&INFO, &host);
    shared.with_main_context(|context| {
        assert!(context.request_aux_bus_active(true, 0, true));
        assert!(context.request_aux_bus_active(false, 0, false));
        assert!(
            !context.request_aux_bus_active(true, 1, true),
            "no such bus"
        );
    });
    // The main ports come first.
    assert_eq!(*host.0.lock(), [(true, 1, true), (false, 1, false)]);

    // An instrument has no main input: its side-chain is input port 0.
    let host = Arc::new(BusHost::default());
    let shared = plugin(&INSTRUMENT, &host);
    shared.with_main_context(|context| context.request_aux_bus_active(true, 0, true));
    assert_eq!(*host.0.lock(), [(true, 0, true)]);
}

#[test]
fn a_bus_the_selected_set_leaves_out_has_no_port_to_ask_for() {
    let host = Arc::new(BusHost::default());
    let shared = plugin(&MAIN_ONLY, &host);
    assert_eq!(shared.ports.bus_config.load(Ordering::Acquire), 0);
    shared.with_main_context(|context| {
        assert!(!context.request_aux_bus_active(true, 0, true));
    });
    assert!(host.0.lock().is_empty());
}

#[test]
fn without_the_hosts_audio_ports_nothing_is_asked() {
    let host = Arc::new(BusHost::default());
    let shared = Shared::bare(&INFO, host.clone(), host.clone(), host.clone());
    shared.with_main_context(|context| {
        assert!(!context.request_aux_bus_active(true, 0, true));
    });
    assert!(host.0.lock().is_empty());
}

#[test]
fn a_state_load_shows_progress_until_its_data_is_prepared() {
    let host = Arc::new(BusHost::default());
    let shared = plugin(&INFO, &host);
    let mut data = crate::DataMap::new();
    data.insert("take".into(), serde_json::json!([1, 2, 3]));
    shared.set_data(data, false);
    let saved = shared.save_state_bytes().unwrap();
    let load = || {
        shared
            .restore_state_bytes(&saved, super::Restore::Session)
            .unwrap();
    };
    load();
    assert!(host.1.lock().is_empty(), "inactive: prepared at activation");

    shared
        .active
        .sample_rate
        .store(48_000.0_f64.to_bits(), Ordering::Release);
    load();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while host.1.lock().last() != Some(&(ProgressKind::StateLoad, None)) {
        assert!(std::time::Instant::now() < deadline, "{:?}", host.1.lock());
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        host.1.lock().first(),
        Some(&(ProgressKind::StateLoad, Some(0.0)))
    );

    // A load without plugin data has nothing to wait for.
    host.1.lock().clear();
    shared.set_data(crate::DataMap::new(), false);
    let empty = shared.save_state_bytes().unwrap();
    shared
        .restore_state_bytes(&empty, super::Restore::Session)
        .unwrap();
    assert!(
        !host
            .1
            .lock()
            .contains(&(ProgressKind::StateLoad, Some(0.0)))
    );
}

#[test]
fn the_main_thread_side_reports_a_tasks_progress() {
    let host = Arc::new(BusHost::default());
    let shared = plugin(&INFO, &host);
    shared.with_main_context(|context| {
        context.report_progress(Some(0.25));
        context.report_progress(Some(7.0));
        context.report_progress(None);
    });
    assert_eq!(
        *host.1.lock(),
        [
            (ProgressKind::Task, Some(0.25)),
            (ProgressKind::Task, Some(1.0)),
            (ProgressKind::Task, None),
        ]
    );
}
