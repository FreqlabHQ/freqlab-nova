//! CLAP preset discovery for presets compiled into the plugin, and the preset-load extension
//! that loads them.
//!
//! The factory exposes one provider with a location of kind `PLUGIN` (no path: the
//! factory presets live in the binary), reporting each preset with its `load_key`, and,
//! when the plugin has one, a `FILE` location for the user's preset folder with its file
//! type, so hosts index user presets too. clap-wrapper reads the same factory to publish a
//! VST3 program list and AU factory presets.

use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;

use clap_sys::ext::preset_load::clap_plugin_preset_load;
use clap_sys::factory::preset_discovery::{
    CLAP_PRESET_DISCOVERY_IS_FACTORY_CONTENT, CLAP_PRESET_DISCOVERY_IS_USER_CONTENT,
    CLAP_PRESET_DISCOVERY_LOCATION_FILE, CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
    clap_preset_discovery_factory, clap_preset_discovery_filetype, clap_preset_discovery_indexer,
    clap_preset_discovery_location, clap_preset_discovery_location_kind,
    clap_preset_discovery_metadata_receiver, clap_preset_discovery_provider,
    clap_preset_discovery_provider_descriptor,
};
use clap_sys::plugin::clap_plugin;
use clap_sys::universal_plugin_id::clap_universal_plugin_id;
use clap_sys::version::CLAP_VERSION;

use super::ffi::{ffi_bool, ffi_ptr, ffi_u32, ffi_unit};
use super::{PluginInstanceState, Via};
use crate::entry::EntryRegistration;

const LOCATION_NAME: &CStr = c"Factory Presets";

/// Per-registration factory: the C struct first, so the factory pointer is the state.
#[repr(C)]
pub(crate) struct PresetFactoryState {
    factory: clap_preset_discovery_factory,
    descriptor: clap_preset_discovery_provider_descriptor,
    registration: &'static EntryRegistration,
    /// The provider's ID, which `descriptor.id` points into.
    provider_id: CString,
}

// SAFETY: the descriptor's raw pointers lead to static strings and into `provider_id`'s
// heap buffer, which the state owns and never changes; nothing else in it is a raw pointer.
unsafe impl Send for PresetFactoryState {}
// SAFETY: as above, and the state is immutable once `new` returns, so sharing it only
// shares reads.
unsafe impl Sync for PresetFactoryState {}

impl PresetFactoryState {
    pub(crate) fn new(registration: &'static EntryRegistration) -> Box<Self> {
        let presets = registration.entry().presets();
        let plugin_id = presets
            .first()
            .and_then(|preset| preset.plugin_id.to_str().ok().map(str::to_string))
            .or_else(|| {
                registration
                    .entry()
                    .user_presets()
                    .map(|user| user.plugin_id)
            })
            // With neither, the factory is never offered (`has_presets`) and the ID never
            // seen.
            .unwrap_or_default();
        // A plugin ID never holds a NUL; one that did would only cost its provider ID.
        let provider_id = CString::new(format!("{plugin_id}.factory-presets")).unwrap_or_default();
        Box::new(Self {
            factory: clap_preset_discovery_factory {
                count: Some(factory_count),
                get_descriptor: Some(factory_get_descriptor),
                create: Some(factory_create),
            },
            descriptor: clap_preset_discovery_provider_descriptor {
                clap_version: CLAP_VERSION,
                // The CString's buffer is on the heap: moving the state doesn't move it.
                id: provider_id.as_ptr(),
                name: LOCATION_NAME.as_ptr(),
                vendor: c"".as_ptr(),
            },
            registration,
            provider_id,
        })
    }

    pub(crate) fn factory_ptr(&self) -> *const c_void {
        (&raw const self.factory).cast()
    }
}

/// Whether the binary has anything for a host to index: factory presets, or a user preset
/// folder. Without either the preset discovery factory isn't offered.
pub(crate) fn has_presets(registration: &EntryRegistration) -> bool {
    let entry = registration.entry();
    !entry.presets().is_empty() || entry.user_presets().is_some()
}

/// # Safety
///
/// `factory` must be null or the pointer [`PresetFactoryState::factory_ptr`] gave the host.
unsafe fn factory_state<'a>(
    factory: *const clap_preset_discovery_factory,
) -> Option<&'a PresetFactoryState> {
    // SAFETY: per the caller, `factory` is the first field of a `repr(C)`
    // `PresetFactoryState` that the registration keeps for the life of the process.
    unsafe { factory.cast::<PresetFactoryState>().as_ref() }
}

