use std::path::Path;

use crate::Result;
use crate::paths::check_file_name;
use crate::targets::PluginFormat;

#[derive(Debug, Clone)]
pub(crate) struct PluginMetadata {
    pub(crate) package_name: String,
    pub(crate) version: String,
    pub(crate) company_name: String,
    pub(crate) auv2_manufacturer_code: String,
    pub(crate) bundle_name: String,
    /// The LV2 bundle's and binary's file name, without extension.
    pub(crate) lv2_bundle_name: String,
    pub(crate) bundle_identifier: String,
    pub(crate) copyright: String,
    pub(crate) homepage_url: String,
    pub(crate) support_url: String,
    pub(crate) formats: Vec<PluginFormatPolicy>,
    /// plugin.toml `[build] backends`.
    pub(crate) backends: nova_manifest::Backends,
    /// plugin.toml `[build] windows_runtime`.
    pub(crate) windows_runtime: nova_manifest::WindowsRuntime,
    pub(crate) plugins: Vec<PluginProductMetadata>,
    /// plugin.toml `[resources]`: the folders of files the plugins ship.
    pub(crate) resources: nova_manifest::ResourcesSection,
    /// plugin.toml `[build]`'s macOS settings; [`Self::macos_minimum`] applies the
    /// minimum's fallbacks.
    pub(crate) macos: nova_manifest::MacosBuild,
    /// plugin.toml `[plugin] ship_standalone`: `nova bundle` ships the standalone apps.
    pub(crate) ship_standalone: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PluginFormatPolicy {
    pub(crate) format: PluginFormat,
    pub(crate) distribution: nova_manifest::FormatDistribution,
}

#[derive(Debug, Clone)]
pub(crate) struct PluginProductMetadata {
    pub(crate) plugin_id: String,
    pub(crate) plugin_name: String,
    /// The LV2 plugin URI, and whether plugin.toml leaves it derived.
    pub(crate) lv2_uri: String,
    pub(crate) lv2_uri_derived: bool,
    /// The VST3 class ID (plugin.toml `vst3_component`), as
    /// [`vst3_class_id`](nova_manifest::vst3_class_id) spells it.
    pub(crate) vst3_class_id: String,
    pub(crate) vst3_subcategories: String,
    /// VST3 class IDs this plugin replaces (plugin.toml `vst3_replaces`), spelled the same.
    pub(crate) vst3_replaces: Vec<String>,
    pub(crate) standalone_name: String,
    pub(crate) standalone_audio_input: bool,
    pub(crate) midi_output: bool,
    pub(crate) output_params: bool,
    /// The number of factory presets (`src-plugin/presets/*.json`); CLAP preset discovery
    /// reports them as one container.
    pub(crate) factory_presets: usize,
    /// The (input, output) channel pairs the AU reports, from plugin.toml `[audio]` and
    /// `[[bus]]`.
    pub(crate) au_channels: Vec<(u32, u32)>,
    pub(crate) auv2_type: String,
    pub(crate) auv2_subtype: String,
    /// The plugin's CLAP features, which the AU's `Info.plist` lists as tags.
    pub(crate) clap_features: Vec<String>,
    /// The plugin's description (its own in a bundle, else the package's).
    pub(crate) description: String,
    /// AAX page table file next to plugin.toml (`aax_page_table`).
    pub(crate) aax_page_table: Option<String>,
    /// The editor's picture for VST3 hosts, next to plugin.toml (`vst3_snapshot`).
    pub(crate) vst3_snapshot: Option<String>,
    /// The standalone app's icon, next to plugin.toml (`icon`).
    pub(crate) icon: Option<String>,
    /// Whether the editor is a web page (`[ui] option` is `dom` or an `r3f` one), which
    /// WebKit shows.
    pub(crate) web_editor: bool,
    /// Whether the web editor declares origins beyond its own bundle
    /// ([`UiSection::reaches_network`](nova_manifest::nova_schema::UiSection::reaches_network)).
    pub(crate) editor_network: bool,
}

/// Environment variable read by the embedded wry's build script.
pub(crate) const WRY_OBJC_SUFFIX_ENV: &str = "WRY_OBJC_SUFFIX";

impl PluginMetadata {
    /// The oldest macOS the bundles run on, which every macOS build compiles for and every
    /// bundle's `LSMinimumSystemVersion` states: plugin.toml `[build] macos_minimum`, else
    /// `MACOSX_DEPLOYMENT_TARGET`, else Nova's default.
    pub(crate) fn macos_minimum(&self) -> String {
        self.macos
            .minimum
            .clone()
            .unwrap_or_else(crate::settings::macos_deployment_target)
    }

