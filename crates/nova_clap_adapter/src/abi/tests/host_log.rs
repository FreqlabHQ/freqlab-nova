//! The plugin's warnings and faults in the host's log.

use std::sync::atomic::Ordering;

use clap_sys::ext::log::{CLAP_LOG_PLUGIN_MISBEHAVING, CLAP_LOG_WARNING};

use super::{activate, handle};
use crate::abi::test_support::{
    Behaviour, MAIN_THREAD_WARNING, PLUGIN_ID, RecordingHost, create_initialized, plugin,
};
use crate::abi::{plugin_on_main_thread, plugin_stop_processing};

#[test]
fn a_warning_the_plugin_logs_in_a_host_call_reaches_the_hosts_log() {
    let host = RecordingHost::default();
    let clap_host = host.clap_host();
    let (registration, log) = plugin(Behaviour {
        warns_on_main_thread: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, &clap_host);
    // SAFETY: the instance's own plugin.
    unsafe { plugin_on_main_thread(handle(&instance)) };
    assert_eq!(log.on_main_thread.load(Ordering::Relaxed), 1);
    assert_eq!(
        *host.log.lock(),
        [(CLAP_LOG_WARNING, MAIN_THREAD_WARNING.to_owned())]
    );

    // Outside the host's call, nothing is forwarded.
    nova_log::forward(
        &log::Record::builder()
            .level(log::Level::Warn)
            .args(format_args!("not in a host call"))
            .build(),
    );
    assert_eq!(host.log.lock().len(), 1);
}

#[test]
fn a_processor_panic_is_reported_to_the_hosts_log_once() {
    let host = RecordingHost::default();
    let clap_host = host.clap_host();
    let (registration, _log) = plugin(Behaviour {
        panics_in_stop_processing: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, &clap_host);
    let plugin = handle(&instance);
    assert!(activate(&instance));
    let callbacks = RecordingHost::count(&host.request_callback);

    // SAFETY: the instance's own plugin.
    unsafe { plugin_stop_processing(plugin) };
    assert_eq!(
        RecordingHost::count(&host.request_callback),
        callbacks + 1,
        "the panic asks for the main thread"
    );
    assert!(host.log.lock().is_empty(), "not from the audio thread");
    // SAFETY: as above.
    unsafe { plugin_on_main_thread(plugin) };
    // SAFETY: as above.
    unsafe { plugin_on_main_thread(plugin) };

    let logged = host.log.lock().clone();
    assert_eq!(logged.len(), 1, "{logged:?}");
    let (severity, message) = &logged[0];
    assert_eq!(*severity, CLAP_LOG_PLUGIN_MISBEHAVING);
    assert!(message.starts_with(PLUGIN_ID), "{message}");
    assert!(message.contains("panicked"), "{message}");
    assert!(
        message.contains("stop_processing panicked on request"),
        "debug builds give the panic's text: {message}"
    );
}