unsafe extern "C" fn factory_count(factory: *const clap_preset_discovery_factory) -> u32 {
    ffi_u32(|| {
        // SAFETY: the host passes back the factory pointer `get_factory` handed out.
        unsafe { factory_state(factory) }
            .map_or(0, |state| u32::from(has_presets(state.registration)))
    })
}

unsafe extern "C" fn factory_get_descriptor(
    factory: *const clap_preset_discovery_factory,
    index: u32,
) -> *const clap_preset_discovery_provider_descriptor {
    ffi_ptr(|| {
        // SAFETY: the host passes back the factory pointer `get_factory` handed out.
        match unsafe { factory_state(factory) } {
            Some(state) if index == 0 && has_presets(state.registration) => {
                &raw const state.descriptor
            }
            _ => ptr::null(),
        }
    })
}

/// One provider instance per `create`; the C struct first.
#[repr(C)]
struct ProviderState {
    provider: clap_preset_discovery_provider,
    indexer: *const clap_preset_discovery_indexer,
    factory: &'static PresetFactoryState,
}

unsafe extern "C" fn factory_create(
    factory: *const clap_preset_discovery_factory,
    indexer: *const clap_preset_discovery_indexer,
    provider_id: *const c_char,
) -> *const clap_preset_discovery_provider {
    ffi_ptr(|| {
        // SAFETY: the host passes back the factory pointer `get_factory` handed out.
        let Some(state) = (unsafe { factory_state(factory) }) else {
            log::warn!("preset_discovery.create: invalid factory pointer");
            return ptr::null();
        };
        if indexer.is_null() || provider_id.is_null() {
            log::warn!("preset_discovery.create: null indexer or provider id");
            return ptr::null();
        }
        // SAFETY: checked non-null; CLAP passes a NUL-terminated id.
        if unsafe { CStr::from_ptr(provider_id) } != state.provider_id.as_c_str() {
            log::warn!("preset_discovery.create: unknown provider id");
            return ptr::null();
        }
        let provider = Box::new(ProviderState {
            provider: clap_preset_discovery_provider {
                desc: &raw const state.descriptor,
                provider_data: ptr::null_mut(),
                init: Some(provider_init),
                destroy: Some(provider_destroy),
                get_metadata: Some(provider_get_metadata),
                get_extension: Some(provider_get_extension),
            },
            indexer,
            factory: state,
        });
        // Owned by the host from here; `provider_destroy` reclaims it.
        Box::into_raw(provider).cast::<clap_preset_discovery_provider>()
    })
}

/// # Safety
///
/// `provider` must be null or a pointer `factory_create` returned that `provider_destroy`
/// has not yet been called on.
unsafe fn provider_state<'a>(
    provider: *const clap_preset_discovery_provider,
) -> Option<&'a ProviderState> {
    // SAFETY: per the caller, `provider` is the first field of a live, boxed, `repr(C)`
    // `ProviderState`.
    unsafe { provider.cast::<ProviderState>().as_ref() }
}

