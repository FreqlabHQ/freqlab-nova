//! The host extensions beyond the core set: audio-ports-config, surround, ambisonic,
//! preset-load, remote-controls, note-name, voice-info, track-info, transport-control,
//! context-menu, thread-pool and event-registry. Like the core ones, callbacks only record
//! what the plugin asked; [`ClapInstance::poll`] reports it.
//!
//! [`ClapInstance::poll`]: crate::ClapInstance::poll

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use clap_sys::color::clap_color;
use clap_sys::ext::ambisonic::{
    CLAP_EXT_AMBISONIC, CLAP_EXT_AMBISONIC_COMPAT, clap_host_ambisonic,
};
use clap_sys::ext::audio_ports_config::{
    CLAP_EXT_AUDIO_PORTS_CONFIG, clap_host_audio_ports_config,
};
use clap_sys::ext::context_menu::{
    CLAP_CONTEXT_MENU_TARGET_KIND_PARAM, CLAP_EXT_CONTEXT_MENU, CLAP_EXT_CONTEXT_MENU_COMPAT,
    clap_context_menu_builder, clap_context_menu_target, clap_host_context_menu,
};
use clap_sys::ext::draft::transport_control::{
    CLAP_EXT_TRANSPORT_CONTROL, clap_host_transport_control,
};
use clap_sys::ext::event_registry::{CLAP_EXT_EVENT_REGISTRY, clap_host_event_registry};
use clap_sys::ext::note_name::{CLAP_EXT_NOTE_NAME, clap_host_note_name};
use clap_sys::ext::preset_load::{
    CLAP_EXT_PRESET_LOAD, CLAP_EXT_PRESET_LOAD_COMPAT, clap_host_preset_load,
};
use clap_sys::ext::remote_controls::{
    CLAP_EXT_REMOTE_CONTROLS, CLAP_EXT_REMOTE_CONTROLS_COMPAT, clap_host_remote_controls,
};
use clap_sys::ext::surround::{CLAP_EXT_SURROUND, CLAP_EXT_SURROUND_COMPAT, clap_host_surround};
use clap_sys::ext::thread_pool::{
    CLAP_EXT_THREAD_POOL, clap_host_thread_pool, clap_plugin_thread_pool,
};
use clap_sys::ext::track_info::{
    CLAP_EXT_TRACK_INFO, CLAP_EXT_TRACK_INFO_COMPAT, CLAP_TRACK_INFO_HAS_AUDIO_CHANNEL,
    CLAP_TRACK_INFO_HAS_TRACK_COLOR, CLAP_TRACK_INFO_HAS_TRACK_NAME, CLAP_TRACK_INFO_IS_FOR_BUS,
    CLAP_TRACK_INFO_IS_FOR_MASTER, CLAP_TRACK_INFO_IS_FOR_RETURN_TRACK, clap_host_track_info,
    clap_track_info,
};
use clap_sys::ext::voice_info::{CLAP_EXT_VOICE_INFO, clap_host_voice_info};
use clap_sys::fixedpoint::{CLAP_BEATTIME_FACTOR, clap_beattime};
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;

use crate::host::{ContextMenuTarget, HostRequest, TransportRequest, flag, raise, shared};
use crate::presets::PresetLocation;
use crate::strings::{c_string, fill_text, text};
use crate::threads::{Callback, check};

