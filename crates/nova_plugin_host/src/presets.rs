//! Presets: CLAP preset discovery (listing a plugin's presets without instantiating it)
//! and preset-load.

use std::ffi::{CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr;

use clap_sys::factory::preset_discovery::{
    CLAP_PRESET_DISCOVERY_FACTORY_ID, CLAP_PRESET_DISCOVERY_FACTORY_ID_COMPAT,
    CLAP_PRESET_DISCOVERY_LOCATION_FILE, CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
    clap_preset_discovery_factory, clap_preset_discovery_filetype, clap_preset_discovery_indexer,
    clap_preset_discovery_location, clap_preset_discovery_metadata_receiver,
    clap_preset_discovery_soundpack,
};
use clap_sys::timestamp::clap_timestamp;
use clap_sys::universal_plugin_id::clap_universal_plugin_id;
use clap_sys::version::CLAP_VERSION;

use crate::library::ClapLibrary;
use crate::strings::text;

/// Where a preset lives.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum PresetLocation {
    /// Inside the plugin (factory presets); the load key names the preset.
    Plugin,
    /// A file (or a folder of files) on disk.
    File(PathBuf),
}

impl PresetLocation {
    pub(crate) fn from_clap(kind: u32, location: *const c_char) -> Self {
        if kind == CLAP_PRESET_DISCOVERY_LOCATION_FILE && !location.is_null() {
            Self::File(PathBuf::from(text(location)))
        } else {
            Self::Plugin
        }
    }

    pub(crate) fn kind(&self) -> u32 {
        match self {
            Self::Plugin => CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
            Self::File(_) => CLAP_PRESET_DISCOVERY_LOCATION_FILE,
        }
    }
}

/// A preset a plugin's preset provider reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preset {
    /// Display name.
    pub name: String,
    /// Where it is: a file, or inside the plugin.
    pub location: PresetLocation,
    /// Names the preset within its location (empty for a file holding one preset).
    pub load_key: String,
    /// IDs of the plugins that can load it.
    pub plugin_ids: Vec<String>,
    /// `CLAP_PRESET_DISCOVERY_IS_*` flags (factory, user, demo, favourite).
    pub flags: u32,
    /// Who made it.
    pub creators: Vec<String>,
    /// Free-text description; empty when none was given.
    pub description: String,
    /// Feature strings (CLAP's plugin-feature words: `bass`, `pad`...).
    pub features: Vec<String>,
    /// The ID of the soundpack it belongs to, if any.
    pub soundpack: Option<String>,
}

/// A place a provider said its presets are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredLocation {
    /// Display name for the location.
    pub name: String,
    /// The file or directory, or the plugin itself.
    pub location: PresetLocation,
    /// `CLAP_PRESET_DISCOVERY_IS_*` flags for the presets there (factory, user...).
    pub flags: u32,
}

/// Everything a file's preset providers reported.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PresetDiscovery {
    /// The locations the providers declared.
    pub locations: Vec<DeclaredLocation>,
    /// File extensions the providers read (without the dot).
    pub file_extensions: Vec<String>,
    /// The presets found in those locations.
    pub presets: Vec<Preset>,
    /// `(location, message)` of errors the providers reported.
    pub errors: Vec<(PresetLocation, String)>,
}

#[derive(Default)]
struct Collector {
    found: PresetDiscovery,
    /// The location `get_metadata` is reading, for the presets it reports.
    current: Option<PresetLocation>,
    /// The file types the provider being asked declared (its locations are crawled for
    /// these, not for another provider's).
    provider_extensions: Vec<String>,
}

fn with<R>(data: *mut c_void, f: impl FnOnce(&mut Collector) -> R) -> Option<R> {
    // SAFETY: the data pointer is the Collector `discover_presets` made, alive during the
    // provider calls.
    unsafe { (data as *mut Collector).as_mut() }.map(f)
}

fn last(receiver: *const clap_preset_discovery_metadata_receiver, f: impl FnOnce(&mut Preset)) {
    // SAFETY: the receiver this module built.
    let Some(receiver) = (unsafe { receiver.as_ref() }) else {
        return;
    };
    with(receiver.receiver_data, |collector| {
        if let Some(preset) = collector.found.presets.last_mut() {
            f(preset);
        }
    });
}