unsafe extern "C" fn provider_init(provider: *const clap_preset_discovery_provider) -> bool {
    ffi_bool(|| {
        // SAFETY: the host passes back the provider `factory_create` returned.
        let Some(state) = (unsafe { provider_state(provider) }) else {
            log::warn!("preset_discovery.init: invalid provider pointer");
            return false;
        };
        // SAFETY: checked non-null at `create`, and CLAP keeps the indexer valid for the
        // provider's life.
        let indexer = unsafe { &*state.indexer };
        let Some(declare_location) = indexer.declare_location else {
            log::warn!("preset_discovery.init: the indexer has no declare_location");
            return false;
        };
        let entry = state.factory.registration.entry();
        let mut declared = true;
        if !entry.presets().is_empty() {
            let location = clap_preset_discovery_location {
                flags: CLAP_PRESET_DISCOVERY_IS_FACTORY_CONTENT,
                name: LOCATION_NAME.as_ptr(),
                kind: CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
                location: ptr::null(),
            };
            // SAFETY: the host's indexer, and a location whose strings are static.
            declared &= unsafe { declare_location(state.indexer, &location) };
        }
        if let Some(user) = entry.user_presets() {
            // The strings only have to live for each call.
            let (Ok(name), Ok(path), Ok(extension)) = (
                CString::new(user.name),
                CString::new(user.path),
                CString::new(user.extension),
            ) else {
                log::warn!(
                    "preset_discovery.init: the user preset folder's name, path or extension \
                     holds a NUL byte; the folder is not declared"
                );
                return false;
            };
            if let Some(declare_filetype) = indexer.declare_filetype {
                let filetype = clap_preset_discovery_filetype {
                    name: c"Preset".as_ptr(),
                    description: ptr::null(),
                    file_extension: extension.as_ptr(),
                };
                // SAFETY: the host's indexer, and a file type whose strings outlive the
                // call.
                if !unsafe { declare_filetype(state.indexer, &filetype) } {
                    log::warn!("preset_discovery.init: the host refused the preset file type");
                    declared = false;
                }
            }
            let location = clap_preset_discovery_location {
                flags: CLAP_PRESET_DISCOVERY_IS_USER_CONTENT,
                name: name.as_ptr(),
                kind: CLAP_PRESET_DISCOVERY_LOCATION_FILE,
                location: path.as_ptr(),
            };
            // SAFETY: the host's indexer, and a location whose strings outlive the call.
            declared &= unsafe { declare_location(state.indexer, &location) };
        }
        declared
    })
}

unsafe extern "C" fn provider_destroy(provider: *const clap_preset_discovery_provider) {
    ffi_unit(|| {
        if !provider.is_null() {
            // SAFETY: `factory_create` made it with `Box::into_raw`, and CLAP destroys a
            // provider once and never uses it afterwards.
            drop(unsafe { Box::from_raw(provider.cast_mut().cast::<ProviderState>()) });
        }
    })
}

unsafe extern "C" fn provider_get_metadata(
    provider: *const clap_preset_discovery_provider,
    location_kind: clap_preset_discovery_location_kind,
    location: *const c_char,
    receiver: *const clap_preset_discovery_metadata_receiver,
) -> bool {
    ffi_bool(|| {
        // SAFETY: the host passes back the provider `factory_create` returned.
        let Some(state) = (unsafe { provider_state(provider) }) else {
            log::warn!("preset_discovery.get_metadata: invalid provider pointer");
            return false;
        };
        // SAFETY: the host's receiver for the call, or null.
        let Some(vtable) = (unsafe { receiver.as_ref() }) else {
            log::warn!("preset_discovery.get_metadata: null receiver");
            return false;
        };
        let (Some(begin), Some(add_plugin_id)) = (vtable.begin_preset, vtable.add_plugin_id) else {
            log::warn!("preset_discovery.get_metadata: the receiver lacks a required callback");
            return false;
        };
        let entry = state.factory.registration.entry();
        if location_kind == CLAP_PRESET_DISCOVERY_LOCATION_FILE {
            if location.is_null() {
                log::warn!("preset_discovery.get_metadata: a file location with no path");
                return false;
            }
            // SAFETY: checked non-null; a NUL-terminated path, valid for the call.
            let path = unsafe { CStr::from_ptr(location) }.to_string_lossy();
            let Some(info) = entry.preset_file(&path) else {
                return false;
            };
            let Some(user) = entry.user_presets() else {
                log::warn!(
                    "preset_discovery.get_metadata: a preset file with no user preset folder \
                     to say which plugin it belongs to"
                );
                return false;
            };
            let (Ok(name), Ok(plugin_id), Ok(category), Ok(description)) = (
                CString::new(info.name),
                CString::new(user.plugin_id),
                CString::new(info.category),
                CString::new(info.description),
            ) else {
                log::warn!("preset_discovery.get_metadata: {path}: metadata holds a NUL byte");
                return false;
            };
            // One user preset file holds one preset, so it has no load key: the path is
            // the location.
            //
            // SAFETY: the host's receiver for the call; every string outlives the calls.
            unsafe {
                if !begin(receiver, name.as_ptr(), ptr::null()) {
                    return true;
                }
                let id = clap_universal_plugin_id {
                    abi: c"clap".as_ptr(),
                    id: plugin_id.as_ptr(),
                };
                add_plugin_id(receiver, &id);
                if let Some(set_flags) = vtable.set_flags {
                    set_flags(receiver, CLAP_PRESET_DISCOVERY_IS_USER_CONTENT);
                }
                if !description.as_bytes().is_empty()
                    && let Some(set_description) = vtable.set_description
                {
                    set_description(receiver, description.as_ptr());
                }
                if !category.as_bytes().is_empty()
                    && let Some(add_feature) = vtable.add_feature
                {
                    add_feature(receiver, category.as_ptr());
                }
            }
            return true;
        }
        if location_kind != CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN {
            return false;
        }
        for preset in entry.presets() {
            // SAFETY: the host's receiver for the call; all strings are static and
            // NUL-terminated.
            unsafe {
                if !begin(receiver, preset.name.as_ptr(), preset.load_key.as_ptr()) {
                    break;
                }
                let id = clap_universal_plugin_id {
                    abi: c"clap".as_ptr(),
                    id: preset.plugin_id.as_ptr(),
                };
                add_plugin_id(receiver, &id);
                if let Some(set_flags) = vtable.set_flags {
                    set_flags(receiver, CLAP_PRESET_DISCOVERY_IS_FACTORY_CONTENT);
                }
                if !preset.description.is_empty()
                    && let Some(set_description) = vtable.set_description
                {
                    set_description(receiver, preset.description.as_ptr());
                }
                if !preset.creator.is_empty()
                    && let Some(add_creator) = vtable.add_creator
                {
                    add_creator(receiver, preset.creator.as_ptr());
                }
                if let Some(add_feature) = vtable.add_feature {
                    let category = Some(preset.category).filter(|category| !category.is_empty());
                    for feature in category.iter().chain(preset.tags) {
                        add_feature(receiver, feature.as_ptr());
                    }
                }
            }
        }
        true
    })
}

