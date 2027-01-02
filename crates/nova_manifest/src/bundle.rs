//! Several plugins from one crate, in one bundle per format.
//!
//! A crate's `plugin.toml` either describes one plugin (`[plugin]`, the usual form) or
//! lists a bundle of plugins (`[bundle]`), each in a directory of its own next to it with
//! the usual single-plugin files:
//!
//! ```toml
//! # src-plugin/plugin.toml
//! schema = 1
//!
//! [bundle]
//! name = "Nova Pair"             # Nova Pair.clap / .vst3 / .component / .aaxplugin
//! id = "com.you.nova-pair"       # the bundles' identifier (CFBundleIdentifier)
//! plugins = ["trim", "balance"]  # src-plugin/trim/plugin.toml, src-plugin/balance/plugin.toml
//! description = "Two small utilities"   # optional
//! copyright = "Copyright 2026 You"      # optional
//! ```
//!
//! Each name is a directory holding that plugin's `plugin.toml`, `params.lock` and
//! `presets/`, and the name of its generated module (`nova_generated::trim`). The plugins
//! share one library, so one CLAP, VST3, AU and AAX bundle lists them all: they must agree
//! on what those bundles carry once (vendor, formats, AU manufacturer, AAX manufacturer).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::{Error, NOVA_MANIFEST_FILE, NovaManifest, PluginManifest, Result, invalid};

/// `[bundle]`: the plugins one crate builds.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleSection {
    /// The bundles' file name (`<name>.clap`, `<name>.vst3`, ...).
    pub name: String,
    /// The bundles' identifier, reverse-DNS (`com.you.pair`): ASCII letters, digits and `-`
    /// in dot-separated parts, as a plugin's own `id`.
    pub id: String,
    /// The plugins, in the order hosts list them: each a directory next to this file and
    /// the name of its generated module.
    pub plugins: Vec<String>,
    /// What the bundle is, for the bundle metadata; the bundle's name when empty.
    #[serde(default)]
    pub description: String,
    /// The bundles' copyright line; the first plugin's when absent.
    #[serde(default)]
    pub copyright: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleFile {
    schema: u32,
    bundle: BundleSection,
    #[serde(default)]
    resources: crate::ResourcesSection,
}

/// One plugin of a bundle.
#[derive(Debug, Clone)]
pub struct BundleMember {
    /// Its directory and generated module name (`trim`).
    pub name: String,
    /// The directory holding its `plugin.toml`.
    pub dir: PathBuf,
    /// Its own `plugin.toml`, parsed and validated as a single plugin.
    pub manifest: NovaManifest,
}

/// A crate's `plugin.toml`: one plugin, or a bundle of several.
#[derive(Debug, Clone)]
pub enum CrateManifest {
    /// A `[plugin]` file: the crate builds one plugin.
    Single(Box<NovaManifest>),
    /// A `[bundle]` file: the crate builds several plugins into one library.
    Bundle {
        /// The root file's `[bundle]` section.
        bundle: BundleSection,
        /// The root file's `[resources]`: the plugins share one library, and its files.
        resources: crate::ResourcesSection,
        /// The plugins in `[bundle] plugins` order, which is the order hosts list them in.
        /// Never empty when read from disk.
        members: Vec<BundleMember>,
    },
}

/// Whether this `plugin.toml` text declares a `[bundle]` (only that is checked).
pub fn declares_bundle(text: &str) -> bool {
    toml::from_str::<toml::Table>(text).is_ok_and(|table| table.contains_key("bundle"))
}

/// The `plugin.toml` files a crate's root `plugin.toml` stands for: itself, then each
/// bundle member's. Only the `[bundle]` list is read, so this works on a manifest that
/// doesn't validate.
///
/// # Errors
///
/// [`Error::Read`] when the root file can't be read, [`Error::Parse`] when it declares a
/// `[bundle]` that doesn't parse, and [`Error::Invalid`] when a `[bundle] plugins` name isn't a
/// lowercase Rust module name. The member files themselves aren't opened.
pub fn manifest_files(root_manifest: &Path) -> Result<Vec<PathBuf>> {
    let text = std::fs::read_to_string(root_manifest)
        .map_err(|source| Error::read(root_manifest, source))?;
    let mut files = vec![root_manifest.to_path_buf()];
    if !declares_bundle(&text) {
        return Ok(files);
    }
    let file = BundleFile::parse(&text).map_err(|error| error.in_file(root_manifest))?;
    let dir = root_manifest.parent().unwrap_or(Path::new("."));
    for name in &file.bundle.plugins {
        validate_member_name(name).map_err(|error| error.in_file(root_manifest))?;
        files.push(dir.join(name).join(NOVA_MANIFEST_FILE));
    }
    Ok(files)
}