unsafe extern "C" fn declare_filetype(
    indexer: *const clap_preset_discovery_indexer,
    filetype: *const clap_preset_discovery_filetype,
) -> bool {
    // SAFETY: valid pointers from the provider.
    let (Some(indexer), Some(filetype)) =
        (unsafe { indexer.as_ref() }, unsafe { filetype.as_ref() })
    else {
        return false;
    };
    let extension = text(filetype.file_extension);
    with(indexer.indexer_data, |collector| {
        if extension.is_empty() {
            return;
        }
        if !collector.provider_extensions.contains(&extension) {
            collector.provider_extensions.push(extension.clone());
        }
        if !collector.found.file_extensions.contains(&extension) {
            collector.found.file_extensions.push(extension);
        }
    });
    true
}

unsafe extern "C" fn declare_location(
    indexer: *const clap_preset_discovery_indexer,
    location: *const clap_preset_discovery_location,
) -> bool {
    // SAFETY: valid pointers from the provider.
    let (Some(indexer), Some(location)) =
        (unsafe { indexer.as_ref() }, unsafe { location.as_ref() })
    else {
        return false;
    };
    let declared = DeclaredLocation {
        name: text(location.name),
        location: PresetLocation::from_clap(location.kind, location.location),
        flags: location.flags,
    };
    with(indexer.indexer_data, |collector| {
        collector.found.locations.push(declared)
    });
    true
}

unsafe extern "C" fn declare_soundpack(
    _: *const clap_preset_discovery_indexer,
    _: *const clap_preset_discovery_soundpack,
) -> bool {
    true
}

unsafe extern "C" fn indexer_extension(
    _: *const clap_preset_discovery_indexer,
    _: *const c_char,
) -> *const c_void {
    ptr::null()
}

unsafe extern "C" fn on_error(
    receiver: *const clap_preset_discovery_metadata_receiver,
    _os_error: i32,
    message: *const c_char,
) {
    let message = text(message);
    // SAFETY: the receiver this module built.
    if let Some(receiver) = unsafe { receiver.as_ref() } {
        with(receiver.receiver_data, |collector| {
            let location = collector.current.clone().unwrap_or(PresetLocation::Plugin);
            collector.found.errors.push((location, message));
        });
    }
}

unsafe extern "C" fn begin_preset(
    receiver: *const clap_preset_discovery_metadata_receiver,
    name: *const c_char,
    load_key: *const c_char,
) -> bool {
    // SAFETY: the receiver this module built.
    let Some(receiver) = (unsafe { receiver.as_ref() }) else {
        return false;
    };
    let (name, load_key) = (text(name), text(load_key));
    with(receiver.receiver_data, |collector| {
        let location = collector.current.clone().unwrap_or(PresetLocation::Plugin);
        collector.found.presets.push(Preset {
            name,
            location,
            load_key,
            plugin_ids: Vec::new(),
            flags: 0,
            creators: Vec::new(),
            description: String::new(),
            features: Vec::new(),
            soundpack: None,
        });
    })
    .is_some()
}

unsafe extern "C" fn add_plugin_id(
    receiver: *const clap_preset_discovery_metadata_receiver,
    id: *const clap_universal_plugin_id,
) {
    // SAFETY: a valid ID from the provider.
    if let Some(id) = unsafe { id.as_ref() } {
        let id = text(id.id);
        last(receiver, |preset| preset.plugin_ids.push(id));
    }
}

unsafe extern "C" fn set_soundpack_id(
    receiver: *const clap_preset_discovery_metadata_receiver,
    id: *const c_char,
) {
    let id = text(id);
    last(receiver, |preset| preset.soundpack = Some(id));
}

unsafe extern "C" fn set_flags(
    receiver: *const clap_preset_discovery_metadata_receiver,
    flags: u32,
) {
    last(receiver, |preset| preset.flags = flags);
}

unsafe extern "C" fn add_creator(
    receiver: *const clap_preset_discovery_metadata_receiver,
    creator: *const c_char,
) {
    let creator = text(creator);
    last(receiver, |preset| preset.creators.push(creator));
}

