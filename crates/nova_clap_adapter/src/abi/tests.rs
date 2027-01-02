//! The adapter driven through its `clap_plugin` and extension vtables, as a host drives it.

use std::ptr;
use std::sync::atomic::Ordering;

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::ext::gui::{CLAP_EXT_GUI, clap_plugin_gui};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_plugin_latency};
use clap_sys::ext::note_ports::{CLAP_EXT_NOTE_PORTS, clap_note_port_info, clap_plugin_note_ports};
use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_param_info, clap_plugin_params};
use clap_sys::ext::preset_load::{CLAP_EXT_PRESET_LOAD, clap_plugin_preset_load};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_plugin_state};
use clap_sys::factory::preset_discovery::{
    CLAP_PRESET_DISCOVERY_LOCATION_FILE, CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
};
use clap_sys::plugin::clap_plugin;
use clap_sys::process::{
    CLAP_PROCESS_CONTINUE, CLAP_PROCESS_ERROR, CLAP_PROCESS_SLEEP, clap_process,
    clap_process_status,
};
use clap_sys::stream::clap_ostream;
use nova_format_runtime::testing::{FaultEntry, MARK};

use super::test_support::{
    Behaviour, Hosted, NOTE_OUTPUT_ID, PLUGIN_ID, RecordingHost, TwoParams, create,
    create_initialized, create_named, destroy, extension, plugin,
};
use super::{
    CallbackGuard, CallbackTracker, PluginInstanceState, PluginRuntime, plugin_activate,
    plugin_deactivate, plugin_get_extension, plugin_init, plugin_on_main_thread, plugin_process,
    plugin_reset, plugin_start_processing, plugin_stop_processing,
};
#[cfg(target_os = "macos")]
use crate::clap_wrapper_h::{AU_HOST_IDENTIFIER_EXTENSION, AuHostIdentifier};
use crate::clap_wrapper_h::{CLAP_PLUGIN_AS_VST3, ClapPluginAsVst3};
use crate::entry::EntryRegistration;
use crate::nova_h::{AUTOMATION_READ, AUTOMATION_WRITE, PLUGIN_AUTOMATION_STATE};

mod curves;
mod host_log;
mod indications;
mod lifecycle;
mod metering;
mod note_names;
mod process;
mod state_context;
mod surround;
mod wrapper_extensions;

/// The plugin's own `clap_plugin`, as the host holds it.
fn handle(instance: &Hosted) -> *const clap_plugin {
    instance.plugin()
}

fn activate(instance: &Hosted) -> bool {
    // SAFETY: the instance's own `clap_plugin`.
    unsafe { plugin_activate(handle(instance), 48_000.0, 1, 512) }
}

#[cfg(target_os = "macos")]
#[test]
fn au_identifier_extension_copies_host_owned_strings_per_instance() {
    use nova_host_context::{
        HostContext, HostFamily, LoadedFormat, SystemContext, detect_host_from_path,
    };
    use std::ffi::{c_char, c_void};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            allocator: *const c_void,
            text: *const c_char,
            encoding: u32,
        ) -> *const c_void;
        fn CFRelease(object: *const c_void);
    }

    let (registration, _) = plugin(Behaviour::default());
    let au_instance = || {
        let (context, writer) = HostContext::new(
            detect_host_from_path("/unknown-host"),
            LoadedFormat::Auv2,
            SystemContext::detect(),
        );
        Hosted::new(
            PluginInstanceState::new(registration, 0, ptr::null(), None, context, writer, false)
                .expect("test plugin instance"),
        )
    };
    let instance = au_instance();
    let other = au_instance();
    let plugin = handle(&instance);
    let identifier = extension::<AuHostIdentifier>(&instance, AU_HOST_IDENTIFIER_EXTENSION)
        .expect("offered before init");
    // SAFETY: a NUL-terminated UTF-8 literal and the default allocator.
    let name = unsafe {
        CFStringCreateWithCString(ptr::null(), c"com.apple.garageband".as_ptr(), 0x0800_0100)
    };
    assert!(!name.is_null());
    // SAFETY: the instance's own plugin and a live CFString.
    assert!(unsafe { (identifier.set)(plugin, name) });
    // SAFETY: `name` was created above and is released once; the adapter copied it.
    unsafe { CFRelease(name) };
    assert_eq!(
        instance.host_context.host().family,
        HostFamily::AppleGarageBand
    );
    assert_eq!(other.host_context.host().family, HostFamily::Unknown);
    // SAFETY: the instance's own plugin; a null string clears the identifier.
    assert!(unsafe { (identifier.set)(plugin, ptr::null()) });
    assert_eq!(instance.host_context.host().family, HostFamily::Unknown);
}