    /// Whether any plugin of the bundle shows a web editor, which needs WebKit or WebView2.
    pub(crate) fn has_web_editor(&self) -> bool {
        self.plugins.iter().any(|plugin| plugin.web_editor)
    }

    /// Objective-C class suffix for this product and version.
    ///
    /// wry's generated Objective-C class names are shared by every dylib in a process that
    /// was built from the same wry source. Different products (or versions of one product)
    /// may carry different wry patches, so each gets its own suffix. wry sanitises the
    /// value to lowercase alphanumerics separated by dots.
    pub(crate) fn objc_class_suffix(&self) -> String {
        format!("{}.{}", self.bundle_identifier, self.version)
    }

    pub(crate) fn read_discovered(manifest_path: &Path) -> Result<Self> {
        let path =
            nova_manifest::discover_manifest(manifest_path).map_err(crate::error::manifest)?;
        let crate_manifest =
            nova_manifest::CrateManifest::read(&path).map_err(crate::error::manifest)?;
        let editors: Vec<(bool, bool)> = crate_manifest
            .plugins()
            .iter()
            .map(|(_, plugin)| (plugin.ui.option.is_web(), plugin.ui.reaches_network()))
            .collect();
        let mut manifest = crate_manifest
            .to_plugin_manifest()
            .map_err(crate::error::manifest)?;
        let cargo_package = nova_manifest::read_cargo_package_info(manifest_path)?;
        // `src-plugin/presets`, or `src-plugin/<module>/presets` for each
        // plugin of a `[bundle]`.
        let crate_dir = manifest_path.parent().unwrap_or(Path::new("."));
        let count_presets = |module: Option<&str>| {
            let dir = match module {
                Some(module) => crate_dir.join(module).join("presets"),
                None => crate_dir.join("presets"),
            };
            std::fs::read_dir(dir).map_or(0, |entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                    .count()
            })
        };
        let factory_presets: Vec<usize> = manifest
            .plugins
            .iter()
            .map(|plugin| count_presets(plugin.module.as_deref()))
            .collect();
        if manifest.package.package_name.is_none() {
            manifest.package.package_name = cargo_package.package_name;
        }
        if manifest.package.version.is_none() {
            manifest.package.version = cargo_package.version;
        }
        let mut metadata =
            Self::from_manifest(manifest, factory_presets).map_err(crate::error::manifest)?;
        for (plugin, (web_editor, editor_network)) in metadata.plugins.iter_mut().zip(editors) {
            plugin.web_editor = web_editor;
            plugin.editor_network = editor_network;
        }
        Ok(metadata)
    }

    pub(crate) fn lv2_bundle_name(&self) -> String {
        format!("{}.lv2", self.lv2_bundle_name)
    }

    pub(crate) fn clap_bundle_name(&self) -> String {
        format!("{}.clap", self.bundle_name)
    }

    pub(crate) fn vst3_bundle_name(&self) -> String {
        format!("{}.vst3", self.bundle_name)
    }

    pub(crate) fn aax_bundle_name(&self) -> String {
        format!("{}.aaxplugin", self.bundle_name)
    }

    pub(crate) fn au_bundle_name(&self) -> String {
        format!("{}.component", self.bundle_name)
    }

    pub(crate) fn supports_format(&self, format: PluginFormat) -> bool {
        self.formats.iter().any(|policy| policy.format == format)
    }

    pub(crate) fn publicly_distributes_format(&self, format: PluginFormat) -> bool {
        self.formats.iter().any(|policy| {
            policy.format == format
                && policy.distribution == nova_manifest::FormatDistribution::Public
        })
    }