impl BundleFile {
    fn parse(text: &str) -> Result<Self> {
        toml::from_str(text).map_err(Error::parse)
    }
}

/// A member name must be a directory name and a Rust module name: lowercase ASCII letters,
/// digits and underscores, starting with a letter, and not a Rust keyword.
fn validate_member_name(name: &str) -> Result<()> {
    const KEYWORDS: &[&str] = &[
        "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate",
        "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl",
        "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub",
        "ref", "return", "self", "static", "struct", "super", "trait", "true", "try", "type",
        "typeof", "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
    ];
    let valid = name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !KEYWORDS.contains(&name);
    if valid {
        Ok(())
    } else {
        Err(invalid(
            "[bundle] plugins",
            format_args!(
                "{name:?} must be a lowercase Rust module name (letters, digits, _), not a keyword"
            ),
        ))
    }
}

impl CrateManifest {
    /// Reads a crate's `plugin.toml` and, for a bundle, each member's.
    ///
    /// # Errors
    ///
    /// [`Error::Read`] when the root file can't be read; [`Error::Parse`] or
    /// [`Error::Invalid`], naming the file at fault, when it or a member's `plugin.toml` fails
    /// to parse or validate ([`NovaManifest::parse`]). For a bundle also [`Error::Invalid`]
    /// when `schema` isn't 1, the name isn't a file name, the ID isn't reverse-DNS, the plugin
    /// list is empty, a plugin is listed twice or isn't a module name, or a member's
    /// `plugin.toml` is missing or is itself a bundle.
    pub fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|source| Error::read(path, source))?;
        if !declares_bundle(&text) {
            return Ok(Self::Single(Box::new(NovaManifest::read(path)?)));
        }
        Self::read_bundle(path, &text).map_err(|error| error.in_file(path))
    }

    /// A bundle from its root file's `text`. Errors about the root file carry no file; errors
    /// about a member name the member's file.
    fn read_bundle(path: &Path, text: &str) -> Result<Self> {
        let BundleFile {
            schema,
            bundle,
            resources,
        } = BundleFile::parse(text)?;
        if schema != crate::nova_schema::NOVA_SCHEMA_VERSION {
            return Err(invalid(
                "schema",
                format_args!(
                    "must be {}, got {schema}",
                    crate::nova_schema::NOVA_SCHEMA_VERSION
                ),
            ));
        }
        crate::file_name::check("[bundle] name", &bundle.name)?;
        crate::text::check_reverse_dns("[bundle] id", &bundle.id)?;
        resources.validate()?;
        if bundle.plugins.is_empty() {
            return Err(invalid("[bundle] plugins", "must list at least one plugin"));
        }
        let dir = path.parent().unwrap_or(Path::new("."));
        let mut seen = HashSet::new();
        let mut members = Vec::with_capacity(bundle.plugins.len());
        for name in &bundle.plugins {
            validate_member_name(name)?;
            if !seen.insert(name.as_str()) {
                return Err(invalid(
                    "[bundle] plugins",
                    format_args!("lists {name:?} twice"),
                ));
            }
            let member_dir = dir.join(name);
            let member_path = member_dir.join(NOVA_MANIFEST_FILE);
            let member_text = std::fs::read_to_string(&member_path).map_err(|error| {
                invalid(
                    "[bundle] plugins",
                    format_args!("{name:?} needs {}: {error}", member_path.display()),
                )
            })?;
            if declares_bundle(&member_text) {
                return Err(
                    invalid("[bundle]", "a bundle's plugin can't be a bundle itself")
                        .in_file(&member_path),
                );
            }
            let manifest = NovaManifest::read(&member_path)?;
            if !manifest.resources.is_empty() {
                return Err(invalid(
                    "[resources]",
                    "goes in the bundle's own plugin.toml: its plugins share one library, and its files",
                )
                .in_file(&member_path));
            }
            members.push(BundleMember {
                name: name.clone(),
                dir: member_dir,
                manifest,
            });
        }
        Ok(Self::Bundle {
            bundle,
            resources,
            members,
        })
    }

    /// Every plugin's manifest, with its module name in a bundle (`None` for one plugin).
    pub fn plugins(&self) -> Vec<(Option<&str>, &NovaManifest)> {
        match self {
            Self::Single(manifest) => vec![(None, manifest.as_ref())],
            Self::Bundle { members, .. } => members
                .iter()
                .map(|member| (Some(member.name.as_str()), &member.manifest))
                .collect(),
        }
    }

    /// The first plugin's manifest (the only one, unless this is a bundle).
    ///
    /// # Panics
    ///
    /// On a [`Self::Bundle`] built by hand with no members; [`Self::read`] never returns one.
    pub fn first(&self) -> &NovaManifest {
        match self {
            Self::Single(manifest) => manifest,
            Self::Bundle { members, .. } => &members[0].manifest,
        }
    }

    /// The crate's `[resources]`: a bundle's own, or its one plugin's.
    pub fn resources(&self) -> &crate::ResourcesSection {
        match self {
            Self::Single(manifest) => &manifest.resources,
            Self::Bundle { resources, .. } => resources,
        }
    }

    /// Whether the crate's `plugin.toml` is a `[bundle]`.
    pub fn is_bundle(&self) -> bool {
        matches!(self, Self::Bundle { .. })
    }

    /// Sets the Cargo package info on every plugin.
    pub fn set_package(&mut self, package: &crate::ManifestPackageInfo) {
        match self {
            Self::Single(manifest) => manifest.package = package.clone(),
            Self::Bundle { members, .. } => {
                for member in members {
                    member.manifest.package = package.clone();
                }
            }
        }
    }

    /// The [`PluginManifest`] with every plugin as a product, for descriptor generation and the
    /// wrapper builds. A bundle's plugins must agree on what the shared bundles carry once.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when a plugin's metadata can't be built
    /// ([`NovaManifest::to_plugin_manifest`]; the error names the member's file), when a
    /// bundle's plugins differ in vendor, formats, `development_only`, `ship_standalone`,
    /// `[build] backends`, `windows_runtime` or macOS settings, AU manufacturer or AAX
    /// manufacturer, when the bundle has no plugins, or when the combined metadata fails
    /// [`PluginManifest::validate`] (two plugins sharing an ID, name, AU subtype or VST3
    /// component ID).
    pub fn to_plugin_manifest(&self) -> Result<PluginManifest> {
        let (bundle, members) = match self {
            Self::Single(manifest) => return manifest.to_plugin_manifest(),
            Self::Bundle {
                bundle, members, ..
            } => (bundle, members),
        };
        let mut combined: Option<(&str, PluginManifest)> = None;
        for member in members {
            let mut manifest = member
                .manifest
                .to_plugin_manifest()
                .map_err(|error| error.in_file(&member.dir.join(NOVA_MANIFEST_FILE)))?;
            for product in &mut manifest.plugins {
                product.module = Some(member.name.clone());
                product.description = Some(manifest.description.clone());
            }
            let Some((first_name, combined)) = &mut combined else {
                combined = Some((&member.name, manifest));
                continue;
            };
            let shared = |key: &str, first: &dyn std::fmt::Debug, this: &dyn std::fmt::Debug| {
                invalid(
                    key,
                    format_args!(
                        "the plugins of one bundle share it, but {first_name:?} has {first:?} and {:?} has {this:?}",
                        member.name
                    ),
                )
            };
            if manifest.company_name != combined.company_name {
                return Err(shared(
                    "plugin.vendor",
                    &combined.company_name,
                    &manifest.company_name,
                ));
            }
            if manifest.formats != combined.formats {
                return Err(shared(
                    "plugin.formats (and development_only)",
                    &combined.formats,
                    &manifest.formats,
                ));
            }
            if manifest.backends != combined.backends {
                return Err(shared(
                    "build.backends",
                    &combined.backends,
                    &manifest.backends,
                ));
            }
            if manifest.windows_runtime != combined.windows_runtime {
                return Err(shared(
                    "build.windows_runtime",
                    &combined.windows_runtime,
                    &manifest.windows_runtime,
                ));
            }
            if manifest.macos != combined.macos {
                return Err(shared(
                    "build.macos_minimum, macos_info_plist and macos_entitlements",
                    &combined.macos,
                    &manifest.macos,
                ));
            }
            if manifest.ship_standalone != combined.ship_standalone {
                return Err(shared(
                    "plugin.ship_standalone",
                    &combined.ship_standalone,
                    &manifest.ship_standalone,
                ));
            }
            if manifest.auv2_manufacturer_code != combined.auv2_manufacturer_code {
                return Err(shared(
                    "ids.au_manufacturer",
                    &combined.auv2_manufacturer_code,
                    &manifest.auv2_manufacturer_code,
                ));
            }
            if manifest.aax_manufacturer_id != combined.aax_manufacturer_id {
                return Err(shared(
                    "ids.aax_manufacturer",
                    &combined.aax_manufacturer_id,
                    &manifest.aax_manufacturer_id,
                ));
            }
            combined.plugins.extend(manifest.plugins);
        }
        // `read` refuses an empty list, but the variant can be built by hand.
        let (_, mut combined) =
            combined.ok_or_else(|| invalid("[bundle] plugins", "must list at least one plugin"))?;
        combined.bundle_name = bundle.name.clone();
        combined.lv2_bundle_name = crate::lv2::slug(&bundle.name);
        combined.bundle_identifier = bundle.id.clone();
        combined.description = if bundle.description.is_empty() {
            bundle.name.clone()
        } else {
            bundle.description.clone()
        };
        if let Some(copyright) = &bundle.copyright {
            combined.copyright = copyright.clone();
        }
        combined.resources = self.resources().clone();
        combined.validate()?;
        Ok(combined)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_member_name_is_a_module_name_and_no_reserved_word() {
        for name in ["delay", "eq_3band", "finale"] {
            assert!(validate_member_name(name).is_ok(), "{name}");
        }
        for name in [
            "final", "macro", "priv", "typeof", "mod", "Delay", "3band", "",
        ] {
            assert!(validate_member_name(name).is_err(), "{name}");
        }
    }

    fn member(id: &str, name: &str, subtype: &str, vst3: &str, vendor: &str) -> String {
        format!(
            r#"
schema = 1
[plugin]
id = "{id}"
name = "{name}"
vendor = "{vendor}"
kind = "effect"
description = "{name} does one thing"
[ids]
au_manufacturer = "Test"
au_subtype = "{subtype}"
vst3_component = "{vst3}"
[[param]]
key = "gain"
range = [-24.0, 24.0]
"#
        )
    }

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fixture(tag: &str, root: &str, members: &[(&str, String)]) -> (Fixture, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("nova_manifest_bundle_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(NOVA_MANIFEST_FILE), root).unwrap();
        for (name, text) in members {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join(NOVA_MANIFEST_FILE), text).unwrap();
        }
        let path = dir.join(NOVA_MANIFEST_FILE);
        (Fixture(dir), path)
    }

    const ROOT: &str = r#"
schema = 1
[bundle]
name = "Test Pair"
id = "com.test.pair"
plugins = ["trim", "balance"]
"#;

    #[test]
    fn a_bundle_becomes_one_manifest_with_every_plugin() {
        let (_dir, path) = fixture(
            "ok",
            ROOT,
            &[
                (
                    "trim",
                    member(
                        "com.test.trim",
                        "Trim",
                        "TsTr",
                        "1f6c4e1e-0000-4000-8000-000000000001",
                        "Test",
                    ),
                ),
                (
                    "balance",
                    member(
                        "com.test.balance",
                        "Balance",
                        "TsBl",
                        "1f6c4e1e-0000-4000-8000-000000000002",
                        "Test",
                    ),
                ),
            ],
        );
        let manifest = CrateManifest::read(&path).unwrap();
        assert!(manifest.is_bundle());
        assert_eq!(manifest.first().plugin.id, "com.test.trim");
        let names: Vec<_> = manifest.plugins().iter().map(|(name, _)| *name).collect();
        assert_eq!(names, [Some("trim"), Some("balance")]);
        let plugin = manifest.to_plugin_manifest().unwrap();
        assert_eq!(plugin.bundle_name, "Test Pair");
        assert_eq!(plugin.bundle_identifier, "com.test.pair");
        assert_eq!(plugin.description, "Test Pair");
        assert_eq!(plugin.plugins.len(), 2);
        assert_eq!(plugin.plugins[0].plugin_id, "com.test.trim");
        assert_eq!(plugin.plugins[0].module.as_deref(), Some("trim"));
        assert_eq!(
            plugin.plugins[1].description.as_deref(),
            Some("Balance does one thing")
        );
        assert_eq!(plugin.plugins[1].auv2_subtype, "TsBl");
        // Through the usual entry point too.
        let read = crate::read_manifest(&path).unwrap();
        assert_eq!(read.plugins.len(), 2);
        assert_eq!(
            manifest_files(&path).unwrap(),
            [
                path.clone(),
                path.parent().unwrap().join("trim").join(NOVA_MANIFEST_FILE),
                path.parent()
                    .unwrap()
                    .join("balance")
                    .join(NOVA_MANIFEST_FILE),
            ]
        );
    }

    #[test]
    fn a_single_plugin_manifest_is_unchanged() {
        let text = member(
            "com.test.solo",
            "Solo",
            "TsSo",
            "1f6c4e1e-0000-4000-8000-000000000003",
            "Test",
        );
        let (_dir, path) = fixture("single", &text, &[]);
        let manifest = CrateManifest::read(&path).unwrap();
        assert!(!manifest.is_bundle());
        let plugin = manifest.to_plugin_manifest().unwrap();
        assert_eq!(plugin.bundle_name, "Solo");
        assert_eq!(plugin.plugins.len(), 1);
        assert!(plugin.plugins[0].module.is_none());
        assert!(plugin.plugins[0].description.is_none());
        assert_eq!(manifest_files(&path).unwrap(), [path]);
    }

    #[test]
    fn bundle_plugins_must_agree_and_differ_where_they_should() {
        let trim = member(
            "com.test.trim",
            "Trim",
            "TsTr",
            "1f6c4e1e-0000-4000-8000-000000000001",
            "Test",
        );
        // Another vendor.
        let (_dir, path) = fixture(
            "vendor",
            ROOT,
            &[
                ("trim", trim.clone()),
                (
                    "balance",
                    member(
                        "com.test.balance",
                        "Balance",
                        "TsBl",
                        "1f6c4e1e-0000-4000-8000-000000000002",
                        "Other",
                    ),
                ),
            ],
        );
        let error = CrateManifest::read(&path)
            .unwrap()
            .to_plugin_manifest()
            .unwrap_err()
            .to_string();
        assert!(error.contains("plugin.vendor"), "{error}");
        // One ships its standalone app, the other doesn't.
        let balance = member(
            "com.test.balance",
            "Balance",
            "TsBl",
            "1f6c4e1e-0000-4000-8000-000000000002",
            "Test",
        );
        let shipped = balance.replace("kind = ", "ship_standalone = true\nkind = ");
        let (_dir, path) = fixture(
            "standalone",
            ROOT,
            &[("trim", trim.clone()), ("balance", shipped)],
        );
        let error = CrateManifest::read(&path)
            .unwrap()
            .to_plugin_manifest()
            .unwrap_err()
            .to_string();
        assert!(error.contains("plugin.ship_standalone"), "{error}");
        // The same AU subtype.
        let (_dir, path) = fixture(
            "subtype",
            ROOT,
            &[
                ("trim", trim.clone()),
                (
                    "balance",
                    member(
                        "com.test.balance",
                        "Balance",
                        "TsTr",
                        "1f6c4e1e-0000-4000-8000-000000000002",
                        "Test",
                    ),
                ),
            ],
        );
        let error = CrateManifest::read(&path)
            .unwrap()
            .to_plugin_manifest()
            .unwrap_err()
            .to_string();
        assert!(error.contains("ids.au_subtype"), "{error}");
        // The same VST3 class ID.
        let (_dir, path) = fixture(
            "vst3",
            ROOT,
            &[
                ("trim", trim),
                (
                    "balance",
                    member(
                        "com.test.balance",
                        "Balance",
                        "TsBl",
                        "1f6c4e1e-0000-4000-8000-000000000001",
                        "Test",
                    ),
                ),
            ],
        );
        let error = CrateManifest::read(&path)
            .unwrap()
            .to_plugin_manifest()
            .unwrap_err()
            .to_string();
        assert!(error.contains("ids.vst3_component"), "{error}");
    }

    #[test]
    fn bad_bundle_lists_are_refused() {
        for (tag, root, wanted) in [
            (
                "missing", ROOT, "needs", // no member directories at all
            ),
            (
                "empty",
                "schema = 1\n[bundle]\nname = \"P\"\nid = \"com.p\"\nplugins = []\n",
                "at least one",
            ),
            (
                "twice",
                "schema = 1\n[bundle]\nname = \"P\"\nid = \"com.p\"\nplugins = [\"a\", \"a\"]\n",
                "twice",
            ),
            (
                "name",
                "schema = 1\n[bundle]\nname = \"P\"\nid = \"com.p\"\nplugins = [\"../up\"]\n",
                "module name",
            ),
            (
                "keyword",
                "schema = 1\n[bundle]\nname = \"P\"\nid = \"com.p\"\nplugins = [\"mod\"]\n",
                "keyword",
            ),
            (
                "schema",
                "schema = 2\n[bundle]\nname = \"P\"\nid = \"com.p\"\nplugins = [\"a\"]\n",
                "schema",
            ),
            // The identifier is held to a plugin ID's rule: it is the CFBundleIdentifier.
            (
                "id-empty",
                "schema = 1\n[bundle]\nname = \"P\"\nid = \"\"\nplugins = [\"a\"]\n",
                "[bundle] id: \"\" must be reverse-DNS",
            ),
            (
                "id-words",
                "schema = 1\n[bundle]\nname = \"P\"\nid = \"My Pair\"\nplugins = [\"a\"]\n",
                "[bundle] id: \"My Pair\" must be reverse-DNS",
            ),
            (
                "id-underscore",
                "schema = 1\n[bundle]\nname = \"P\"\nid = \"com.you.my_pair\"\nplugins = [\"a\"]\n",
                "[bundle] id: \"com.you.my_pair\" must be reverse-DNS",
            ),
        ] {
            let members: Vec<(&str, String)> = if tag == "twice" {
                vec![(
                    "a",
                    member(
                        "com.test.a",
                        "A",
                        "TsAa",
                        "1f6c4e1e-0000-4000-8000-000000000001",
                        "Test",
                    ),
                )]
            } else {
                Vec::new()
            };
            let (_dir, path) = fixture(tag, root, &members);
            let error = CrateManifest::read(&path).unwrap_err().to_string();
            assert!(error.contains(wanted), "{tag}: {error}");
        }
        // The bundle's name is its bundles' file name.
        for (name, wanted) in [
            ("../../x", "path separator"),
            ("", "empty"),
            ("Pair.", "dot"),
            ("AUX", "reserves"),
            ("A|B", "'|'"),
        ] {
            let root = format!(
                "schema = 1\n[bundle]\nname = {name:?}\nid = \"com.p\"\nplugins = [\"a\"]\n"
            );
            let (_dir, path) = fixture("bundle_name", &root, &[]);
            let error = CrateManifest::read(&path).unwrap_err().to_string();
            assert!(
                error.contains("[bundle] name") && error.contains(wanted),
                "{name:?}: {error}"
            );
        }
        // A single-plugin reader is told what it is looking at.
        let error = NovaManifest::parse(ROOT).unwrap_err().to_string();
        assert!(error.contains("[bundle]"), "{error}");
    }
}