unsafe extern "C" fn provider_get_extension(
    _provider: *const clap_preset_discovery_provider,
    _extension_id: *const c_char,
) -> *const c_void {
    ffi_ptr(ptr::null)
}

/// CLAP preset-load: loads a preset the host found through the discovery factory above.
pub(super) static PRESET_LOAD: clap_plugin_preset_load = clap_plugin_preset_load {
    from_location: Some(preset_load_from_location),
};

/// What a host's `from_location` arguments ask the plugin to load: the file's path for a
/// file location, and the key within the location.
///
/// A null key is an empty one for a file: CLAP lets a location that holds a single preset
/// go without a key, and the provider above reports user preset files that way. Factory
/// presets all live in the one plugin location, so there the key is required.
fn preset_to_load(
    location_kind: clap_preset_discovery_location_kind,
    location: Option<&CStr>,
    load_key: Option<&CStr>,
) -> Result<(Option<String>, String), &'static str> {
    let key = load_key.map(|key| key.to_string_lossy().into_owned());
    if location_kind == CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN {
        let key = key.ok_or("a preset in the plugin needs a load key")?;
        return Ok((None, key));
    }
    let path = location.ok_or("a preset file needs its path")?;
    Ok((
        Some(path.to_string_lossy().into_owned()),
        key.unwrap_or_default(),
    ))
}

