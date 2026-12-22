//! What the host asks while the rack's main side is busy or out of reach: done at the
//! next main-thread callback, never lost.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use nova::plugin_api::{
    DetectedHost, GuiSize, HostAudioPorts, HostContext, HostFamily, HostGui, HostLifecycle,
    HostNotePorts, HostParams, HostRunLoop, HostState, LoadedFormat, NotePortsRescanFlags,
    PluginError, PluginInstanceContext, PluginResult, SystemContext,
};

use super::Shared;

/// A host that counts the main-thread callbacks it is asked for.
#[derive(Default)]
struct Host {
    callbacks: AtomicU32,
}

impl HostParams for Host {
    fn request_flush(&self) {}
}

impl HostState for Host {
    fn mark_dirty(&self) {}
}

impl HostAudioPorts for Host {}

impl HostNotePorts for Host {
    fn rescan(&self, _flags: NotePortsRescanFlags) {}
}

impl HostLifecycle for Host {
    fn request_restart(&self) {}

    fn request_process(&self) {}

    fn request_callback(&self) {
        self.callbacks.fetch_add(1, Ordering::AcqRel);
    }
}

impl HostGui for Host {
    fn request_resize(&self, _size: GuiSize) -> PluginResult<()> {
        Err(PluginError::Message("no window".into()))
    }
}

impl HostRunLoop for Host {}

/// A rack whose main thread is the calling one, and its host.
fn rack() -> (Shared, Arc<Host>) {
    let host = Arc::new(Host::default());
    let (host_context, _) = HostContext::new(
        DetectedHost {
            family: HostFamily::Unknown,
            display_name: "Rack unit tests".into(),
            process_name: "rack-unit-tests".into(),
            process_path: String::new(),
            version: None,
        },
        LoadedFormat::Clap,
        SystemContext::detect(),
    );
    let context = PluginInstanceContext {
        host_params: host.clone(),
        host_state: host.clone(),
        host_audio_ports: host.clone(),
        host_note_ports: host.clone(),
        host_lifecycle: host.clone(),
        host_gui: host.clone(),
        host_run_loop: host.clone(),
        host_context,
        format: LoadedFormat::Clap,
        processor_fault: Arc::default(),
    };
    (Shared::new(&context), host)
}

fn activate(shared: &Shared) {
    shared
        .with_main(|main, shared| drop(main.activate(shared, 48_000.0, 1, 256)))
        .expect("on the main thread");
    shared.active.store(true, Ordering::Release);
}

fn has_graph(shared: &Shared) -> bool {
    shared.with_main(|main, _| main.graph.is_some()).unwrap()
}

fn editor_is_open(shared: &Shared) -> bool {
    shared.with_main(|main, _| main.editor.is_some()).unwrap()
}

/// The host's `deactivate`, as `RackInstance` makes it.
fn deactivate(shared: &Shared) {
    shared.active.store(false, Ordering::Release);
    shared.deactivated();
}

#[test]
fn a_deactivation_from_inside_a_rack_call_happens_at_the_next_callback() {
    let (shared, host) = rack();
    activate(&shared);
    assert!(has_graph(&shared));

    // The host calls back into the rack from inside a call the rack made.
    shared.with_main(|_, shared| deactivate(shared)).unwrap();
    assert!(has_graph(&shared), "the main side was busy");
    assert_eq!(host.callbacks.load(Ordering::Acquire), 1);

    shared.on_main_thread();
    assert!(!has_graph(&shared));
}

#[test]
fn a_deactivation_that_finds_the_main_side_free_happens_at_once() {
    let (shared, host) = rack();
    activate(&shared);
    deactivate(&shared);
    assert!(!has_graph(&shared));
    assert_eq!(host.callbacks.load(Ordering::Acquire), 0);
}

#[test]
fn an_activation_cancels_a_deactivation_still_waiting() {
    let (shared, _) = rack();
    activate(&shared);
    shared.with_main(|_, shared| deactivate(shared)).unwrap();
    activate(&shared);
    shared.on_main_thread();
    assert!(has_graph(&shared));
}

#[test]
fn an_editor_closed_from_inside_a_rack_call_closes_at_the_next_callback() {
    let (shared, host) = rack();
    shared
        .with_main(|main, shared| main.open_editor(shared))
        .unwrap();
    assert!(editor_is_open(&shared));

    shared.with_main(|_, shared| shared.close_editor()).unwrap();
    assert!(editor_is_open(&shared), "the main side was busy");
    assert_eq!(host.callbacks.load(Ordering::Acquire), 1);

    shared.on_main_thread();
    assert!(!editor_is_open(&shared));
}