/// The extension for `id`, if it is one of these.
pub(crate) fn extension(id: &CStr) -> Option<*const c_void> {
    let pointer: *const c_void = if id == CLAP_EXT_AUDIO_PORTS_CONFIG {
        &PORTS_CONFIG as *const _ as _
    } else if id == CLAP_EXT_SURROUND || id == CLAP_EXT_SURROUND_COMPAT {
        &SURROUND as *const _ as _
    } else if id == CLAP_EXT_AMBISONIC || id == CLAP_EXT_AMBISONIC_COMPAT {
        &AMBISONIC as *const _ as _
    } else if id == CLAP_EXT_PRESET_LOAD || id == CLAP_EXT_PRESET_LOAD_COMPAT {
        &PRESET_LOAD as *const _ as _
    } else if id == CLAP_EXT_REMOTE_CONTROLS || id == CLAP_EXT_REMOTE_CONTROLS_COMPAT {
        &REMOTE_CONTROLS as *const _ as _
    } else if id == CLAP_EXT_NOTE_NAME {
        &NOTE_NAME as *const _ as _
    } else if id == CLAP_EXT_VOICE_INFO {
        &VOICE_INFO as *const _ as _
    } else if id == CLAP_EXT_TRACK_INFO || id == CLAP_EXT_TRACK_INFO_COMPAT {
        &TRACK_INFO as *const _ as _
    } else if id == CLAP_EXT_TRANSPORT_CONTROL {
        &TRANSPORT as *const _ as _
    } else if id == CLAP_EXT_CONTEXT_MENU || id == CLAP_EXT_CONTEXT_MENU_COMPAT {
        &CONTEXT_MENU as *const _ as _
    } else if id == CLAP_EXT_THREAD_POOL {
        &THREAD_POOL as *const _ as _
    } else if id == CLAP_EXT_EVENT_REGISTRY {
        &EVENT_REGISTRY as *const _ as _
    } else if cfg!(unix) && id == clap_sys::ext::posix_fd_support::CLAP_EXT_POSIX_FD_SUPPORT {
        &POSIX_FD as *const _ as _
    } else {
        return None;
    };
    Some(pointer)
}

fn request(host: *const clap_host, request: HostRequest) {
    if let Some(shared) = shared(host) {
        shared.request(request);
    }
}

static PORTS_CONFIG: clap_host_audio_ports_config = clap_host_audio_ports_config {
    rescan: Some(ports_config_rescan),
};

unsafe extern "C" fn ports_config_rescan(host: *const clap_host) {
    check(host, Callback::PortsConfigRescan);
    raise(host, flag::PORTS_CONFIG);
}

static SURROUND: clap_host_surround = clap_host_surround {
    changed: Some(surround_changed),
};

unsafe extern "C" fn surround_changed(host: *const clap_host) {
    check(host, Callback::SurroundChanged);
    raise(host, flag::SURROUND);
}

static AMBISONIC: clap_host_ambisonic = clap_host_ambisonic {
    changed: Some(ambisonic_changed),
};

unsafe extern "C" fn ambisonic_changed(host: *const clap_host) {
    check(host, Callback::AmbisonicChanged);
    raise(host, flag::AMBISONIC);
}

static PRESET_LOAD: clap_host_preset_load = clap_host_preset_load {
    on_error: Some(preset_error),
    loaded: Some(preset_loaded),
};

unsafe extern "C" fn preset_error(
    host: *const clap_host,
    kind: u32,
    location: *const c_char,
    load_key: *const c_char,
    os_error: i32,
    message: *const c_char,
) {
    check(host, Callback::PresetError);
    request(
        host,
        HostRequest::PresetError {
            location: PresetLocation::from_clap(kind, location),
            load_key: text(load_key),
            os_error,
            message: text(message),
        },
    );
}

unsafe extern "C" fn preset_loaded(
    host: *const clap_host,
    kind: u32,
    location: *const c_char,
    load_key: *const c_char,
) {
    check(host, Callback::PresetLoaded);
    request(
        host,
        HostRequest::PresetLoaded {
            location: PresetLocation::from_clap(kind, location),
            load_key: text(load_key),
        },
    );
}

static REMOTE_CONTROLS: clap_host_remote_controls = clap_host_remote_controls {
    changed: Some(remote_controls_changed),
    suggest_page: Some(remote_controls_suggest),
};

unsafe extern "C" fn remote_controls_changed(host: *const clap_host) {
    check(host, Callback::RemoteControlsChanged);
    raise(host, flag::REMOTE_CONTROLS);
}

