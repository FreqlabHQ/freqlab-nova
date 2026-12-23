//! Plugin state save and load, and CLAP preset discovery and loading.

use super::*;

impl ClapTestHost {
    /// The plugin's state, as CLAP `state.save` writes it.
    ///
    /// # Panics
    ///
    /// When the plugin has no state extension, or it lacks `save` or the save fails.
    pub fn save_state(&self) -> Vec<u8> {
        let state = self
            .extension::<clap_plugin_state>(CLAP_EXT_STATE)
            .expect("state extension");
        let mut bytes = Vec::new();
        let stream = clap_ostream {
            ctx: &mut bytes as *mut Vec<u8> as *mut c_void,
            write: Some(ostream_write),
        };
        assert!(
            // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
            unsafe { (state.save.unwrap())(self.plugin, &stream) },
            "state.save failed"
        );
        bytes
    }

    /// Loads `bytes` through CLAP `state.load`. Returns whether the plugin accepted the state.
    ///
    /// # Panics
    ///
    /// When the plugin has no state extension, or it lacks `load`.
    pub fn load_state(&self, bytes: &[u8]) -> bool {
        let state = self
            .extension::<clap_plugin_state>(CLAP_EXT_STATE)
            .expect("state extension");
        let mut cursor = ReadCursor {
            bytes: bytes.to_vec(),
            position: 0,
        };
        let stream = clap_istream {
            ctx: &mut cursor as *mut ReadCursor as *mut c_void,
            read: Some(istream_read),
        };
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        unsafe { (state.load.unwrap())(self.plugin, &stream) }
    }

    /// Runs CLAP preset discovery through the entry's factory, as a host's indexer does,
    /// crawling a folder location one file at a time. Returns the declared locations
    /// `(kind, flags, path)` and the presets; both empty without a preset discovery factory.
    ///
    /// # Panics
    ///
    /// When the factory or a provider lacks a function it is called through, a provider
    /// can't be created or refuses `init`, or `get_metadata` fails for a location that is
    /// one file or the plugin itself (files in a crawled folder may be refused).
    pub fn discover_presets(&self) -> (Vec<DiscoveredLocation>, Vec<DiscoveredPreset>) {
        use clap_sys::factory::preset_discovery::{
            CLAP_PRESET_DISCOVERY_FACTORY_ID, clap_preset_discovery_factory,
            clap_preset_discovery_indexer, clap_preset_discovery_metadata_receiver,
        };
        let factory =
            // SAFETY: main thread; the factory and what it returns are valid until `drop`
            // deinits the entry.
            unsafe { (self.entry.get_factory.unwrap())(CLAP_PRESET_DISCOVERY_FACTORY_ID.as_ptr()) }
                as *const clap_preset_discovery_factory;
        let mut found = Discovery::default();
        if factory.is_null() {
            return (found.locations, found.presets);
        }
        // SAFETY: not null (checked above), and valid while the entry is initialized.
        let factory = unsafe { &*factory };
        // SAFETY: main thread; the factory and what it returns are valid until `drop` deinits
        // the entry.
        let count = unsafe { (factory.count.unwrap())(factory) };
        for index in 0..count {
            // SAFETY: `index` is below `count`, for which the factory returns a valid
            // descriptor.
            let descriptor = unsafe { &*(factory.get_descriptor.unwrap())(factory, index) };
            let indexer = clap_preset_discovery_indexer {
                clap_version: CLAP_VERSION,
                name: HOST_NAME.as_ptr(),
                vendor: c"".as_ptr(),
                url: c"".as_ptr(),
                version: c"1".as_ptr(),
                indexer_data: &mut found as *mut Discovery as *mut c_void,
                declare_filetype: Some(discovery::declare_filetype),
                declare_location: Some(discovery::declare_location),
                declare_soundpack: Some(discovery::declare_soundpack),
                get_extension: Some(discovery::indexer_extension),
            };
            // This provider's own locations: the ones declared from here on.
            let first_location = found.locations.len();
            // SAFETY: main thread; the factory and what it returns are valid until `drop` deinits
            // the entry.
            let provider = unsafe { (factory.create.unwrap())(factory, &indexer, descriptor.id) };
            assert!(!provider.is_null(), "provider created");
            // SAFETY: not null (asserted above); valid until its `destroy` below.
            let provider = unsafe { &*provider };
            assert!(
                // SAFETY: main thread; the factory and what it returns are valid until `drop`
                // deinits the entry.
                unsafe { (provider.init.unwrap())(provider) },
                "provider init"
            );
            let locations: Vec<(u32, Option<String>)> = found.locations[first_location..]
                .iter()
                .map(|(kind, _, path)| (*kind, path.clone()))
                .collect();
            // A FILE location is a folder to crawl or one file: one get_metadata call per
            // file. A folder that doesn't exist yet has none.
            let mut targets: Vec<(u32, Option<String>, bool)> = Vec::new();
            for (kind, path) in locations {
                match path.as_deref().map(std::path::Path::new) {
                    Some(folder) if folder.is_dir() => {
                        let mut files: Vec<_> = std::fs::read_dir(folder)
                            .into_iter()
                            .flatten()
                            .flatten()
                            .map(|entry| entry.path())
                            .filter(|file| file.is_file())
                            .collect();
                        files.sort();
                        for file in files {
                            targets.push((kind, Some(file.display().to_string()), false));
                        }
                    }
                    Some(file) if file.is_file() => targets.push((kind, path.clone(), true)),
                    Some(_) => {}
                    None => targets.push((kind, None, true)),
                }
            }
            for (kind, path, must_succeed) in targets {
                let c_path = path.as_deref().map(|p| CString::new(p).unwrap());
                found.error = None;
                let receiver = clap_preset_discovery_metadata_receiver {
                    receiver_data: &mut found as *mut Discovery as *mut c_void,
                    on_error: Some(discovery::on_error),
                    begin_preset: Some(discovery::begin_preset),
                    add_plugin_id: Some(discovery::add_plugin_id),
                    set_soundpack_id: Some(discovery::set_soundpack_id),
                    set_flags: Some(discovery::set_flags),
                    add_creator: Some(discovery::add_creator),
                    set_description: Some(discovery::set_description),
                    set_timestamps: Some(discovery::set_timestamps),
                    add_feature: Some(discovery::add_feature),
                    add_extra_info: Some(discovery::add_extra_info),
                };
                let location = c_path.as_ref().map_or(ptr::null(), |p| p.as_ptr());
                // SAFETY: main thread, plugin valid until `drop`; the pointers passed
                // outlive the call.
                let ok = unsafe {
                    (provider.get_metadata.unwrap())(provider, kind, location, &receiver)
                };
                // Files in a crawled folder may be someone else's; the plugin may refuse them.
                assert!(
                    ok || !must_succeed,
                    "get_metadata failed for {path:?}: {}",
                    found.error.as_deref().unwrap_or("no error reported")
                );
            }
            // SAFETY: main thread; the factory and what it returns are valid until `drop` deinits
            // the entry.
            unsafe { (provider.destroy.unwrap())(provider) };
        }
        (found.locations, found.presets)
    }