#[test]
fn the_host_automation_state_reaches_the_plugin() {
    let (registration, log) = plugin(Behaviour::default());
    let instance = create_initialized(registration, ptr::null());
    let plugin = handle(&instance);
    let set =
        extension::<crate::nova_h::NovaPluginAutomationState>(&instance, PLUGIN_AUTOMATION_STATE)
            .and_then(|extension| extension.set)
            .expect("set callback");
    // SAFETY: the instance's own plugin, for all four calls.
    unsafe {
        set(plugin, AUTOMATION_READ);
        set(plugin, AUTOMATION_READ | AUTOMATION_WRITE);
        // Unknown bits are ignored; 0 is off.
        set(plugin, 0xf0 | AUTOMATION_WRITE);
        set(plugin, 0);
    }
    assert_eq!(
        log.calls(),
        [
            "automation state read=true write=false",
            "automation state read=true write=true",
            "automation state read=false write=true",
            "automation state read=false write=false",
        ]
    );
}

#[test]
fn latency_is_offered_and_answers_zero_without_a_latency_extension() {
    // `plugin.init` refuses such a plugin in debug builds, so the runtime is frozen by
    // hand, as a release build's init would leave it.
    let (registration, _) = plugin(Behaviour {
        without_latency: true,
        ..Behaviour::default()
    });
    let instance = create(registration, ptr::null());
    let mut core = registration
        .entry()
        .plugin_factory()
        .and_then(|factory| {
            factory.create_plugin(
                PLUGIN_ID,
                super::plugin_callbacks::instance_context(
                    &instance,
                    nova_plugin_api::LoadedFormat::Clap,
                ),
            )
        })
        .expect("test plugin core");
    let (runtime, _inactive) = PluginRuntime::freeze(core.as_mut()).expect("frozen runtime");
    assert!(runtime.latency.is_none());
    assert!(instance.runtime.set(runtime).is_ok());

    let latency =
        extension::<clap_plugin_latency>(&instance, CLAP_EXT_LATENCY).expect("always offered");
    // SAFETY: the instance's own plugin.
    assert_eq!(unsafe { (latency.get.unwrap())(handle(&instance)) }, 0);
}

#[test]
fn compat_extension_ids_resolve_to_the_stable_vtable() {
    use clap_sys::ext::param_indication::{
        CLAP_EXT_PARAM_INDICATION, CLAP_EXT_PARAM_INDICATION_COMPAT,
    };
    let (registration, _) = plugin(Behaviour::default());
    let instance = create_initialized(registration, ptr::null());
    let plugin = handle(&instance);
    // SAFETY: the instance's own plugin and NUL-terminated IDs.
    let (stable, compat) = unsafe {
        (
            plugin_get_extension(plugin, CLAP_EXT_PARAM_INDICATION.as_ptr()),
            plugin_get_extension(plugin, CLAP_EXT_PARAM_INDICATION_COMPAT.as_ptr()),
        )
    };
    assert!(!stable.is_null());
    assert_eq!(stable, compat);
}

#[test]
fn extensions_the_plugin_does_not_provide_are_null() {
    let (registration, _) = plugin(Behaviour::default());
    let instance = create_initialized(registration, ptr::null());
    assert!(extension::<clap_plugin_gui>(&instance, CLAP_EXT_GUI).is_none());
    assert!(extension::<clap_plugin_state>(&instance, CLAP_EXT_STATE).is_none());
    assert!(extension::<u8>(&instance, c"com.example.unknown/1").is_none());
    assert!(extension::<clap_plugin_params>(&instance, CLAP_EXT_PARAMS).is_some());
}