unsafe extern "C" fn preset_load_from_location(
    plugin: *const clap_plugin,
    location_kind: clap_preset_discovery_location_kind,
    location: *const c_char,
    load_key: *const c_char,
) -> bool {
    ffi_bool(|| {
        // SAFETY: `plugin` is this callback's own argument (see `from_plugin`).
        let Some((instance, extension)) = (unsafe {
            PluginInstanceState::extension(
                plugin,
                "preset_load.from_location",
                Via::MainThread,
                |runtime| runtime.preset_load.as_ref(),
            )
        }) else {
            return false;
        };
        // A preset load restores state, so it is refused where `state.load` is.
        if instance.is_current_thread_in_realtime_callback() {
            nova_log::rtwarn!("preset_load.from_location: rejected from realtime callback");
            return false;
        }
        let _log = instance.forward_log();
        // SAFETY: each is null or a NUL-terminated string from the host, valid for the call.
        let (location_text, key_text) = unsafe {
            (
                (!location.is_null()).then(|| CStr::from_ptr(location)),
                (!load_key.is_null()).then(|| CStr::from_ptr(load_key)),
            )
        };
        let host_preset_load = instance.host_state.preset_load();
        let host = host_preset_load.host();
        let report_error = |message: &str| {
            log::warn!("preset_load.from_location: {message}");
            if let Some(on_error) = host_preset_load.callback("on_error", |p| p.on_error) {
                let message = CString::new(message.replace('\0', "")).unwrap_or_default();
                // SAFETY: `[main-thread]`, like this callback; the location and key are the
                // host's own for this call, and `message` outlives it.
                unsafe { on_error(host, location_kind, location, load_key, 0, message.as_ptr()) };
            }
        };
        let (path, key) = match preset_to_load(location_kind, location_text, key_text) {
            Ok(preset) => preset,
            Err(reason) => {
                report_error(reason);
                return false;
            }
        };
        // The rescan and dirty mark a load sends wait for the guard to go, as `state.load`'s
        // rescan does: a host may answer either with a lifecycle call of its own.
        let held = HeldNotices::hold(instance);
        let Some(guard) = instance.enter_lifecycle_blocking_or_reject_reentry() else {
            report_error("rejected lifecycle re-entry");
            return false;
        };
        let loaded = extension.load_preset(path.as_deref(), &key);
        // Released before the host hears of the preset: it may answer `loaded` or
        // `on_error` with a lifecycle call of its own, which the guard would refuse.
        drop(guard);
        drop(held);
        match loaded {
            Ok(()) => {
                // Tell the host which preset is now loaded (it shows the name).
                if let Some(loaded) = host_preset_load.callback("loaded", |p| p.loaded) {
                    // SAFETY: `[main-thread]`, like this callback; the strings are the
                    // host's own, valid for this call.
                    unsafe { loaded(host, location_kind, location, load_key) };
                }
                true
            }
            Err(error) => {
                report_error(&format!("{}: {error}", path.as_deref().unwrap_or(&key)));
                false
            }
        }
    })
}

/// The rescans and dirty marks a preset load sends, held for as long as this lives
/// (`host_proxy::Holdback`) and sent when it goes, a panic included.
struct HeldNotices<'a>(&'a PluginInstanceState);

impl<'a> HeldNotices<'a> {
    fn hold(instance: &'a PluginInstanceState) -> Self {
        instance.host_params.hold_rescans();
        instance.host_state.hold_dirty();
        Self(instance)
    }
}