    /// Loads a preset from the plugin (location kind PLUGIN) through CLAP preset-load.
    /// Returns whether the plugin loaded it; false without the extension.
    ///
    /// # Panics
    ///
    /// When `load_key` holds a NUL, or the extension lacks `from_location`.
    pub fn load_preset(&self, load_key: &str) -> bool {
        use clap_sys::ext::preset_load::{CLAP_EXT_PRESET_LOAD, clap_plugin_preset_load};
        use clap_sys::factory::preset_discovery::CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN;
        let Some(preset_load) = self.extension::<clap_plugin_preset_load>(CLAP_EXT_PRESET_LOAD)
        else {
            return false;
        };
        let key = CString::new(load_key).unwrap();
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        unsafe {
            (preset_load.from_location.unwrap())(
                self.plugin,
                CLAP_PRESET_DISCOVERY_LOCATION_PLUGIN,
                ptr::null(),
                key.as_ptr(),
            )
        }
    }

    /// Loads a preset file through CLAP preset-load with a FILE location, as a host's
    /// preset browser does for presets it found on disk. Returns whether the plugin loaded
    /// it; false without the extension.
    ///
    /// # Panics
    ///
    /// When `path` holds a NUL, or the extension lacks `from_location`.
    pub fn load_preset_file(&self, path: &str) -> bool {
        use clap_sys::ext::preset_load::{CLAP_EXT_PRESET_LOAD, clap_plugin_preset_load};
        use clap_sys::factory::preset_discovery::CLAP_PRESET_DISCOVERY_LOCATION_FILE;
        let Some(preset_load) = self.extension::<clap_plugin_preset_load>(CLAP_EXT_PRESET_LOAD)
        else {
            return false;
        };
        let location = CString::new(path).unwrap();
        let key = CString::new("").unwrap();
        // SAFETY: main thread, plugin valid until `drop`; the pointers passed outlive the call.
        unsafe {
            (preset_load.from_location.unwrap())(
                self.plugin,
                CLAP_PRESET_DISCOVERY_LOCATION_FILE,
                location.as_ptr(),
                key.as_ptr(),
            )
        }
    }
}