#[test]
fn extensions_are_withheld_until_init() {
    let (registration, _) = plugin(Behaviour::default());
    let instance = create(registration, ptr::null());
    assert!(extension::<clap_plugin_params>(&instance, CLAP_EXT_PARAMS).is_none());
    assert!(extension::<clap_plugin_latency>(&instance, CLAP_EXT_LATENCY).is_none());
    // The AU wrapper reports its host identifier at exactly this moment.
    #[cfg(target_os = "macos")]
    assert!(extension::<AuHostIdentifier>(&instance, AU_HOST_IDENTIFIER_EXTENSION,).is_some());
    // SAFETY: the instance's own plugin.
    assert!(unsafe { plugin_init(handle(&instance)) });
    assert!(extension::<clap_plugin_params>(&instance, CLAP_EXT_PARAMS).is_some());
}

#[test]
fn a_latency_change_at_activation_is_announced_to_the_host() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, _) = plugin(Behaviour {
        latency_changed_at_activate: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, &host);
    // Nothing is asked of the host until the plugin needs it.
    assert_eq!(RecordingHost::count(&recorder.get_extension), 0);

    assert!(activate(&instance));
    assert_eq!(RecordingHost::count(&recorder.get_extension), 1);
    assert_eq!(RecordingHost::count(&recorder.latency_changed), 1);
}

#[test]
fn activate_forwards_host_lifecycle_requests() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, _) = plugin(Behaviour {
        requests_lifecycle_at_activate: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, &host);

    assert!(activate(&instance));
    assert_eq!(RecordingHost::count(&recorder.request_restart), 1);
    assert_eq!(RecordingHost::count(&recorder.request_process), 1);
    assert_eq!(RecordingHost::count(&recorder.request_callback), 1);
}

#[test]
fn on_main_thread_and_destroy_reach_the_core() {
    let (registration, log) = plugin(Behaviour::default());
    let instance = create_initialized(registration, ptr::null());
    // SAFETY: the instance's own plugin.
    unsafe { plugin_on_main_thread(handle(&instance)) };
    assert_eq!(log.on_main_thread.load(Ordering::Relaxed), 1);

    destroy(instance);
    assert_eq!(log.destroyed.load(Ordering::Relaxed), 1);
}

/// The whole life of an instance through the one pointer a host holds. It asks the system
/// nothing (a fixed host context), so that Miri can run it and check the pointer the
/// instance is freed through:
/// `cargo +nightly miri test -p nova_clap_adapter the_host_frees_an_instance`.
#[test]
fn the_host_frees_an_instance_through_the_pointer_it_was_given() {
    use nova_host_context::{HostContext, LoadedFormat, SystemContext, detect_host_from_path};

    let (registration, log) = plugin(Behaviour::default());
    let (context, writer) = HostContext::new(
        detect_host_from_path("/unknown-host"),
        LoadedFormat::Clap,
        SystemContext {
            os: "test",
            arch: "test",
            os_version: None,
        },
    );
    let plugin =
        PluginInstanceState::new(registration, 0, ptr::null(), None, context, writer, false)
            .expect("test plugin instance")
            .into_host();
    // SAFETY: the pointer `into_host` returned, used as a host uses it and not after
    // `destroy`.
    unsafe {
        assert!(plugin_init(plugin));
        assert!(plugin_activate(plugin, 48_000.0, 1, 512));
        plugin_reset(plugin);
        plugin_deactivate(plugin);
        super::plugin_destroy(plugin);
    }
    assert_eq!(log.destroyed.load(Ordering::Relaxed), 1);
}

#[test]
fn the_product_is_constructed_at_init_not_at_create() {
    let (registration, log) = plugin(Behaviour::default());
    let instance = create(registration, ptr::null());
    assert_eq!(log.created.load(Ordering::Relaxed), 0);
    // SAFETY: the instance's own plugin.
    assert!(unsafe { plugin_init(handle(&instance)) });
    assert_eq!(log.created.load(Ordering::Relaxed), 1);
}

