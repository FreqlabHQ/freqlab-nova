//! Preset-discovery receiver and indexer callbacks.

use super::*;
use clap_sys::factory::preset_discovery::{
    clap_preset_discovery_filetype, clap_preset_discovery_indexer, clap_preset_discovery_location,
    clap_preset_discovery_metadata_receiver, clap_preset_discovery_soundpack,
};
use clap_sys::timestamp::clap_timestamp;
use clap_sys::universal_plugin_id::clap_universal_plugin_id;

fn with<R>(data: *mut c_void, f: impl FnOnce(&mut Discovery) -> R) -> R {
    // SAFETY: `data` is the `Discovery` that `discover_presets` put in the indexer and the
    // receiver, for the call that is running.
    f(unsafe { &mut *(data as *mut Discovery) })
}

fn text(value: *const c_char) -> String {
    if value.is_null() {
        String::new()
    } else {
        // SAFETY: not null; the provider gives NUL-terminated strings.
        unsafe { CStr::from_ptr(value) }
            .to_string_lossy()
            .into_owned()
    }
}

pub(super) unsafe extern "C" fn declare_filetype(
    _: *const clap_preset_discovery_indexer,
    _: *const clap_preset_discovery_filetype,
) -> bool {
    true
}

pub(super) unsafe extern "C" fn declare_location(
    indexer: *const clap_preset_discovery_indexer,
    location: *const clap_preset_discovery_location,
) -> bool {
    // SAFETY: the provider passes a valid location for the length of the call.
    let location = unsafe { &*location };
    let path = (!location.location.is_null()).then(|| text(location.location));
    // SAFETY: `indexer` is the one `discover_presets` passed to the provider.
    with(unsafe { (*indexer).indexer_data }, |d| {
        d.locations.push((location.kind, location.flags, path))
    });
    true
}

pub(super) unsafe extern "C" fn declare_soundpack(
    _: *const clap_preset_discovery_indexer,
    _: *const clap_preset_discovery_soundpack,
) -> bool {
    true
}

pub(super) unsafe extern "C" fn indexer_extension(
    _: *const clap_preset_discovery_indexer,
    _: *const c_char,
) -> *const c_void {
    ptr::null()
}

fn last(
    receiver: *const clap_preset_discovery_metadata_receiver,
    f: impl FnOnce(&mut DiscoveredPreset),
) {
    // SAFETY: `receiver` is the one `discover_presets` passed to the provider.
    with(unsafe { (*receiver).receiver_data }, |d| {
        if let Some(preset) = d.presets.last_mut() {
            f(preset);
        }
    });
}

pub(super) unsafe extern "C" fn on_error(
    receiver: *const clap_preset_discovery_metadata_receiver,
    os_error: i32,
    message: *const c_char,
) {
    let message = format!("{} (OS error {os_error})", text(message));
    // SAFETY: `receiver` is the one `discover_presets` passed to the provider.
    with(unsafe { (*receiver).receiver_data }, |d| {
        d.error = Some(message)
    });
}

pub(super) unsafe extern "C" fn begin_preset(
    receiver: *const clap_preset_discovery_metadata_receiver,
    name: *const c_char,
    load_key: *const c_char,
) -> bool {
    // SAFETY: `receiver` is the one `discover_presets` passed to the provider.
    with(unsafe { (*receiver).receiver_data }, |d| {
        d.presets.push(DiscoveredPreset {
            name: text(name),
            load_key: text(load_key),
            plugin_ids: Vec::new(),
            flags: 0,
            features: Vec::new(),
            description: String::new(),
            creators: Vec::new(),
        })
    });
    true
}

pub(super) unsafe extern "C" fn add_plugin_id(
    receiver: *const clap_preset_discovery_metadata_receiver,
    id: *const clap_universal_plugin_id,
) {
    // SAFETY: the provider passes a valid plugin ID for the length of the call.
    let id = text(unsafe { (*id).id });
    last(receiver, |preset| preset.plugin_ids.push(id));
}

pub(super) unsafe extern "C" fn set_soundpack_id(
    _: *const clap_preset_discovery_metadata_receiver,
    _: *const c_char,
) {
}

pub(super) unsafe extern "C" fn set_flags(
    receiver: *const clap_preset_discovery_metadata_receiver,
    flags: u32,
) {
    last(receiver, |preset| preset.flags = flags);
}

pub(super) unsafe extern "C" fn add_creator(
    receiver: *const clap_preset_discovery_metadata_receiver,
    creator: *const c_char,
) {
    let creator = text(creator);
    last(receiver, |preset| preset.creators.push(creator));
}

pub(super) unsafe extern "C" fn set_description(
    receiver: *const clap_preset_discovery_metadata_receiver,
    description: *const c_char,
) {
    let description = text(description);
    last(receiver, |preset| preset.description = description);
}

pub(super) unsafe extern "C" fn set_timestamps(
    _: *const clap_preset_discovery_metadata_receiver,
    _: clap_timestamp,
    _: clap_timestamp,
) {
}

pub(super) unsafe extern "C" fn add_feature(
    receiver: *const clap_preset_discovery_metadata_receiver,
    feature: *const c_char,
) {
    let feature = text(feature);
    last(receiver, |preset| preset.features.push(feature));
}

pub(super) unsafe extern "C" fn add_extra_info(
    _: *const clap_preset_discovery_metadata_receiver,
    _: *const c_char,
    _: *const c_char,
) {
}