impl Drop for HeldNotices<'_> {
    fn drop(&mut self) {
        self.0.host_params.send_held_rescans();
        self.0.host_state.send_held_dirty();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use clap_sys::factory::preset_discovery::{
        CLAP_PRESET_DISCOVERY_LOCATION_FILE, CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
    };
    use nova_plugin_api::{
        LogConfig, PluginEntry, PluginFactory, PresetDescriptor, PresetFileInfo, UserPresetLocation,
    };

    use super::*;

    #[test]
    fn a_preset_file_loads_with_the_null_key_the_provider_reports() {
        assert_eq!(
            preset_to_load(
                CLAP_PRESET_DISCOVERY_LOCATION_FILE,
                Some(c"/presets/Warm.novapreset"),
                None
            ),
            Ok((Some("/presets/Warm.novapreset".to_string()), String::new()))
        );
    }

    #[test]
    fn a_preset_file_passes_on_a_key_the_host_does_give() {
        assert_eq!(
            preset_to_load(
                CLAP_PRESET_DISCOVERY_LOCATION_FILE,
                Some(c"/presets/Bank.novapreset"),
                Some(c"3")
            ),
            Ok((
                Some("/presets/Bank.novapreset".to_string()),
                "3".to_string()
            ))
        );
    }

    #[test]
    fn a_factory_preset_needs_its_key_and_has_no_path() {
        assert_eq!(
            preset_to_load(CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN, None, Some(c"init")),
            Ok((None, "init".to_string()))
        );
        assert!(preset_to_load(CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN, None, None).is_err());
        // A stray location string with the plugin kind is not a path.
        assert_eq!(
            preset_to_load(
                CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
                Some(c"ignored"),
                Some(c"init")
            ),
            Ok((None, "init".to_string()))
        );
    }

    #[test]
    fn a_file_location_without_a_path_is_refused() {
        assert!(preset_to_load(CLAP_PRESET_DISCOVERY_LOCATION_FILE, None, None).is_err());
    }

    /// An entry with one factory preset and a user preset folder.
    struct PresetEntry {
        user_folder_name: &'static str,
    }

    static FACTORY_PRESETS: [PresetDescriptor; 1] = [PresetDescriptor {
        plugin_id: c"dev.nova.presets",
        load_key: c"init",
        name: c"Init",
        category: c"lead",
        description: c"",
        creator: c"Nova",
        tags: &[c"Warm"],
    }];

    impl PluginEntry for PresetEntry {
        fn log_config(&'static self) -> Option<&'static LogConfig> {
            None
        }

        fn plugin_factory(&self) -> Option<&dyn PluginFactory> {
            None
        }

        fn presets(&self) -> &'static [PresetDescriptor] {
            &FACTORY_PRESETS
        }

        fn user_presets(&self) -> Option<UserPresetLocation> {
            Some(UserPresetLocation {
                plugin_id: "dev.nova.presets".to_string(),
                name: self.user_folder_name.to_string(),
                path: "/presets".to_string(),
                extension: "novapreset".to_string(),
            })
        }

        fn preset_file(&self, path: &str) -> Option<PresetFileInfo> {
            path.ends_with(".novapreset").then(|| PresetFileInfo {
                name: "Warm".to_string(),
                category: "pad".to_string(),
                description: "Slow and soft".to_string(),
            })
        }
    }

    /// What a host's indexer and metadata receiver were told, one line each.
    #[derive(Default)]
    struct HostIndex {
        lines: RefCell<Vec<String>>,
    }

    /// # Safety
    ///
    /// `text` must be null or NUL-terminated.
    unsafe fn text(text: *const c_char) -> String {
        if text.is_null() {
            return "null".to_string();
        }
        // SAFETY: non-null and NUL-terminated per the caller.
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    }

    unsafe extern "C" fn declare_filetype(
        indexer: *const clap_preset_discovery_indexer,
        filetype: *const clap_preset_discovery_filetype,
    ) -> bool {
        // SAFETY: `indexer_data` is the test's `HostIndex`; the provider passes a file
        // type with a NUL-terminated extension.
        unsafe {
            let host = &*(*indexer).indexer_data.cast::<HostIndex>();
            host.lines
                .borrow_mut()
                .push(format!("filetype {}", text((*filetype).file_extension)));
        }
        true
    }

    unsafe extern "C" fn declare_location(
        indexer: *const clap_preset_discovery_indexer,
        location: *const clap_preset_discovery_location,
    ) -> bool {
        // SAFETY: `indexer_data` is the test's `HostIndex`; the provider passes a location
        // whose strings are null or NUL-terminated.
        unsafe {
            let host = &*(*indexer).indexer_data.cast::<HostIndex>();
            host.lines.borrow_mut().push(format!(
                "location {} kind={} path={}",
                text((*location).name),
                (*location).kind,
                text((*location).location)
            ));
        }
        true
    }

    unsafe extern "C" fn begin_preset(
        receiver: *const clap_preset_discovery_metadata_receiver,
        name: *const c_char,
        load_key: *const c_char,
    ) -> bool {
        // SAFETY: `receiver_data` is the test's `HostIndex`; the provider passes strings
        // that are null or NUL-terminated.
        unsafe {
            let host = &*(*receiver).receiver_data.cast::<HostIndex>();
            host.lines
                .borrow_mut()
                .push(format!("preset {} key={}", text(name), text(load_key)));
        }
        true
    }

    unsafe extern "C" fn add_plugin_id(
        receiver: *const clap_preset_discovery_metadata_receiver,
        plugin_id: *const clap_universal_plugin_id,
    ) {
        // SAFETY: as `begin_preset`, with the provider's plugin ID.
        unsafe {
            let host = &*(*receiver).receiver_data.cast::<HostIndex>();
            host.lines
                .borrow_mut()
                .push(format!("plugin {}", text((*plugin_id).id)));
        }
    }

    unsafe extern "C" fn set_description(
        receiver: *const clap_preset_discovery_metadata_receiver,
        description: *const c_char,
    ) {
        // SAFETY: as `begin_preset`.
        unsafe {
            let host = &*(*receiver).receiver_data.cast::<HostIndex>();
            host.lines
                .borrow_mut()
                .push(format!("description {}", text(description)));
        }
    }

    unsafe extern "C" fn add_feature(
        receiver: *const clap_preset_discovery_metadata_receiver,
        feature: *const c_char,
    ) {
        // SAFETY: as `begin_preset`.
        unsafe {
            let host = &*(*receiver).receiver_data.cast::<HostIndex>();
            host.lines
                .borrow_mut()
                .push(format!("feature {}", text(feature)));
        }
    }

    /// Creates the registration's provider for a host recording into `host`, runs `init`,
    /// and hands the provider and its `init` result to `body`.
    fn with_provider(
        user_folder_name: &'static str,
        host: &HostIndex,
        body: impl FnOnce(*const clap_preset_discovery_provider, bool),
    ) {
        let registration: &'static EntryRegistration = Box::leak(Box::new(EntryRegistration::new(
            Box::leak(Box::new(PresetEntry { user_folder_name })),
        )));
        let state = Box::leak(PresetFactoryState::new(registration));
        let factory = state.factory_ptr().cast::<clap_preset_discovery_factory>();
        let indexer = clap_preset_discovery_indexer {
            clap_version: CLAP_VERSION,
            name: c"Test Indexer".as_ptr(),
            vendor: c"".as_ptr(),
            url: c"".as_ptr(),
            version: c"".as_ptr(),
            indexer_data: ptr::from_ref(host).cast_mut().cast(),
            declare_filetype: Some(declare_filetype),
            declare_location: Some(declare_location),
            declare_soundpack: None,
            get_extension: None,
        };
        // SAFETY: the factory pointer is the state's own, the indexer outlives the
        // provider, and the provider is destroyed once, after `body`.
        unsafe {
            assert_eq!(factory_count(factory), 1);
            let descriptor = &*factory_get_descriptor(factory, 0);
            assert!(factory_create(factory, &indexer, c"someone.else".as_ptr()).is_null());
            let provider = factory_create(factory, &indexer, descriptor.id);
            assert!(!provider.is_null());
            let initialized = ((*provider).init.unwrap())(provider);
            body(provider, initialized);
            ((*provider).destroy.unwrap())(provider);
        }
    }

    fn receiver(host: &HostIndex) -> clap_preset_discovery_metadata_receiver {
        clap_preset_discovery_metadata_receiver {
            receiver_data: ptr::from_ref(host).cast_mut().cast(),
            on_error: None,
            begin_preset: Some(begin_preset),
            add_plugin_id: Some(add_plugin_id),
            set_soundpack_id: None,
            set_flags: None,
            add_creator: None,
            set_description: Some(set_description),
            set_timestamps: None,
            add_feature: Some(add_feature),
            add_extra_info: None,
        }
    }

    #[test]
    fn the_provider_declares_both_locations_and_reports_their_presets() {
        let host = HostIndex::default();
        with_provider("User Presets", &host, |provider, initialized| {
            assert!(initialized);
            let receiver = receiver(&host);
            // SAFETY: a live provider, a complete receiver, and locations as the indexer
            // was given them.
            unsafe {
                let get_metadata = (*provider).get_metadata.unwrap();
                assert!(get_metadata(
                    provider,
                    CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
                    ptr::null(),
                    &receiver
                ));
                assert!(get_metadata(
                    provider,
                    CLAP_PRESET_DISCOVERY_LOCATION_FILE,
                    c"/presets/Warm.novapreset".as_ptr(),
                    &receiver
                ));
                // Not one of the plugin's files, and a file location with no path.
                assert!(!get_metadata(
                    provider,
                    CLAP_PRESET_DISCOVERY_LOCATION_FILE,
                    c"/presets/notes.txt".as_ptr(),
                    &receiver
                ));
                assert!(!get_metadata(
                    provider,
                    CLAP_PRESET_DISCOVERY_LOCATION_FILE,
                    ptr::null(),
                    &receiver
                ));
            }
        });
        assert_eq!(
            *host.lines.borrow(),
            [
                "location Factory Presets kind=1 path=null",
                "filetype novapreset",
                "location User Presets kind=0 path=/presets",
                "preset Init key=init",
                "plugin dev.nova.presets",
                "feature lead",
                "feature Warm",
                // A user preset file holds one preset: no load key, which
                // `preset_load.from_location` then takes back as null.
                "preset Warm key=null",
                "plugin dev.nova.presets",
                "description Slow and soft",
                "feature pad",
            ]
        );
    }

    #[test]
    fn a_user_folder_name_with_a_nul_fails_init_instead_of_vanishing() {
        let host = HostIndex::default();
        with_provider("User\0Presets", &host, |_, initialized| {
            assert!(!initialized);
        });
        // The factory presets were declared before the folder was found unusable.
        assert_eq!(
            *host.lines.borrow(),
            ["location Factory Presets kind=1 path=null"]
        );
    }
}