#[test]
fn activate_forwards_host_port_requests() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, _) = plugin(Behaviour {
        requests_ports_at_activate: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, &host);
    assert_eq!(RecordingHost::count(&recorder.get_extension), 0);

    assert!(activate(&instance));
    assert_eq!(RecordingHost::count(&recorder.get_extension), 2);
    assert_eq!(
        RecordingHost::count(&recorder.audio_ports_is_rescan_flag_supported),
        1
    );
    assert_eq!(RecordingHost::count(&recorder.audio_ports_rescan), 1);
    assert_eq!(
        RecordingHost::count(&recorder.note_ports_supported_dialects),
        1
    );
    assert_eq!(RecordingHost::count(&recorder.note_ports_rescan), 1);
}

#[test]
fn product_construction_keeps_host_extension_proxies_inert() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, _) = plugin(Behaviour {
        requests_lifecycle_at_create: true,
        requests_ports_at_create: true,
        ..Behaviour::default()
    });
    let _instance = create_initialized(registration, &host);

    assert_eq!(RecordingHost::count(&recorder.request_restart), 0);
    assert_eq!(RecordingHost::count(&recorder.request_process), 0);
    // CLAP allows host calls from `plugin.init`: the callback asked for during construction
    // reaches the host once the proxies are live, rather than being lost.
    assert_eq!(RecordingHost::count(&recorder.request_callback), 1);
    assert_eq!(RecordingHost::count(&recorder.get_extension), 0);
    assert_eq!(
        RecordingHost::count(&recorder.audio_ports_is_rescan_flag_supported),
        0
    );
    assert_eq!(RecordingHost::count(&recorder.audio_ports_rescan), 0);
    assert_eq!(
        RecordingHost::count(&recorder.note_ports_supported_dialects),
        0
    );
    assert_eq!(RecordingHost::count(&recorder.note_ports_rescan), 0);
}

#[test]
fn a_host_that_answers_request_callback_at_once_does_not_deadlock_init() {
    let recorder = RecordingHost::default();
    let host = recorder.clap_host();
    let (registration, log) = plugin(Behaviour {
        requests_callback_when_ready: true,
        ..Behaviour::default()
    });
    let instance = create(registration, &host);
    recorder
        .answers_callback_requests_on
        .store(handle(&instance).cast_mut(), Ordering::Relaxed);

    // The core asks for a callback from `host_extensions_ready`, while the adapter holds
    // the core; the host calls `on_main_thread` before returning. That call is put off,
    // then asked for again once the core is free, and delivered then.
    // SAFETY: the instance's own plugin.
    assert!(unsafe { plugin_init(handle(&instance)) });
    assert_eq!(log.on_main_thread.load(Ordering::Relaxed), 1);
    assert_eq!(RecordingHost::count(&recorder.request_callback), 2);
}

#[test]
fn activation_is_refused_while_the_core_is_being_called() {
    let (registration, _) = plugin(Behaviour::default());
    let instance = create_initialized(registration, ptr::null());
    let core = instance.core.lock();
    assert!(!activate(&instance), "refused, not deadlocked");
    drop(core);
    assert!(activate(&instance));
}

#[test]
fn the_core_is_free_only_once_its_caller_has_left_the_record() {
    let (registration, _) = plugin(Behaviour::default());
    let instance = create_initialized(registration, ptr::null());
    let state: &PluginInstanceState = &instance;
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        // Spins for the lock, so it takes it the moment a call lets go of it.
        scope.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if let Some(core) = state.core.try_lock() {
                    assert_eq!(state.core_calls.depth(), 0, "a caller still on record");
                    drop(core);
                }
            }
        });
        for _ in 0..20_000 {
            drop(state.call_core());
        }
        done.store(true, Ordering::Release);
    });
}

