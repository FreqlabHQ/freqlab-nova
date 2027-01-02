//! The user's own presets (the files the editor saves) mirrored as an LV2 preset bundle in
//! the user's LV2 folder, so LV2 hosts list them beside the factory presets.
//!
//! - Each mirrored preset holds its parameters' values by port symbol, for the host's
//!   controls, and names its file by a state property (`<uri>#user-preset`): restoring it
//!   has the plugin load that file, so the plugin's own data is never a stale copy.
//! - The bundle is rewritten when the plugin says its presets changed (a save or a
//!   delete) and when an instance is made; it goes when the last preset does.
//! - Only a bundle this wrote is ever touched: its manifest's first line says whose it is.

use std::path::{Path, PathBuf};

use nova_lv2_sys::names::slug;
use nova_lv2_sys::turtle::{PRESET_PREFIXES, Preset, StateValue, iri_text, state_property};
use nova_plugin_api::UserPreset;

use crate::instance::Instance;

/// The file describing the presets.
const PRESETS_FILE: &str = "presets.ttl";
/// The manifest.
const MANIFEST_FILE: &str = "manifest.ttl";

/// The state property a mirrored preset names its file by.
pub(crate) fn property(uri: &str) -> String {
    format!("{uri}#user-preset")
}

/// The user's LV2 folder, one LV2 hosts search by default: `~/.lv2` (Linux),
/// `~/Library/Audio/Plug-Ins/LV2` (macOS), `%APPDATA%\LV2` (Windows).
fn user_folder() -> Option<PathBuf> {
    if cfg!(windows) {
        return std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("LV2"));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Audio/Plug-Ins/LV2")
    } else {
        home.join(".lv2")
    })
}

/// The plugin whose presets are mirrored.
#[derive(Debug, Clone)]
pub(crate) struct Target {
    /// Its URI.
    pub(crate) uri: String,
    /// Every URI a preset applies to: the plugin's, then its layout variants'.
    pub(crate) plugins: Vec<String>,
    pub(crate) name: String,
    pub(crate) vendor: String,
}

impl Target {
    fn of(instance: &Instance) -> Self {
        let descriptor = &instance.descriptor;
        let mut plugins = vec![instance.uri.clone()];
        let variants = descriptor.lv2.map_or(&[][..], |lv2| lv2.variants);
        plugins.extend(
            variants
                .iter()
                .filter(|variant| !variant.suffix.is_empty())
                .map(|variant| format!("{}#{}", instance.uri, variant.suffix)),
        );
        Self {
            uri: instance.uri.clone(),
            plugins,
            name: descriptor.name.to_string(),
            vendor: descriptor.vendor.to_string(),
        }
    }

    /// The bundle's folder name.
    fn bundle(&self) -> String {
        format!(
            "{}-{}-user-presets.lv2",
            slug(&self.vendor),
            slug(&self.name)
        )
    }

    /// The manifest's first line, which marks the bundle as the mirror of this plugin's
    /// presets.
    fn marker(&self) -> String {
        format!(
            "# Nova user presets of <{}>, rewritten as they change.",
            self.uri
        )
    }
}

/// A user preset as the mirror lists it.
#[derive(Debug, Clone)]
pub(crate) struct Mirrored {
    pub(crate) preset: UserPreset,
    /// Its parameters' values by port symbol.
    pub(crate) ports: Vec<(String, f64)>,
}

impl Mirrored {
    /// `preset` with the values the plugin reads from its file, by the port symbols of
    /// `ports` (each parameter's ID and symbol).
    fn of(
        preset: UserPreset,
        loader: &dyn nova_plugin_api::PluginPresetLoadExtension,
        ports: &[(u32, &str)],
    ) -> Self {
        let values = loader.user_preset_values(&preset.path);
        let ports = ports
            .iter()
            .filter_map(|(id, symbol)| {
                let (_, value) = values.iter().find(|(known, _)| known == id)?;
                Some(((*symbol).to_string(), *value))
            })
            .collect();
        Self { preset, ports }
    }
}