unsafe extern "C" fn remote_controls_suggest(host: *const clap_host, page_id: clap_id) {
    check(host, Callback::RemoteControlsSuggest);
    request(host, HostRequest::RemoteControlsSuggestPage(page_id));
}

static NOTE_NAME: clap_host_note_name = clap_host_note_name {
    changed: Some(note_names_changed),
};

unsafe extern "C" fn note_names_changed(host: *const clap_host) {
    check(host, Callback::NoteNamesChanged);
    raise(host, flag::NOTE_NAMES);
}

static VOICE_INFO: clap_host_voice_info = clap_host_voice_info {
    changed: Some(voice_info_changed),
};

unsafe extern "C" fn voice_info_changed(host: *const clap_host) {
    check(host, Callback::VoiceInfoChanged);
    raise(host, flag::VOICE_INFO);
}

static TRACK_INFO: clap_host_track_info = clap_host_track_info {
    get: Some(track_info_get),
};

/// Port types track-info can point at (the pointer must outlive the call: statics do).
fn port_type(name: &str) -> *const c_char {
    match name {
        "mono" => c"mono".as_ptr(),
        "stereo" => c"stereo".as_ptr(),
        "surround" => c"surround".as_ptr(),
        "ambisonic" => c"ambisonic".as_ptr(),
        _ => ptr::null(),
    }
}

unsafe extern "C" fn track_info_get(host: *const clap_host, info: *mut clap_track_info) -> bool {
    check(host, Callback::TrackInfoGet);
    let (Some(shared), false) = (shared(host), info.is_null()) else {
        return false;
    };
    let track = shared
        .track
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let Some(track) = track.as_ref() else {
        return false;
    };
    // SAFETY: checked non-null; the plugin owns the struct for the call.
    let info = unsafe { &mut *info };
    info.flags = 0;
    info.name = [0; clap_sys::string_sizes::CLAP_NAME_SIZE];
    if let Some(name) = &track.name {
        info.flags |= CLAP_TRACK_INFO_HAS_TRACK_NAME;
        fill_text(&mut info.name, name);
    }
    if let Some([red, green, blue, alpha]) = track.color {
        info.flags |= CLAP_TRACK_INFO_HAS_TRACK_COLOR;
        info.color = clap_color {
            alpha,
            red,
            green,
            blue,
        };
    }
    info.audio_channel_count = -1;
    info.audio_port_type = ptr::null();
    if let Some((channels, kind)) = &track.channels {
        info.flags |= CLAP_TRACK_INFO_HAS_AUDIO_CHANNEL;
        info.audio_channel_count = *channels;
        info.audio_port_type = port_type(kind);
    }
    for (on, bit) in [
        (track.is_return, CLAP_TRACK_INFO_IS_FOR_RETURN_TRACK),
        (track.is_bus, CLAP_TRACK_INFO_IS_FOR_BUS),
        (track.is_master, CLAP_TRACK_INFO_IS_FOR_MASTER),
    ] {
        if on {
            info.flags |= bit;
        }
    }
    true
}

static TRANSPORT: clap_host_transport_control = clap_host_transport_control {
    request_start: Some(transport_start),
    request_stop: Some(transport_stop),
    request_continue: Some(transport_continue),
    request_pause: Some(transport_pause),
    request_toggle_play: Some(transport_toggle_play),
    request_jump: Some(transport_jump),
    request_loop_region: Some(transport_loop_region),
    request_toggle_loop: Some(transport_toggle_loop),
    request_enable_loop: Some(transport_enable_loop),
    request_record: Some(transport_record),
    request_toggle_record: Some(transport_toggle_record),
};

fn transport(host: *const clap_host, wanted: TransportRequest) {
    request(host, HostRequest::Transport(wanted));
}

fn beats(time: clap_beattime) -> f64 {
    time as f64 / CLAP_BEATTIME_FACTOR as f64
}