    pub(crate) fn supported_formats(&self) -> impl Iterator<Item = PluginFormat> + '_ {
        self.formats.iter().map(|policy| policy.format)
    }

    pub(crate) fn public_formats(&self) -> impl Iterator<Item = PluginFormat> + '_ {
        self.formats.iter().filter_map(|policy| {
            (policy.distribution == nova_manifest::FormatDistribution::Public)
                .then_some(policy.format)
        })
    }

    /// `factory_presets` holds each plugin's preset count, in order.
    fn from_manifest(
        manifest: nova_manifest::PluginManifest,
        factory_presets: Vec<usize>,
    ) -> Result<Self> {
        let package_name = manifest
            .package
            .package_name
            .ok_or("plugin.toml or Cargo.toml must give the package name")?;
        let version = manifest
            .package
            .version
            .ok_or("plugin.toml or Cargo.toml must give the package version")?;
        // Each of these becomes a file or folder name (`<bundle>.clap`, `<standalone>.app`,
        // `<package>-<version>`), which build, install and uninstall replace or remove.
        check_file_name("the package name", &package_name)?;
        check_file_name("the package version", &version)?;
        check_file_name(
            "the bundle name ([plugin] name, or [bundle] name)",
            &manifest.bundle_name,
        )?;
        for plugin in &manifest.plugins {
            check_file_name("the standalone app name", &plugin.standalone_name)?;
        }
        let description = manifest.description.clone();
        Ok(Self {
            package_name,
            version,
            company_name: manifest.company_name,
            auv2_manufacturer_code: manifest.auv2_manufacturer_code,
            bundle_name: manifest.bundle_name,
            lv2_bundle_name: manifest.lv2_bundle_name,
            bundle_identifier: manifest.bundle_identifier,
            copyright: manifest.copyright,
            homepage_url: manifest.homepage_url,
            support_url: manifest.support_url,
            formats: manifest
                .formats
                .into_iter()
                .map(|definition| PluginFormatPolicy {
                    format: definition.format,
                    distribution: definition.distribution,
                })
                .collect(),
            backends: manifest.backends,
            windows_runtime: manifest.windows_runtime,
            resources: manifest.resources,
            macos: manifest.macos,
            ship_standalone: manifest.ship_standalone,
            plugins: manifest
                .plugins
                .into_iter()
                .zip(factory_presets.into_iter().chain(std::iter::repeat(0)))
                .map(|(plugin, factory_presets)| -> Result<_> {
                    Ok(PluginProductMetadata {
                        vst3_class_id: nova_manifest::vst3_class_id(&plugin.vst3_component_id)?,
                        vst3_replaces: plugin
                            .vst3_replaces
                            .iter()
                            .map(|id| nova_manifest::vst3_class_id(id))
                            .collect::<std::result::Result<_, _>>()?,
                        plugin_id: plugin.plugin_id,
                        plugin_name: plugin.plugin_name,
                        lv2_uri: plugin.lv2_uri,
                        lv2_uri_derived: plugin.lv2_uri_derived,
                        vst3_subcategories: plugin.vst3_subcategories,
                        standalone_name: plugin.standalone_name,
                        standalone_audio_input: plugin.standalone_audio_input,
                        midi_output: plugin.midi_output,
                        output_params: plugin.output_params,
                        factory_presets,
                        au_channels: plugin.au_channels,
                        auv2_type: plugin.auv2_type,
                        auv2_subtype: plugin.auv2_subtype,
                        clap_features: plugin.clap_features,
                        description: plugin.description.unwrap_or_else(|| description.clone()),
                        aax_page_table: plugin.aax_page_table,
                        vst3_snapshot: plugin.vst3_snapshot,
                        icon: plugin.icon,
                        // Read from each plugin's `[ui]` by `read_discovered`.
                        web_editor: false,
                        editor_network: false,
                    })
                })
                .collect::<Result<_>>()?,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn manifest_failures_are_typed_manifest() {
        let dir = std::env::temp_dir().join(format!(
            "nova_build_ops_metadata_kind_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cargo = dir.join("Cargo.toml");
        std::fs::write(&cargo, "[package]\nname = \"x\"\nversion = \"0.1.0\"\n").unwrap();
        let kinds = |error: crate::OpsError| error.kinds();

        let missing = PluginMetadata::read_discovered(&cargo).unwrap_err();
        assert_eq!(kinds(missing), [crate::ErrorKind::Manifest]);
        std::fs::write(dir.join("plugin.toml"), "this is = not [valid").unwrap();
        let invalid = PluginMetadata::read_discovered(&cargo).unwrap_err();
        assert_eq!(kinds(invalid), [crate::ErrorKind::Manifest]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_bundle_reads_as_one_package_with_every_plugin_and_its_presets() {
        let dir = std::env::temp_dir().join(format!(
            "nova_build_ops_metadata_bundle_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let member = |id: &str, subtype: &str, vst3: &str| {
            format!(
                "schema = 1\n[plugin]\nid = \"{id}\"\nname = \"{id}\"\nvendor = \"Test\"\nkind = \"effect\"\n[ids]\nau_manufacturer = \"Test\"\nau_subtype = \"{subtype}\"\nvst3_component = \"{vst3}\"\n"
            )
        };
        std::fs::create_dir_all(dir.join("trim").join("presets")).unwrap();
        std::fs::create_dir_all(dir.join("balance")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"pair\"\nversion = \"0.2.0\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("plugin.toml"),
            "schema = 1\n[bundle]\nname = \"Pair\"\nid = \"com.test.pair\"\nplugins = [\"trim\", \"balance\"]\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("trim").join("plugin.toml"),
            member(
                "com.test.trim",
                "TsTr",
                "1f6c4e1e-0000-4000-8000-000000000001",
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("balance").join("plugin.toml"),
            member(
                "com.test.balance",
                "TsBl",
                "1f6c4e1e-0000-4000-8000-000000000002",
            ),
        )
        .unwrap();
        std::fs::write(dir.join("trim").join("presets").join("a.json"), "{}").unwrap();
        std::fs::write(dir.join("trim").join("presets").join("b.json"), "{}").unwrap();

        let metadata = PluginMetadata::read_discovered(&dir.join("Cargo.toml")).unwrap();
        assert_eq!(metadata.package_name, "pair");
        assert_eq!(metadata.clap_bundle_name(), "Pair.clap");
        assert_eq!(metadata.au_bundle_name(), "Pair.component");
        let plugins: Vec<_> = metadata
            .plugins
            .iter()
            .map(|plugin| {
                (
                    plugin.plugin_id.as_str(),
                    plugin.auv2_subtype.as_str(),
                    plugin.factory_presets,
                )
            })
            .collect();
        assert_eq!(
            plugins,
            [
                ("com.test.trim", "TsTr", 2),
                ("com.test.balance", "TsBl", 0)
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    pub(crate) fn metadata() -> PluginMetadata {
        PluginMetadata {
            package_name: "test_plugin".to_string(),
            version: "1.0.0".to_string(),
            company_name: "Example".to_string(),
            auv2_manufacturer_code: "ExCo".to_string(),
            bundle_name: "Test Plugin".to_string(),
            lv2_bundle_name: "test-plugin".to_string(),
            bundle_identifier: "com.example.test-plugin".to_string(),
            copyright: "Copyright Example".to_string(),
            homepage_url: "https://example.com".to_string(),
            support_url: "mailto:help@example.com".to_string(),
            formats: vec![
                PluginFormatPolicy {
                    format: PluginFormat::Clap,
                    distribution: nova_manifest::FormatDistribution::DevelopmentOnly,
                },
                PluginFormatPolicy {
                    format: PluginFormat::Vst3,
                    distribution: nova_manifest::FormatDistribution::Public,
                },
                PluginFormatPolicy {
                    format: PluginFormat::Au,
                    distribution: nova_manifest::FormatDistribution::Public,
                },
            ],
            backends: nova_manifest::Backends::default(),
            windows_runtime: nova_manifest::WindowsRuntime::default(),
            resources: nova_manifest::ResourcesSection::default(),
            macos: nova_manifest::MacosBuild::default(),
            ship_standalone: false,
            plugins: vec![PluginProductMetadata {
                plugin_id: "com.example.test-plugin".to_string(),
                plugin_name: "Test Plugin".to_string(),
                lv2_uri: "https://example.com/plugins/test-plugin".to_string(),
                lv2_uri_derived: true,
                vst3_class_id: "5C65BB456F84527B915AA51A30EA5854".to_string(),
                vst3_subcategories: "Fx|Tools".to_string(),
                standalone_name: "Test Plugin Standalone".to_string(),
                standalone_audio_input: true,
                midi_output: false,
                output_params: false,
                factory_presets: 0,
                vst3_replaces: Vec::new(),
                au_channels: Vec::new(),
                auv2_type: "aufx".to_string(),
                auv2_subtype: "TstP".to_string(),
                clap_features: vec!["audio-effect".to_string(), "stereo".to_string()],
                description: "A test plugin".to_string(),
                aax_page_table: None,
                vst3_snapshot: None,
                icon: None,
                web_editor: true,
                editor_network: false,
            }],
        }
    }

    fn manifest(name: &str) -> nova_manifest::PluginManifest {
        let toml = format!(
            "schema = 1\n[plugin]\nid = \"com.test.plugin\"\nname = {name:?}\nvendor = \"Test\"\nkind = \"effect\"\n[ids]\nau_manufacturer = \"Test\"\nau_subtype = \"TsPl\"\nvst3_component = \"1f6c4e1e-0000-4000-8000-000000000001\"\n"
        );
        let dir = std::env::temp_dir().join(format!(
            "nova_build_ops_metadata_names_{}_{:x}",
            std::process::id(),
            name.bytes()
                .fold(0u64, |hash, byte| hash * 31 + u64::from(byte))
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("plugin.toml");
        std::fs::write(&path, toml).unwrap();
        let mut manifest = nova_manifest::read_manifest(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        manifest.package.package_name = Some("test_plugin".into());
        manifest.package.version = Some("1.0.0".into());
        manifest
    }

    #[test]
    fn names_that_are_not_file_names_never_become_metadata() {
        assert!(PluginMetadata::from_manifest(manifest("Fine Name"), vec![0]).is_ok());
        // The manifest's own checks stop some of these earlier; whatever reaches here is
        // refused before a path can be built from it.
        for name in ["../../x", "a/b", "a\\b", "x:y", "CON", "trailing."] {
            let mut hostile = manifest("Fine Name");
            hostile.bundle_name = name.into();
            let error = PluginMetadata::from_manifest(hostile, vec![0]).unwrap_err();
            assert_eq!(error.kinds(), [crate::ErrorKind::Manifest]);
            assert!(error.to_string().contains("bundle name"), "{error}");

            let mut hostile = manifest("Fine Name");
            hostile.plugins[0].standalone_name = name.into();
            assert!(PluginMetadata::from_manifest(hostile, vec![0]).is_err());

            let mut hostile = manifest("Fine Name");
            hostile.package.version = Some(name.into());
            assert!(PluginMetadata::from_manifest(hostile, vec![0]).is_err());
        }
    }

    #[test]
    fn bundle_names_use_bundle_name() {
        let metadata = metadata();
        assert_eq!(metadata.clap_bundle_name(), "Test Plugin.clap");
        assert_eq!(metadata.vst3_bundle_name(), "Test Plugin.vst3");
        assert_eq!(metadata.au_bundle_name(), "Test Plugin.component");
    }

    #[test]
    fn development_only_formats_are_not_distributed() {
        // What `nova bundle` stages: CLAP is development_only here, AAX isn't declared.
        let metadata = metadata();
        assert!(metadata.supports_format(PluginFormat::Clap));
        assert!(!metadata.publicly_distributes_format(PluginFormat::Clap));
        assert!(metadata.publicly_distributes_format(PluginFormat::Vst3));
        assert!(!metadata.publicly_distributes_format(PluginFormat::Aax));
        assert_eq!(
            metadata.public_formats().collect::<Vec<_>>(),
            [PluginFormat::Vst3, PluginFormat::Au]
        );
    }
}