/// What [`sync`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Synced {
    /// The bundle holds the presets (or already did).
    Written,
    /// There were no presets, and no bundle of ours is left.
    Removed,
    /// A bundle of that name that this didn't write is in the way; it is left alone.
    Foreign,
}

/// Mirrors the plugin's user presets, logging a failure. `[main-thread]`
pub(crate) fn mirror(instance: &Instance) {
    let Some(loader) = &instance.caps.preset_load else {
        return;
    };
    if loader.user_preset_folder().is_none() {
        return;
    }
    let Some(folder) = user_folder() else {
        return;
    };
    let target = Target::of(instance);
    let ports = instance.descriptor.lv2.map_or(&[][..], |lv2| lv2.ports);
    let presets: Vec<Mirrored> = loader
        .user_presets()
        .into_iter()
        .map(|preset| Mirrored::of(preset, loader.as_ref(), ports))
        .collect();
    match sync(&folder, &target, &presets) {
        Ok(Synced::Foreign) => log::warn!(
            "lv2: {} isn't Nova's; the user presets aren't mirrored there",
            folder.join(target.bundle()).display()
        ),
        Ok(_) => {}
        Err(error) => log::warn!("lv2: the user presets weren't mirrored: {error}"),
    }
}

/// Makes the bundle in `folder` hold `presets`: written when they changed, removed when
/// there are none. A bundle of that name this didn't write is left as it is.
///
/// # Errors
///
/// When the bundle can't be read, written or removed.
pub(crate) fn sync(
    folder: &Path,
    target: &Target,
    presets: &[Mirrored],
) -> std::io::Result<Synced> {
    let bundle = folder.join(target.bundle());
    let manifest_path = bundle.join(MANIFEST_FILE);
    let marker = target.marker();
    let manifest = match std::fs::read_to_string(&manifest_path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let ours = match &manifest {
        Some(text) => text.lines().next() == Some(marker.as_str()),
        // A folder without a manifest is ours only when it is empty (one this emptied).
        None => !bundle.exists() || std::fs::read_dir(&bundle)?.next().is_none(),
    };
    if !ours {
        return Ok(Synced::Foreign);
    }
    let (entries, mut descriptions) = describe(target, presets);
    if entries.is_empty() {
        for file in [MANIFEST_FILE, PRESETS_FILE] {
            match std::fs::remove_file(bundle.join(file)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        // Only an empty folder goes: anything the user put there stays.
        let _ = std::fs::remove_dir(&bundle);
        return Ok(Synced::Removed);
    }
    let manifest_text = format!(
        "{marker}\n@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n\
         @prefix pset: <http://lv2plug.in/ns/ext/presets#> .\n\
         @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\n{}\n",
        entries.join("\n\n")
    );
    descriptions.push(state_property(&property(&target.uri), "User preset file"));
    let presets_text = format!("{PRESET_PREFIXES}\n{}\n", descriptions.join("\n\n"));
    std::fs::create_dir_all(&bundle)?;
    let presets_path = bundle.join(PRESETS_FILE);
    if std::fs::read_to_string(&presets_path).ok().as_deref() != Some(presets_text.as_str()) {
        nova_files::write_atomically(&presets_path, presets_text.as_bytes())?;
    }
    if manifest.as_deref() != Some(manifest_text.as_str()) {
        nova_files::write_atomically(&manifest_path, manifest_text.as_bytes())?;
    }
    Ok(Synced::Written)
}

/// Each preset's manifest entry and description. A preset is named by its file, which
/// is unique in the user's folder.
fn describe(target: &Target, presets: &[Mirrored]) -> (Vec<String>, Vec<String>) {
    let key = property(&target.uri);
    presets
        .iter()
        .filter_map(|Mirrored { preset, ports }| {
            let file = preset.path.file_name()?.to_str()?;
            let stem = preset.path.file_stem()?.to_str()?;
            let uri = format!("{}#user-{}", target.uri, iri_text(stem));
            let state = [(key.clone(), StateValue::Text(file))];
            let described = Preset {
                uri: &uri,
                plugins: &target.plugins,
                label: &preset.name,
                bank: None,
                comment: "",
                ports,
                state: &state,
            };
            Some((
                described.manifest_entry(PRESETS_FILE),
                described.description(),
            ))
        })
        .unzip()
}

#[cfg(test)]
mod tests {
    use nova_files::PrivateTempDir;

    use super::*;

    fn target() -> Target {
        Target {
            uri: "urn:nova:test:amp".into(),
            plugins: vec!["urn:nova:test:amp".into(), "urn:nova:test:amp#mono".into()],
            name: "Test Amp".into(),
            vendor: "Nova Tests".into(),
        }
    }

    fn preset(name: &str) -> Mirrored {
        Mirrored {
            preset: UserPreset {
                name: name.into(),
                path: PathBuf::from(format!("/presets/{name}.novapreset")),
            },
            ports: vec![("gain".into(), -9.0)],
        }
    }

    #[test]
    fn the_mirror_follows_saves_and_deletes_and_goes_with_the_last_preset() {
        let dir = PrivateTempDir::new("nova-lv2-user-presets").unwrap();
        let bundle = dir.path().join("nova-tests-test-amp-user-presets.lv2");
        let read = |file: &str| std::fs::read_to_string(bundle.join(file)).unwrap();

        let synced = sync(dir.path(), &target(), &[preset("Warm Pad")]).unwrap();
        assert_eq!(synced, Synced::Written);
        let manifest = read(MANIFEST_FILE);
        assert!(manifest.starts_with("# Nova user presets of <urn:nova:test:amp>"));
        assert!(manifest.contains("<urn:nova:test:amp#user-Warm%20Pad>"));
        assert!(manifest.contains("lv2:appliesTo <urn:nova:test:amp> , <urn:nova:test:amp#mono>"));
        let presets = read(PRESETS_FILE);
        assert!(presets.contains("<urn:nova:test:amp#user-preset> \"Warm Pad.novapreset\""));
        assert!(presets.contains("lv2:symbol \"gain\" ;\n        pset:value -9.0"));

        sync(
            dir.path(),
            &target(),
            &[preset("Warm Pad"), preset("Bright")],
        )
        .unwrap();
        assert!(read(MANIFEST_FILE).contains("rdfs:label \"Bright\""));
        sync(dir.path(), &target(), &[preset("Bright")]).unwrap();
        assert!(!read(PRESETS_FILE).contains("Warm Pad"));

        assert_eq!(sync(dir.path(), &target(), &[]).unwrap(), Synced::Removed);
        assert!(!bundle.exists());
        assert_eq!(sync(dir.path(), &target(), &[]).unwrap(), Synced::Removed);
    }

    #[test]
    fn a_bundle_of_the_same_name_the_mirror_didnt_write_is_left_alone() {
        let dir = PrivateTempDir::new("nova-lv2-user-presets-foreign").unwrap();
        let bundle = dir.path().join("nova-tests-test-amp-user-presets.lv2");
        std::fs::create_dir_all(&bundle).unwrap();
        let theirs = "@prefix lv2: <http://lv2plug.in/ns/lv2core#> .\n";
        std::fs::write(bundle.join(MANIFEST_FILE), theirs).unwrap();
        for presets in [&[preset("Mine")][..], &[]] {
            assert_eq!(
                sync(dir.path(), &target(), presets).unwrap(),
                Synced::Foreign
            );
            assert_eq!(
                std::fs::read_to_string(bundle.join(MANIFEST_FILE)).unwrap(),
                theirs
            );
        }
        // Another plugin's mirror is another plugin's.
        let other = Target {
            uri: "urn:nova:test:other".into(),
            ..target()
        };
        std::fs::write(
            bundle.join(MANIFEST_FILE),
            format!("{}\n", target().marker()),
        )
        .unwrap();
        assert_eq!(
            sync(dir.path(), &other, &[preset("Mine")]).unwrap(),
            Synced::Foreign
        );
        // A folder holding something else, with no manifest, isn't the mirror's either.
        std::fs::remove_file(bundle.join(MANIFEST_FILE)).unwrap();
        std::fs::write(bundle.join("notes.txt"), "keep").unwrap();
        assert_eq!(sync(dir.path(), &target(), &[]).unwrap(), Synced::Foreign);
        assert!(bundle.join("notes.txt").exists());
    }
}