unsafe extern "C" fn transport_start(host: *const clap_host) {
    check(host, Callback::TransportControl);
    transport(host, TransportRequest::Start);
}
unsafe extern "C" fn transport_stop(host: *const clap_host) {
    check(host, Callback::TransportControl);
    transport(host, TransportRequest::Stop);
}
unsafe extern "C" fn transport_continue(host: *const clap_host) {
    check(host, Callback::TransportControl);
    transport(host, TransportRequest::Continue);
}
unsafe extern "C" fn transport_pause(host: *const clap_host) {
    check(host, Callback::TransportControl);
    transport(host, TransportRequest::Pause);
}
unsafe extern "C" fn transport_toggle_play(host: *const clap_host) {
    check(host, Callback::TransportControl);
    transport(host, TransportRequest::TogglePlay);
}
unsafe extern "C" fn transport_jump(host: *const clap_host, position: clap_beattime) {
    check(host, Callback::TransportControl);
    transport(host, TransportRequest::Jump(beats(position)));
}
unsafe extern "C" fn transport_loop_region(
    host: *const clap_host,
    start: clap_beattime,
    duration: clap_beattime,
) {
    check(host, Callback::TransportControl);
    transport(
        host,
        TransportRequest::LoopRegion {
            start: beats(start),
            duration: beats(duration),
        },
    );
}
unsafe extern "C" fn transport_toggle_loop(host: *const clap_host) {
    check(host, Callback::TransportControl);
    transport(host, TransportRequest::ToggleLoop);
}
unsafe extern "C" fn transport_enable_loop(host: *const clap_host, on: bool) {
    check(host, Callback::TransportControl);
    transport(host, TransportRequest::EnableLoop(on));
}
unsafe extern "C" fn transport_record(host: *const clap_host, on: bool) {
    check(host, Callback::TransportControl);
    transport(host, TransportRequest::Record(on));
}
unsafe extern "C" fn transport_toggle_record(host: *const clap_host) {
    check(host, Callback::TransportControl);
    transport(host, TransportRequest::ToggleRecord);
}

static CONTEXT_MENU: clap_host_context_menu = clap_host_context_menu {
    populate: Some(menu_populate),
    perform: Some(menu_perform),
    can_popup: Some(menu_can_popup),
    popup: Some(menu_popup),
};

/// The target a plugin passed, as Nova names it.
fn target_from_clap(target: *const clap_context_menu_target) -> ContextMenuTarget {
    // SAFETY: a valid target or null (the global menu).
    match unsafe { target.as_ref() } {
        Some(target) if target.kind == CLAP_CONTEXT_MENU_TARGET_KIND_PARAM => {
            ContextMenuTarget::Param(target.id)
        }
        _ => ContextMenuTarget::Global,
    }
}

/// Adds the host's own items (set with `set_context_menu_items`) to a menu the plugin is
/// building, keeping their nesting. Items the builder doesn't take are left out.
unsafe extern "C" fn menu_populate(
    host: *const clap_host,
    _target: *const clap_context_menu_target,
    builder: *const clap_context_menu_builder,
) -> bool {
    check(host, Callback::ContextMenuPopulate);
    // SAFETY: the plugin passes a builder that is valid for this call, or null, which is refused.
    let (Some(shared), Some(builder)) = (shared(host), unsafe { builder.as_ref() }) else {
        return false;
    };
    let items = shared
        .menu
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    add_menu_items(builder, &items);
    true
}