unsafe extern "C" fn set_description(
    receiver: *const clap_preset_discovery_metadata_receiver,
    description: *const c_char,
) {
    let description = text(description);
    last(receiver, |preset| preset.description = description);
}

unsafe extern "C" fn set_timestamps(
    _: *const clap_preset_discovery_metadata_receiver,
    _: clap_timestamp,
    _: clap_timestamp,
) {
}

unsafe extern "C" fn add_feature(
    receiver: *const clap_preset_discovery_metadata_receiver,
    feature: *const c_char,
) {
    let feature = text(feature);
    last(receiver, |preset| preset.features.push(feature));
}

unsafe extern "C" fn add_extra_info(
    _: *const clap_preset_discovery_metadata_receiver,
    _: *const c_char,
    _: *const c_char,
) {
}

/// Preset files listed for one declared location at most, and folder entries looked at
/// to find them: a provider may declare any folder (the whole disk, even), and the crawl
/// runs on the caller's thread.
const MAX_PRESET_FILES: usize = 10_000;
const MAX_CRAWLED_ENTRIES: usize = 100_000;

/// A crawl's budget: the files found and the entries still allowed.
struct Crawl {
    files: Vec<PathBuf>,
    entries_left: usize,
}

impl Crawl {
    /// The files under a declared FILE location, within the limits.
    fn of(path: &Path, extensions: &[String]) -> Vec<PathBuf> {
        let mut crawl = Self {
            files: Vec::new(),
            entries_left: MAX_CRAWLED_ENTRIES,
        };
        files_in(path, extensions, &mut crawl, 0);
        crawl.files
    }

    fn is_spent(&self) -> bool {
        self.files.len() >= MAX_PRESET_FILES || self.entries_left == 0
    }
}

/// Files under a declared FILE location, as hosts crawl it: the file itself, or a
/// folder's files (recursively) with one of the declared extensions (any, if none were
/// declared).
fn files_in(path: &Path, extensions: &[String], crawl: &mut Crawl, depth: usize) {
    if path.is_file() {
        crawl.files.push(path.to_path_buf());
        return;
    }
    if depth > 8 || crawl.is_spent() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .take(crawl.entries_left)
        .map(|entry| entry.path())
        .collect();
    crawl.entries_left -= paths.len();
    paths.sort();
    for entry in paths {
        if crawl.is_spent() {
            return;
        }
        if entry.is_dir() {
            files_in(&entry, extensions, crawl, depth + 1);
        } else if extensions.is_empty()
            || entry.extension().is_some_and(|ext| {
                extensions
                    .iter()
                    .any(|wanted| ext.eq_ignore_ascii_case(wanted.as_str()))
            })
        {
            crawl.files.push(entry);
        }
    }
}