#[test]
fn parameter_queries_answer_while_the_core_is_locked() {
    let (registration, _) = plugin(Behaviour {
        with_params: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let params = extension::<clap_plugin_params>(&instance, CLAP_EXT_PARAMS).unwrap();
    let _core = instance.core.lock();
    // A query that waited for the core, or gave up on it, would hang here or answer
    // "no parameters".
    // SAFETY: the instance's own plugin.
    assert_eq!(unsafe { (params.count.unwrap())(handle(&instance)) }, 2);
    let mut value = f64::NAN;
    // SAFETY: the instance's own plugin and a writable `f64`.
    assert!(unsafe {
        (params.get_value.unwrap())(handle(&instance), TwoParams::PLAIN, &mut value)
    });
    assert_eq!(value, TwoParams::value(TwoParams::PLAIN));
    // SAFETY: an all-zero `clap_param_info` is valid, and the instance's own plugin.
    let mut info: clap_param_info = unsafe { std::mem::zeroed() };
    // SAFETY: the instance's own plugin and a writable info.
    assert!(unsafe { (params.get_info.unwrap())(handle(&instance), 0, &mut info) });
    assert_eq!(info.id, TwoParams::PLAIN);
}

/// Whether `params.get_info` answers for the parameter at `index`.
fn param_is_listed(instance: &Hosted, index: u32) -> bool {
    let params = extension::<clap_plugin_params>(instance, CLAP_EXT_PARAMS).unwrap();
    // SAFETY: an all-zero `clap_param_info` is valid.
    let mut info: clap_param_info = unsafe { std::mem::zeroed() };
    // SAFETY: the instance's own plugin and a writable info.
    unsafe { (params.get_info.unwrap())(handle(instance), index, &mut info) }
}

#[test]
fn a_parameter_id_vst3_reserves_is_withheld_from_the_vst3_wrapper_alone() {
    let (registration, _) = plugin(Behaviour {
        with_params: true,
        ..Behaviour::default()
    });
    let as_clap = create_initialized(registration, ptr::null());
    assert!(param_is_listed(&as_clap, 0));
    assert!(param_is_listed(&as_clap, 1));

    let wrapper = RecordingHost::wrapper(c"vst3");
    let host = wrapper.clap_host();
    let as_vst3 = create_initialized(registration, &host);
    assert!(param_is_listed(&as_vst3, 0));
    assert!(!param_is_listed(&as_vst3, 1));
}

#[test]
fn the_wrapper_flavor_at_init_is_the_one_format_everyone_sees() {
    use nova_plugin_api::LoadedFormat;

    // A wrapper whose host name carries no `(CLAP-as-...)` suffix: only the flavor says
    // what the plugin is loaded as, and it can't be asked before init.
    let wrapper = RecordingHost::wrapper(c"vst3");
    let host = wrapper.clap_host();
    let (registration, log) = plugin(Behaviour::default());
    let instance = create(registration, &host);
    assert_eq!(instance.loaded_format(), LoadedFormat::Clap);
    // SAFETY: the instance's own plugin.
    assert!(unsafe { plugin_init(handle(&instance)) });
    assert_eq!(instance.loaded_format(), LoadedFormat::Vst3);
    assert_eq!(
        *log.formats.lock(),
        [(LoadedFormat::Vst3, LoadedFormat::Vst3)],
        "the product's format and its host context agree with the adapter"
    );
}

/// What `note_ports.get` answers for the port at `index`: its ID, or `None` when refused.
fn note_port_id(instance: &Hosted, index: u32, is_input: bool) -> Option<u32> {
    let ports = extension::<clap_plugin_note_ports>(instance, CLAP_EXT_NOTE_PORTS).unwrap();
    // SAFETY: an all-zero `clap_note_port_info` is valid.
    let mut info: clap_note_port_info = unsafe { std::mem::zeroed() };
    // SAFETY: the instance's own plugin and a writable info.
    unsafe { (ports.get.unwrap())(handle(instance), index, is_input, &mut info) }.then_some(info.id)
}

#[test]
fn only_the_validator_is_given_an_output_note_port_for_a_missing_input() {
    let (registration, _) = plugin(Behaviour {
        with_note_output: true,
        ..Behaviour::default()
    });
    let init = |clap_host_name| {
        let instance = create_named(registration, ptr::null(), clap_host_name);
        // SAFETY: the instance's own plugin.
        assert!(unsafe { plugin_init(handle(&instance)) });
        instance
    };

    let validator = init(Some("clap-validator"));
    assert_eq!(note_port_id(&validator, 0, false), Some(NOTE_OUTPUT_ID));
    assert_eq!(note_port_id(&validator, 0, true), Some(NOTE_OUTPUT_ID));
    assert_eq!(note_port_id(&validator, 1, true), None);

    for real_host in [Some("Bitwig Studio"), None] {
        let instance = init(real_host);
        assert_eq!(note_port_id(&instance, 0, false), Some(NOTE_OUTPUT_ID));
        assert_eq!(note_port_id(&instance, 0, true), None);
    }
}

#[test]
fn the_vst3_wrapper_is_told_each_note_ports_own_midi_channels() {
    let channels = |behaviour, note_port| {
        let (registration, _) = plugin(behaviour);
        let instance = create_initialized(registration, ptr::null());
        let vst3 = extension::<ClapPluginAsVst3>(&instance, CLAP_PLUGIN_AS_VST3).unwrap();
        // SAFETY: the instance's own plugin.
        unsafe { (vst3.get_num_midi_channels.unwrap())(handle(&instance), note_port) }
    };
    let with_input = |note_input_channels| Behaviour {
        note_input_channels,
        ..Behaviour::default()
    };
    assert_eq!(channels(with_input(Some(4)), 0), 4);
    assert_eq!(channels(with_input(Some(40)), 0), 16);
    // Never zero, which the wrapper reads as sixteen channels of controller proxies:
    // not for a port the plugin lacks, nor for a plugin with no note ports at all.
    assert_eq!(channels(with_input(Some(4)), 1), 1);
    assert_eq!(channels(with_input(None), 0), 1);
}

#[test]
fn the_gui_vtable_keeps_its_floating_callbacks() {
    let (registration, _) = plugin(Behaviour {
        with_gui: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let gui = extension::<clap_plugin_gui>(&instance, CLAP_EXT_GUI).expect("a GUI");
    let plugin = handle(&instance);
    let (set_transient, suggest_title) = (
        gui.set_transient.expect("present for every plugin"),
        gui.suggest_title.expect("present for every plugin"),
    );
    assert!(gui.show.is_some() && gui.hide.is_some());
    // An embedded-only editor answers them without doing anything, and still reports no
    // floating API.
    // SAFETY: the instance's own plugin; the null arguments are allowed.
    unsafe {
        assert!(!set_transient(plugin, ptr::null()));
        suggest_title(plugin, ptr::null());
        assert!(!(gui.is_api_supported.unwrap())(
            plugin,
            clap_sys::ext::gui::CLAP_WINDOW_API_COCOA.as_ptr(),
            true
        ));
    }
}

#[test]
fn a_host_scale_is_refused_where_sizes_are_logical() {
    let (registration, log) = plugin(Behaviour {
        with_gui: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let gui = extension::<clap_plugin_gui>(&instance, CLAP_EXT_GUI).expect("a GUI");
    // SAFETY: the instance's own plugin.
    let accepted = unsafe { (gui.set_scale.unwrap())(handle(&instance), 2.0) };
    if nova_format_runtime::host_scale_is_refused() {
        assert!(!accepted);
        assert!(log.calls().is_empty(), "the plugin never sees the scale");
    } else {
        assert!(accepted);
        assert_eq!(log.calls(), ["set scale 2"]);
    }
}

#[test]
fn a_preset_file_loads_through_the_null_key_the_provider_reports() {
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
    let plugin = handle(&instance);

    // SAFETY: the instance's own plugin, a NUL-terminated path and the null key CLAP
    // allows for a file that holds one preset.
    assert!(unsafe {
        from_location(
            plugin,
            CLAP_PRESET_DISCOVERY_LOCATION_FILE,
            c"/presets/Warm.novapreset".as_ptr(),
            ptr::null(),
        )
    });
    // A factory preset has no path and must name its key.
    // SAFETY: the instance's own plugin; both strings null.
    assert!(!unsafe {
        from_location(
            plugin,
            CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
            ptr::null(),
            ptr::null(),
        )
    });
    // SAFETY: the instance's own plugin and a NUL-terminated key.
    assert!(unsafe {
        from_location(
            plugin,
            CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
            ptr::null(),
            c"init".as_ptr(),
        )
    });

    assert_eq!(
        log.calls(),
        [
            "load preset Some(\"/presets/Warm.novapreset\") \"\"",
            "load preset None \"init\"",
        ]
    );
    assert_eq!(
        *recorder.preset_reports.lock(),
        [
            "loaded Some(\"/presets/Warm.novapreset\") None",
            "error None None",
            "loaded None Some(\"init\")",
        ]
    );
}

#[test]
fn state_is_not_saved_from_inside_a_realtime_callback() {
    unsafe extern "C" fn write(
        _stream: *const clap_ostream,
        _buffer: *const std::ffi::c_void,
        size: u64,
    ) -> i64 {
        size as i64
    }
    let stream = clap_ostream {
        ctx: ptr::null_mut(),
        write: Some(write),
    };
    let (registration, log) = plugin(Behaviour {
        with_state: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let save = extension::<clap_plugin_state>(&instance, CLAP_EXT_STATE)
        .and_then(|state| state.save)
        .expect("state");

    {
        // This thread is inside `process`: a host calling `state.save` from here has
        // re-entered the plugin from its audio callback.
        let _in_process = CallbackGuard::enter(&instance.rt_process_depth);
        // SAFETY: the instance's own plugin and a complete stream.
        assert!(!unsafe { save(handle(&instance), &stream) });
        assert!(log.calls().is_empty());
    }
    // SAFETY: as above.
    assert!(unsafe { save(handle(&instance), &stream) });
    assert_eq!(log.calls(), ["save state"]);
}

#[test]
fn the_entry_is_initialised_by_the_first_init_and_released_by_the_matching_deinit() {
    use std::sync::atomic::AtomicU32;

    use nova_plugin_api::{EntryContext, LogConfig, PluginEntry, PluginFactory, PluginResult};

    #[derive(Default)]
    struct CountingEntry {
        inits: AtomicU32,
        deinits: AtomicU32,
    }

    impl PluginEntry for CountingEntry {
        fn log_config(&'static self) -> Option<&'static LogConfig> {
            None
        }

        fn init(&self, context: EntryContext<'_>) -> PluginResult<()> {
            assert_eq!(context.plugin_path, Some("/plugins/Test.clap"));
            self.inits.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn deinit(&self) {
            self.deinits.fetch_add(1, Ordering::Relaxed);
        }

        fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
            None
        }
    }

    let entry: &'static CountingEntry = Box::leak(Box::default());
    let registration: &'static EntryRegistration =
        Box::leak(Box::new(EntryRegistration::new(entry)));
    let init = || {
        // SAFETY: a NUL-terminated path literal.
        unsafe { super::entry_init(registration, c"/plugins/Test.clap".as_ptr()) }
    };
    let counts = || {
        (
            entry.inits.load(Ordering::Relaxed),
            entry.deinits.load(Ordering::Relaxed),
        )
    };

    // A deinit with no init before it does nothing.
    super::entry_deinit(registration);
    assert_eq!(counts(), (0, 0));

    // Hosts may init more than once; only the last deinit releases the entry.
    assert!(init());
    assert!(init());
    assert_eq!(counts(), (1, 0));
    super::entry_deinit(registration);
    assert_eq!(counts(), (1, 0));
    super::entry_deinit(registration);
    assert_eq!(counts(), (1, 1));

    // A path that isn't UTF-8 fails the init and leaves nothing to deinit.
    // SAFETY: a NUL-terminated byte string.
    assert!(!unsafe { super::entry_init(registration, c"\xff".as_ptr()) });
    super::entry_deinit(registration);
    assert_eq!(counts(), (1, 1));
}

#[test]
fn realtime_callback_tracking_only_counts_the_entering_thread() {
    let tracker = CallbackTracker::new();
    let guard = CallbackGuard::enter(&tracker);

    // `state.load` from the main thread may overlap with `process` on the audio thread.
    // Only a re-entrant call from inside the callback itself must be rejected.
    assert!(tracker.is_entered_by_current_thread());
    std::thread::scope(|scope| {
        scope.spawn(|| assert!(!tracker.is_entered_by_current_thread()));
    });

    drop(guard);
    assert!(!tracker.is_entered_by_current_thread());
}