fn add_menu_items(builder: &clap_context_menu_builder, items: &[crate::MenuItem]) {
    use crate::MenuItem;
    use clap_sys::ext::context_menu::*;
    let (Some(add), Some(supports)) = (builder.add_item, builder.supports) else {
        return;
    };
    let add = |kind: u32, data: *const c_void| {
        // SAFETY: the plugin's builder, during populate; `data` matches `kind`.
        unsafe { supports(builder, kind) && add(builder, kind, data) }
    };
    for item in items {
        // Labels live through the call that hands them over.
        match item {
            MenuItem::Entry {
                label,
                enabled,
                action,
            } => {
                let label = c_string(label);
                let entry = clap_context_menu_entry {
                    label: label.as_ptr(),
                    is_enabled: *enabled,
                    action_id: *action,
                };
                add(
                    CLAP_CONTEXT_MENU_ITEM_ENTRY,
                    &entry as *const _ as *const c_void,
                );
            }
            MenuItem::Check {
                label,
                enabled,
                checked,
                action,
            } => {
                let label = c_string(label);
                let entry = clap_context_menu_check_entry {
                    label: label.as_ptr(),
                    is_enabled: *enabled,
                    is_checked: *checked,
                    action_id: *action,
                };
                add(
                    CLAP_CONTEXT_MENU_ITEM_CHECK_ENTRY,
                    &entry as *const _ as *const c_void,
                );
            }
            MenuItem::Separator => {
                add(CLAP_CONTEXT_MENU_ITEM_SEPARATOR, ptr::null());
            }
            MenuItem::Title { title, enabled } => {
                let title = c_string(title);
                let entry = clap_context_menu_item_title {
                    title: title.as_ptr(),
                    is_enabled: *enabled,
                };
                add(
                    CLAP_CONTEXT_MENU_ITEM_TITLE,
                    &entry as *const _ as *const c_void,
                );
            }
            MenuItem::Submenu {
                label,
                enabled,
                items,
            } => {
                let label = c_string(label);
                let submenu = clap_context_menu_submenu {
                    label: label.as_ptr(),
                    is_enabled: *enabled,
                };
                if add(
                    CLAP_CONTEXT_MENU_ITEM_BEGIN_SUBMENU,
                    &submenu as *const _ as *const c_void,
                ) {
                    add_menu_items(builder, items);
                    add(CLAP_CONTEXT_MENU_ITEM_END_SUBMENU, ptr::null());
                }
            }
        }
    }
}

/// Whether `action` is one of the host's items, at any depth.
fn has_action(items: &[crate::MenuItem], action: clap_id) -> bool {
    use crate::MenuItem;
    items.iter().any(|item| match item {
        MenuItem::Entry { action: a, .. } | MenuItem::Check { action: a, .. } => *a == action,
        MenuItem::Submenu { items, .. } => has_action(items, action),
        _ => false,
    })
}

/// The plugin ran one of the host's items it put in its menu: the application hears of it
/// from `poll` as `HostRequest::ContextMenuAction`.
unsafe extern "C" fn menu_perform(
    host: *const clap_host,
    target: *const clap_context_menu_target,
    action_id: clap_id,
) -> bool {
    check(host, Callback::ContextMenuPerform);
    let Some(shared) = shared(host) else {
        return false;
    };
    let known = has_action(
        &shared
            .menu
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()),
        action_id,
    );
    if known {
        shared.request(HostRequest::ContextMenuAction {
            target: target_from_clap(target),
            action: action_id,
        });
    }
    known
}

unsafe extern "C" fn menu_can_popup(host: *const clap_host) -> bool {
    check(host, Callback::ContextMenuCanPopup);
    true
}

unsafe extern "C" fn menu_popup(
    host: *const clap_host,
    target: *const clap_context_menu_target,
    screen: i32,
    x: i32,
    y: i32,
) -> bool {
    check(host, Callback::ContextMenuPopup);
    request(
        host,
        HostRequest::ContextMenu {
            target: target_from_clap(target),
            screen,
            x,
            y,
        },
    );
    true
}

static THREAD_POOL: clap_host_thread_pool = clap_host_thread_pool {
    request_exec: Some(thread_pool_exec),
};

