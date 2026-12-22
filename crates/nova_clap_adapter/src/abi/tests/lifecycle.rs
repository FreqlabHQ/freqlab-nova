//! Lifecycle callbacks that fail or are re-entered by the host.

use clap_sys::stream::clap_istream;

use super::*;

#[test]
fn a_failed_deactivate_leaves_the_plugin_able_to_activate_again() {
    let (registration, _) = plugin(Behaviour {
        fails_deactivate: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    assert!(activate(&instance));
    // The failure consumed the active processor and returned no inactive one.
    // SAFETY: the instance's own plugin.
    unsafe { plugin_deactivate(handle(&instance)) };
    assert!(!instance.is_processor_active());
    assert!(activate(&instance), "a fresh inactive processor was made");
    assert!(instance.is_processor_active());
}

/// A host may answer the values rescan that ends `state.load` from inside the call, with
/// a lifecycle call of its own. The load has finished by then, so the call goes through.
#[test]
fn the_host_may_make_a_lifecycle_call_from_the_rescan_after_a_state_load() {
    unsafe extern "C" fn read(
        _stream: *const clap_istream,
        _buffer: *mut std::ffi::c_void,
        _size: u64,
    ) -> i64 {
        0
    }
    let stream = clap_istream {
        ctx: ptr::null_mut(),
        read: Some(read),
    };
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, log) = plugin(Behaviour {
        with_state: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, &host);
    recorder
        .activates_on_params_rescan
        .store(handle(&instance).cast_mut(), Ordering::Relaxed);
    let load = extension::<clap_plugin_state>(&instance, CLAP_EXT_STATE)
        .and_then(|state| state.load)
        .expect("state");

    // SAFETY: the instance's own plugin and a complete (empty) stream.
    assert!(unsafe { load(handle(&instance), &stream) });
    assert_eq!(log.calls(), ["restore state []"]);
    assert_eq!(RecordingHost::count(&recorder.params_rescan), 1);
    assert_eq!(*recorder.activated_from_rescan.lock(), [true]);
    assert!(instance.is_processor_active());
}

#[test]
fn the_host_may_make_a_lifecycle_call_from_the_rescan_a_preset_load_sends() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, log) = plugin(Behaviour {
        with_preset_load: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, &host);
    recorder
        .activates_on_params_rescan
        .store(handle(&instance).cast_mut(), Ordering::Relaxed);
    let from_location = extension::<clap_plugin_preset_load>(&instance, CLAP_EXT_PRESET_LOAD)
        .and_then(|extension| extension.from_location)
        .expect("preset load");

    // SAFETY: the instance's own plugin and a NUL-terminated key.
    assert!(unsafe {
        from_location(
            handle(&instance),
            CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
            ptr::null(),
            c"init".as_ptr(),
        )
    });
    assert_eq!(log.calls(), ["load preset None \"init\""]);
    assert_eq!(RecordingHost::count(&recorder.params_rescan), 1);
    assert_eq!(*recorder.activated_from_rescan.lock(), [true]);
    assert!(instance.is_processor_active());
}

/// The editor's callbacks belong to the thread that made the first one, until
/// `gui.destroy` releases it: a call from another thread in between is refused before it
/// reaches the plugin.
#[test]
fn gui_callbacks_are_held_to_the_thread_that_opened_the_editor() {
    let (registration, _) = plugin(Behaviour {
        with_gui: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let gui = extension::<clap_plugin_gui>(&instance, CLAP_EXT_GUI).expect("a GUI");
    let (show, destroy_gui) = (gui.show.unwrap(), gui.destroy.unwrap());
    // The plugin's address, to carry into the other thread.
    let plugin = handle(&instance).expose_provenance();
    let show_elsewhere = || {
        std::thread::scope(|scope| {
            scope
                // SAFETY: the instance's own plugin, alive for the scope.
                .spawn(|| unsafe { show(ptr::with_exposed_provenance(plugin)) })
                .join()
                .unwrap()
        })
    };

    // SAFETY: the instance's own plugin.
    assert!(unsafe { show(handle(&instance)) });
    assert!(!show_elsewhere(), "another thread while the editor is open");

    // SAFETY: the instance's own plugin.
    unsafe { destroy_gui(handle(&instance)) };
    assert!(show_elsewhere(), "the editor was closed: a new owner");
}

/// A host that restarts a plugin from inside `request_restart` calls `deactivate` while
/// the adapter is still inside the core's `activate`, on the same thread. Waiting for
/// that call to end would never return: the deactivation runs once it has.
#[test]
fn a_deactivate_from_inside_an_activation_runs_when_the_activation_returns() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, _) = plugin(Behaviour {
        requests_lifecycle_at_activate: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, &host);
    recorder
        .deactivates_on_restart_request
        .store(handle(&instance).cast_mut(), Ordering::Relaxed);

    assert!(activate(&instance), "the activation itself went through");
    assert_eq!(RecordingHost::count(&recorder.request_restart), 1);
    assert!(
        !instance.is_processor_active(),
        "and the host's deactivate was not lost"
    );

    recorder
        .deactivates_on_restart_request
        .store(ptr::null_mut(), Ordering::Relaxed);
    assert!(activate(&instance));
    assert!(instance.is_processor_active());
}

/// A destroy from inside a call into the plugin can't free the instance that call is
/// still using, and can't wait for it either.
#[test]
fn a_destroy_from_inside_an_activation_is_refused() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, log) = plugin(Behaviour {
        requests_lifecycle_at_activate: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, &host);
    recorder
        .destroys_on_restart_request
        .store(handle(&instance).cast_mut(), Ordering::Relaxed);

    assert!(activate(&instance));
    assert_eq!(log.destroyed.load(Ordering::Relaxed), 0);
    assert!(instance.is_processor_active());

    recorder
        .destroys_on_restart_request
        .store(ptr::null_mut(), Ordering::Relaxed);
    destroy(instance);
    assert_eq!(log.destroyed.load(Ordering::Relaxed), 1);
}

#[test]
fn a_preset_load_is_refused_from_inside_a_realtime_callback() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, log) = plugin(Behaviour {
        with_preset_load: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, &host);
    let from_location = extension::<clap_plugin_preset_load>(&instance, CLAP_EXT_PRESET_LOAD)
        .and_then(|extension| extension.from_location)
        .expect("preset load");
    let load = || {
        // SAFETY: the instance's own plugin and a NUL-terminated key.
        unsafe {
            from_location(
                handle(&instance),
                CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
                ptr::null(),
                c"factory-1".as_ptr(),
            )
        }
    };
    {
        let _in_process = CallbackGuard::enter(&instance.rt_process_depth);
        assert!(!load());
    }
    assert!(log.calls().is_empty(), "the plugin was not asked");
    assert!(load());
    assert_eq!(log.calls().len(), 1);
}