impl ClapLibrary {
    /// Lists the presets of every preset provider in this file (CLAP preset discovery),
    /// without creating a plugin. Providers that fail to start are skipped.
    pub fn discover_presets(&self) -> PresetDiscovery {
        let mut collector = Collector::default();
        let Some(factory) = self
            .raw_factory(CLAP_PRESET_DISCOVERY_FACTORY_ID)
            .or_else(|| self.raw_factory(CLAP_PRESET_DISCOVERY_FACTORY_ID_COMPAT))
        else {
            return collector.found;
        };
        // SAFETY: the factory this ID names, static for the library's life.
        let factory = unsafe { &*(factory as *const clap_preset_discovery_factory) };
        let (Some(count), Some(get_descriptor), Some(create)) =
            (factory.count, factory.get_descriptor, factory.create)
        else {
            return collector.found;
        };
        // SAFETY: `factory` is the preset-discovery factory of the library this instance keeps
        // loaded.
        let count = unsafe { count(factory) };
        for index in 0..count {
            // SAFETY: index < count.
            let Some(descriptor) = (unsafe { get_descriptor(factory, index).as_ref() }) else {
                continue;
            };
            let indexer = clap_preset_discovery_indexer {
                clap_version: CLAP_VERSION,
                name: c"Nova Host".as_ptr(),
                vendor: c"Freqlab".as_ptr(),
                url: c"".as_ptr(),
                version: c"1".as_ptr(),
                indexer_data: &mut collector as *mut Collector as *mut c_void,
                declare_filetype: Some(declare_filetype),
                declare_location: Some(declare_location),
                declare_soundpack: Some(declare_soundpack),
                get_extension: Some(indexer_extension),
            };
            let first = collector.found.locations.len();
            collector.provider_extensions.clear();
            // SAFETY: a valid factory, indexer and provider ID; the indexer outlives the
            // provider (destroyed below).
            let provider = unsafe { create(factory, &indexer, descriptor.id) };
            // SAFETY: a non-null provider from `create` stays valid until its `destroy`, called at
            // the end of this iteration.
            let Some(provider) = (unsafe { provider.as_ref() }) else {
                continue;
            };
            // SAFETY: the provider is valid until `destroy` below; `init` is its first call, on the
            // main thread.
            let started = provider.init.is_some_and(|init| unsafe { init(provider) });
            if started && let Some(get_metadata) = provider.get_metadata {
                let locations: Vec<PresetLocation> = collector.found.locations[first..]
                    .iter()
                    .map(|declared| declared.location.clone())
                    .collect();
                // This provider's file types only, not those of the providers before it.
                let extensions = collector.provider_extensions.clone();
                for location in locations {
                    let targets: Vec<PresetLocation> = match &location {
                        PresetLocation::Plugin => vec![PresetLocation::Plugin],
                        PresetLocation::File(path) => Crawl::of(path, &extensions)
                            .into_iter()
                            .map(PresetLocation::File)
                            .collect(),
                    };
                    for target in targets {
                        let path = match &target {
                            PresetLocation::File(path) => {
                                CString::new(path.to_string_lossy().as_bytes()).ok()
                            }
                            PresetLocation::Plugin => None,
                        };
                        if matches!(target, PresetLocation::File(_)) && path.is_none() {
                            continue;
                        }
                        collector.current = Some(target.clone());
                        let receiver = clap_preset_discovery_metadata_receiver {
                            receiver_data: &mut collector as *mut Collector as *mut c_void,
                            on_error: Some(on_error),
                            begin_preset: Some(begin_preset),
                            add_plugin_id: Some(add_plugin_id),
                            set_soundpack_id: Some(set_soundpack_id),
                            set_flags: Some(set_flags),
                            add_creator: Some(add_creator),
                            set_description: Some(set_description),
                            set_timestamps: Some(set_timestamps),
                            add_feature: Some(add_feature),
                            add_extra_info: Some(add_extra_info),
                        };
                        let location = path.as_ref().map_or(ptr::null(), |p| p.as_ptr());
                        // SAFETY: an initialised provider; the receiver and path outlive it.
                        unsafe { get_metadata(provider, target.kind(), location, &receiver) };
                        collector.current = None;
                    }
                }
            }
            if let Some(destroy) = provider.destroy {
                // SAFETY: created above, not used after.
                unsafe { destroy(provider) };
            }
        }
        collector.found
    }
}

pub(crate) fn location_text(location: &PresetLocation) -> Option<CString> {
    match location {
        PresetLocation::Plugin => None,
        PresetLocation::File(path) => CString::new(path.to_string_lossy().as_bytes()).ok(),
    }
}

/// The pointer of an optional CString, or null.
pub(crate) fn optional_ptr(text: &Option<CString>) -> *const c_char {
    text.as_ref().map_or(ptr::null(), |text| text.as_ptr())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crawl_stops_at_its_limits_and_keeps_to_the_declared_file_types() {
        let dir = std::env::temp_dir().join(format!("nova-preset-crawl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bank/deeper")).unwrap();
        for name in [
            "a.preset",
            "bank/b.PRESET",
            "bank/deeper/c.preset",
            "bank/notes.txt",
        ] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let found = Crawl::of(&dir, &["preset".to_owned()]);
        assert_eq!(found.len(), 3);
        assert_eq!(
            Crawl::of(&dir, &[]).len(),
            4,
            "no declared type: every file"
        );
        assert_eq!(
            Crawl::of(&dir.join("bank/notes.txt"), &["preset".to_owned()]).len(),
            1
        );

        let mut crawl = Crawl {
            files: Vec::new(),
            entries_left: 2,
        };
        files_in(&dir, &[], &mut crawl, 0);
        assert!(crawl.files.len() <= 2, "{:?}", crawl.files);
        assert_eq!(crawl.entries_left, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