/// Runs the plugin's tasks one after another on the calling (audio) thread: allowed by
/// CLAP, and the only choice that never blocks or allocates.
unsafe extern "C" fn thread_pool_exec(host: *const clap_host, tasks: u32) -> bool {
    check(host, Callback::ThreadPoolExec);
    let Some(shared) = shared(host) else {
        return false;
    };
    let plugin = shared.plugin.load(std::sync::atomic::Ordering::Acquire);
    if plugin.is_null() {
        return false;
    }
    // SAFETY: the plugin is alive while it calls its host.
    let Some(get) = (unsafe { (*plugin).get_extension }) else {
        return false;
    };
    let pool =
        // SAFETY: the plugin is alive while it calls its host, and `get_extension` is callable from
        // any thread with a static ID.
        unsafe { get(plugin, CLAP_EXT_THREAD_POOL.as_ptr()) } as *const clap_plugin_thread_pool;
    // SAFETY: the plugin's static extension struct, if any.
    let Some(exec) = (unsafe { pool.as_ref() }).and_then(|pool| pool.exec) else {
        return false;
    };
    // Only from process, as CLAP asks (the plugin then runs the tasks itself); and a task
    // that asks for more tasks would recurse without end on this one thread.
    if !crate::host::IN_AUDIO.with(std::cell::Cell::get)
        || shared
            .in_exec
            .swap(true, std::sync::atomic::Ordering::Acquire)
    {
        return false;
    }
    for task in 0..tasks {
        // SAFETY: inside the plugin's process call, as request_exec requires.
        unsafe { exec(plugin, task) };
    }
    shared
        .in_exec
        .store(false, std::sync::atomic::Ordering::Release);
    true
}

static POSIX_FD: clap_sys::ext::posix_fd_support::clap_host_posix_fd_support =
    clap_sys::ext::posix_fd_support::clap_host_posix_fd_support {
        register_fd: Some(register_fd),
        modify_fd: Some(modify_fd),
        unregister_fd: Some(unregister_fd),
    };

/// Watches an fd for the plugin; [`ClapInstance::poll`](crate::ClapInstance::poll)
/// polls the watched fds and calls the plugin's `on_fd`. Main thread only, as CLAP says.
unsafe extern "C" fn register_fd(host: *const clap_host, fd: i32, flags: u32) -> bool {
    check(host, Callback::FdRegister);
    let Some(shared) = shared(host) else {
        return false;
    };
    if fd < 0 || flags == 0 || !shared.is_main_thread() {
        return false;
    }
    let mut fds = shared
        .fds
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if fds.iter().any(|(known, _)| *known == fd) {
        return false;
    }
    fds.push((fd, flags));
    true
}

unsafe extern "C" fn modify_fd(host: *const clap_host, fd: i32, flags: u32) -> bool {
    check(host, Callback::FdModify);
    let Some(shared) = shared(host) else {
        return false;
    };
    let mut fds = shared
        .fds
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    match fds.iter_mut().find(|(known, _)| *known == fd) {
        Some(entry) if flags != 0 => {
            entry.1 = flags;
            true
        }
        _ => false,
    }
}

unsafe extern "C" fn unregister_fd(host: *const clap_host, fd: i32) -> bool {
    check(host, Callback::FdUnregister);
    let Some(shared) = shared(host) else {
        return false;
    };
    let mut fds = shared
        .fds
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let before = fds.len();
    fds.retain(|(known, _)| *known != fd);
    fds.len() != before
}

static EVENT_REGISTRY: clap_host_event_registry = clap_host_event_registry {
    query: Some(event_space),
};

/// This host speaks only CLAP's core event space.
unsafe extern "C" fn event_space(
    host: *const clap_host,
    _space_name: *const c_char,
    space_id: *mut u16,
) -> bool {
    check(host, Callback::EventRegistryQuery);
    if !space_id.is_null() {
        // SAFETY: checked non-null.
        unsafe { *space_id = u16::MAX };
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{HostBox, HostInfo, HostShared, TrackInfo};

    fn host() -> (Box<HostShared>, Box<HostBox>) {
        let shared = Box::new(HostShared::new());
        let host = HostBox::new(&HostInfo::default(), &*shared);
        (shared, host)
    }

    fn get<T>(host: &HostBox, id: &CStr) -> &'static T {
        // SAFETY: the test's own `clap_host`, alive for the call.
        let pointer = unsafe { (host.clap.get_extension.unwrap())(&host.clap, id.as_ptr()) };
        assert!(!pointer.is_null(), "{id:?}");
        // SAFETY: a non-null extension pointer is the host's static struct of the type its ID
        // names.
        unsafe { &*(pointer as *const T) }
    }

    #[test]
    fn track_info_answers_what_the_host_set() {
        let (shared, host) = host();
        let ext = get::<clap_host_track_info>(&host, CLAP_EXT_TRACK_INFO);
        // SAFETY: plain data, for which all-zero bytes are a valid value.
        let mut info: clap_track_info = unsafe { std::mem::zeroed() };
        assert!(
            // SAFETY: the test's own `clap_host`, alive for the call.
            !unsafe { (ext.get.unwrap())(&host.clap, &mut info) },
            "nothing set"
        );
        *shared.track.lock().unwrap() = Some(TrackInfo {
            name: Some("Drums".into()),
            color: Some([255, 0, 0, 255]),
            channels: Some((2, "stereo".into())),
            is_bus: true,
            ..TrackInfo::default()
        });
        // SAFETY: the test's own `clap_host`, alive for the call.
        assert!(unsafe { (ext.get.unwrap())(&host.clap, &mut info) });
        assert_eq!(crate::strings::fixed_text(&info.name), "Drums");
        assert_eq!((info.color.red, info.color.green), (255, 0));
        assert_eq!(info.audio_channel_count, 2);
        // SAFETY: the host points `audio_port_type` at a static NUL-terminated string.
        assert_eq!(unsafe { CStr::from_ptr(info.audio_port_type) }, c"stereo");
        assert_eq!(
            info.flags,
            CLAP_TRACK_INFO_HAS_TRACK_NAME
                | CLAP_TRACK_INFO_HAS_TRACK_COLOR
                | CLAP_TRACK_INFO_HAS_AUDIO_CHANNEL
                | CLAP_TRACK_INFO_IS_FOR_BUS
        );
        assert!(
            get::<clap_host_track_info>(&host, CLAP_EXT_TRACK_INFO_COMPAT)
                .get
                .is_some(),
            "the draft ID is answered too"
        );
    }

    #[test]
    fn transport_preset_and_menu_requests_are_recorded_in_order() {
        let (shared, host) = host();
        let transport = get::<clap_host_transport_control>(&host, CLAP_EXT_TRANSPORT_CONTROL);
        // SAFETY: the test's own `clap_host`, alive for the call.
        unsafe { (transport.request_jump.unwrap())(&host.clap, 4 * CLAP_BEATTIME_FACTOR) };
        // SAFETY: the test's own `clap_host`, alive for the call.
        unsafe { (transport.request_continue.unwrap())(&host.clap) };
        let presets = get::<clap_host_preset_load>(&host, CLAP_EXT_PRESET_LOAD);
        // SAFETY: the test's own `clap_host`, alive for the call.
        unsafe {
            (presets.loaded.unwrap())(
                &host.clap,
                clap_sys::factory::preset_discovery::CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
                ptr::null(),
                c"Warm Pad".as_ptr(),
            )
        };
        let menu = get::<clap_host_context_menu>(&host, CLAP_EXT_CONTEXT_MENU);
        let target = clap_context_menu_target {
            kind: CLAP_CONTEXT_MENU_TARGET_KIND_PARAM,
            id: 7,
        };
        // SAFETY: the test's own `clap_host`, alive for the call.
        assert!(unsafe { (menu.can_popup.unwrap())(&host.clap) });
        // SAFETY: the test's own `clap_host`, alive for the call.
        assert!(unsafe { (menu.popup.unwrap())(&host.clap, &target, 0, 10, 20) });
        let requests = shared.requests.lock().unwrap().clone();
        assert_eq!(
            requests,
            [
                HostRequest::Transport(TransportRequest::Jump(4.0)),
                HostRequest::Transport(TransportRequest::Continue),
                HostRequest::PresetLoaded {
                    location: PresetLocation::Plugin,
                    load_key: "Warm Pad".into()
                },
                HostRequest::ContextMenu {
                    target: ContextMenuTarget::Param(7),
                    screen: 0,
                    x: 10,
                    y: 20
                },
            ]
        );
    }

    #[test]
    fn menu_labels_with_a_nul_reach_the_plugin_cut_at_it() {
        use clap_sys::ext::context_menu::{
            CLAP_CONTEXT_MENU_ITEM_ENTRY, CLAP_CONTEXT_MENU_ITEM_TITLE, clap_context_menu_entry,
            clap_context_menu_item_title,
        };

        unsafe extern "C" fn add_item(
            builder: *const clap_context_menu_builder,
            kind: u32,
            data: *const c_void,
        ) -> bool {
            // SAFETY: `ctx` is the test's label `Vec`, alive while `populate` runs.
            let labels = unsafe { &mut *((*builder).ctx as *mut Vec<String>) };
            let label = match kind {
                // SAFETY: `kind` says `data` is an entry, valid for the call.
                CLAP_CONTEXT_MENU_ITEM_ENTRY => unsafe {
                    (*(data as *const clap_context_menu_entry)).label
                },
                // SAFETY: `kind` says `data` is a title, valid for the call.
                CLAP_CONTEXT_MENU_ITEM_TITLE => unsafe {
                    (*(data as *const clap_context_menu_item_title)).title
                },
                _ => return false,
            };
            labels.push(text(label));
            true
        }
        unsafe extern "C" fn supports(_: *const clap_context_menu_builder, _: u32) -> bool {
            true
        }

        let (shared, host) = host();
        *shared.menu.lock().unwrap() = vec![
            crate::MenuItem::Title {
                title: "Host\0 items".into(),
                enabled: true,
            },
            crate::MenuItem::Entry {
                label: "Learn MIDI\0CC".into(),
                enabled: true,
                action: 1,
            },
        ];
        let mut labels: Vec<String> = Vec::new();
        let builder = clap_context_menu_builder {
            ctx: &mut labels as *mut Vec<String> as *mut c_void,
            add_item: Some(add_item),
            supports: Some(supports),
        };
        let menu = get::<clap_host_context_menu>(&host, CLAP_EXT_CONTEXT_MENU);
        // SAFETY: the test's own `clap_host`, alive for the call.
        assert!(unsafe { (menu.populate.unwrap())(&host.clap, ptr::null(), &builder) });
        assert_eq!(labels, ["Host", "Learn MIDI"]);
    }

    #[test]
    fn rescans_raise_flags_and_unknown_event_spaces_are_refused() {
        let (shared, host) = host();
        // SAFETY: the test's own `clap_host`, alive for the call.
        unsafe {
            (get::<clap_host_audio_ports_config>(&host, CLAP_EXT_AUDIO_PORTS_CONFIG)
                .rescan
                .unwrap())(&host.clap);
            (get::<clap_host_remote_controls>(&host, CLAP_EXT_REMOTE_CONTROLS)
                .changed
                .unwrap())(&host.clap);
            (get::<clap_host_voice_info>(&host, CLAP_EXT_VOICE_INFO)
                .changed
                .unwrap())(&host.clap);
        }
        assert_eq!(
            shared.take(
                flag::PORTS_CONFIG | flag::REMOTE_CONTROLS | flag::VOICE_INFO | flag::NOTE_NAMES
            ),
            flag::PORTS_CONFIG | flag::REMOTE_CONTROLS | flag::VOICE_INFO
        );
        let registry = get::<clap_host_event_registry>(&host, CLAP_EXT_EVENT_REGISTRY);
        let mut space = 0;
        // SAFETY: the test's own `clap_host`, alive for the call.
        assert!(!unsafe {
            (registry.query.unwrap())(&host.clap, c"com.example.space".as_ptr(), &mut space)
        });
        let pool = get::<clap_host_thread_pool>(&host, CLAP_EXT_THREAD_POOL);
        assert!(
            // SAFETY: the test's own `clap_host`, alive for the call.
            !unsafe { (pool.request_exec.unwrap())(&host.clap, 4) },
            "no plugin to run tasks for"
        );
    }
}
